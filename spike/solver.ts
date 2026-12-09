// Striker as an Arkade Intents solver: the RFQ protocol of `arkade-os/intent-solver`
// (docs/rfq-protocol.md §3.1, §4, §7.2.1) on one side, a Striker maker's offer covenant on the other.
//
//   client ──rfq_request (Nostr kind 24859, NIP-44)──▶ Striker   prices from the maker's signed quote
//   client ◀──rfq_quote (asset-swap-directed, taker = Striker)── derives the deposit address itself
//   client funds the deposit (funding is acceptance; there is no accept message)
//   Striker sees the deposit ─▶ one Arkade tx: deposit (fulfill) + maker offer (Fill) ─▶ client paid
//
// Serves `arkade:BTC->arkade:<usd>` (client pays sats, receives the maker's USD), both amount sides,
// on the contract versions the maker's offer can settle with (`CONTRACT_VERSIONS`).
// Striker fronts nothing: the maker's offer covenant pays the client, the client's deposit pays the
// maker, and the spread between them is Striker's fee. Spike scope: one maker, one quote, serial fills.
import { SimplePool } from 'nostr-tools/pool';
import { finalizeEvent, getPublicKey, verifyEvent, type Event } from 'nostr-tools/pure';
import * as nip44 from 'nostr-tools/nip44';
import { attachPrevArkTxs, SingleKey as Key } from '@arkade-os/sdk';
import { coinAt, coinsAt, hex, submitBuilt, submitToArkd, unhex, type Chain } from './harness.js';
import { buildTx, covenantInput, makerLeg, minReceived, SELL_USD, usdOf, type Coin, type Cosigner, type Offer, type Quote, type TxOutput } from './offer.js';
import { DIRECTED_LEAF, directedSwapTree, rfqNonce } from './intents.js';

export const RFQ_DIRECTED_KIND = 24859;
/** Versions Striker can fill, by who co-signs the maker's offer. A deposit and an offer must share a
 * co-signer to settle in one tx: arkd's own key (nonce-v2, arkd ≥ 0.9.27) or the separate emulator.
 * Among these, the client's own list order decides (§4.1). */
export const CONTRACT_VERSIONS: Record<Cosigner, readonly string[]> = {
  arkd: ['asset-swap-directed-nonce-v2'],
  emulator: ['asset-swap-directed-nonce', 'asset-swap-directed'],
};
/** Who must co-sign a deposit of this version, hence which Fill leaf and route the fill takes. */
const cosignerOf = (version: string): Cosigner => version === 'asset-swap-directed-nonce-v2' ? 'arkd' : 'emulator';
const NONCE_VERSIONS = new Set(['asset-swap-directed-nonce', 'asset-swap-directed-nonce-v2']);
/** Requests older than this are replays: strfry hands stored ephemeral events to new subscribers. */
const MAX_REQUEST_AGE_S = 30;

/** A maker's resting liquidity as Striker holds it: the offer covenant, its live coin, and the
 * maker's signed quote. Striker never holds the maker's key. */
export interface Book { offer: Offer; coin: Coin; quote: Quote; message: Uint8Array; signature: Uint8Array }

export interface SolverOptions {
  chain: Chain;
  relays: string[];
  /** Striker's key: Nostr identity, `solver_pubkey`, and the deposit's `taker`, all one key. */
  secret: Uint8Array;
  book: Book;
  /** Flat fee in sats on top of what the maker is paid. */
  feeSats: bigint;
  feeTo: Uint8Array;
  validitySeconds?: number;
  /** Test hook: alter the quote before it is sent. */
  tamper?: (quote: Record<string, unknown>) => Record<string, unknown>;
  log?: (line: string) => void;
}

type State = 'quoted' | 'funded' | 'filling' | 'settled' | 'refused' | 'stuck';
interface Swap {
  rfqId: string; client: string; version: string; state: State; updatedAt: number; reason?: string;
  quote: Record<string, unknown>;
  deposit: ReturnType<typeof directedSwapTree>; address: string;
  payTo: Uint8Array; fromAmount: bigint; want: bigint; pay: bigint; fee: bigint; carrier: bigint; validUntil: number;
  fillTxid?: string; fillMs?: number;
}

const nowS = () => Math.floor(Date.now() / 1000);
const DECIMAL = /^(0|[1-9][0-9]*)$/;

export function startSolver(o: SolverOptions) {
  const { chain, book } = o;
  const pub = getPublicKey(o.secret);
  const taker = Key.fromPrivateKey(o.secret);
  // A 'both' offer carries Fill leaves for either co-signer, so one coin serves every version.
  const served: readonly string[] = book.offer.cosigner === 'both'
    ? [...CONTRACT_VERSIONS.arkd, ...CONTRACT_VERSIONS.emulator] : CONTRACT_VERSIONS[book.offer.cosigner];
  const usd = book.offer.usd;
  const pair = `arkade:BTC->arkade:${usd}`;
  const carrier = chain.dust;
  const log = o.log ?? (() => {});
  const swaps = new Map<string, Swap>();
  const pool = new SimplePool();
  const conv = (peer: string) => nip44.v2.utils.getConversationKey(o.secret, peer);

  async function send(to: string, payload: Record<string, unknown>) {
    const ev = finalizeEvent({ kind: RFQ_DIRECTED_KIND, created_at: nowS(), tags: [['p', to]],
      content: nip44.v2.encrypt(JSON.stringify(payload), conv(to)) }, o.secret);
    await Promise.any(pool.publish(o.relays, ev));
  }
  const refuse = (to: string, rfqId: string | undefined, reason: string, extra: Record<string, unknown> = {}) =>
    send(to, { v: 1, type: 'rfq_refusal', ...(rfqId ? { rfq_id: rfqId } : {}), reason, ...extra });

  /** Price from the maker's signed quote. `to`: the client names the USD; `from`: the sats. */
  function price(side: 'from' | 'to', amount: bigint) {
    const q = book.quote;
    if (q.side !== SELL_USD) return undefined;
    let want: bigint, pay: bigint, fromAmount: bigint;
    if (side === 'to') { want = amount; pay = minReceived(q, want); fromAmount = pay + o.feeSats + carrier; }
    else {
      fromAmount = amount;
      const net = amount - o.feeSats - carrier;
      if (net <= 0n) return undefined;
      want = net * q.rateDen / q.rateNum; pay = minReceived(q, want);
    }
    return { want, pay, fromAmount, fee: fromAmount - pay - carrier };
  }

  async function onRequest(client: string, r: Record<string, any>) {
    const rfqId = r.rfq_id;
    if (typeof rfqId !== 'string' || !/^[0-9a-f]{64}$/.test(rfqId)) return refuse(client, undefined, 'unsupported_payload');
    const existing = swaps.get(rfqId);
    if (existing) {
      if (existing.client === client && existing.state === 'quoted') return send(client, existing.quote);
      return refuse(client, rfqId, 'quote_conflict');
    }
    if (r.pair !== pair) return refuse(client, rfqId, 'unsupported_pair');
    const versions: unknown = r.contract_versions;
    const version: string | undefined = Array.isArray(versions) ? versions.find(v => served.includes(v)) : undefined;
    if (!version) return refuse(client, rfqId, 'unsupported_payload', { error_code: 'contract_version_unsupported' });
    const p = r.profile ?? {};
    if (!/^5120[0-9a-f]{64}$/.test(p.maker_pk_script ?? '') || !/^[0-9a-f]{64}$/.test(p.maker_public_key ?? ''))
      return refuse(client, rfqId, 'unsupported_payload');
    // The emulator key moves the address; only fill against the emulator we trust. nonce-v2 has
    // no emulator key (the solver ignores the field, §7.2.1).
    if (version !== 'asset-swap-directed-nonce-v2' && p.emulator_pubkey !== undefined && String(p.emulator_pubkey).slice(-64) !== hex(chain.emulatorKey))
      return refuse(client, rfqId, 'unsupported_payload', { detail: 'unknown emulator' });
    if ((r.amount_side !== 'from' && r.amount_side !== 'to') || !DECIMAL.test(r.amount ?? ''))
      return refuse(client, rfqId, 'unsupported_payload', { error_code: 'invalid_amount' });

    const priced = price(r.amount_side, BigInt(r.amount));
    if (!priced) return refuse(client, rfqId, 'pricing_unavailable');
    const validUntil = nowS() + (o.validitySeconds ?? 30);
    if (priced.want < book.quote.minFill || priced.want > usdOf(book.coin, usd)) return refuse(client, rfqId, 'amount_out_of_range');
    if (book.quote.expiry <= BigInt(validUntil)) return refuse(client, rfqId, 'pricing_unavailable', { detail: 'maker quote expires first' });

    const payTo = unhex(p.maker_pk_script);
    const deposit = directedSwapTree({ receiver: payTo.slice(2), user: unhex(p.maker_public_key), taker: unhex(pub),
      server: chain.server, emulator: chain.emulatorKey, assetId: usd, wantAmount: priced.want,
      exitDelay: BigInt(chain.info.unilateralExitDelay), ...(NONCE_VERSIONS.has(version) && { nonce: rfqNonce(rfqId) }),
      operatorSigns: version === 'asset-swap-directed-nonce-v2' });
    const address = deposit.tree.address('tark', chain.server).encode();
    // Without a nonce, identical terms derive an identical address, and a deposit could not be told
    // apart from another live quote's. Refuse rather than guess which request it belongs to.
    if ([...swaps.values()].some(x => x.address === address && (x.state === 'quoted' || x.state === 'funded' || x.state === 'filling')))
      return refuse(client, rfqId, 'quote_conflict', { detail: 'identical live deposit address; request asset-swap-directed-nonce' });
    let quote: Record<string, unknown> = {
      v: 1, type: 'rfq_quote', rfq_id: rfqId, pair,
      from_amount: priced.fromAmount.toString(), to_amount: priced.want.toString(),
      solver_pubkey: pub, valid_until: validUntil, carrier_sats: carrier.toString(),
      contract_version: version,
      profile: { offer_address: address, offer_pk_script: hex(deposit.tree.pkScript) },
    };
    if (o.tamper) quote = o.tamper(quote);
    swaps.set(rfqId, { rfqId, client, version, state: 'quoted', updatedAt: nowS(), quote, deposit, address, payTo, validUntil, carrier, ...priced });
    log(`quoted ${rfqId.slice(0, 8)} (${version}): ${priced.fromAmount} sats -> ${priced.want} USD units (maker ${priced.pay}, fee ${priced.fee})`);
    await send(client, quote);
  }

  async function onStatus(client: string, r: Record<string, any>) {
    const s = swaps.get(r.rfq_id);
    if (!s || s.client !== client) return refuse(client, r.rfq_id, 'unsupported_payload');
    await send(client, { v: 1, type: 'rfq_status', rfq_id: s.rfqId, state: s.state, updated_at: s.updatedAt,
      profile: { offer_address: s.address, ...(s.fillTxid ? { fill_txid: s.fillTxid } : {}), ...(s.reason ? { failure_reason: s.reason } : {}) } });
  }

  const sub = pool.subscribeMany(o.relays, { kinds: [RFQ_DIRECTED_KIND], '#p': [pub], since: nowS() }, {
    onevent(ev: Event) {
      if (!verifyEvent(ev) || ev.created_at < nowS() - MAX_REQUEST_AGE_S) return;
      let msg: Record<string, any>;
      try { msg = JSON.parse(nip44.v2.decrypt(ev.content, conv(ev.pubkey))); } catch { return; }
      const handle = msg?.type === 'rfq_request' ? onRequest : msg?.type === 'rfq_status_request' ? onStatus : undefined;
      handle?.(ev.pubkey, msg).catch(e => log(`handler: ${e}`));
    },
  });

  /** Fill one funded deposit: in 0 deposit (fulfill, Striker signs), in 1 maker (Fill sell-USD). */
  async function fill(s: Swap, depositCoin: Coin) {
    s.state = 'filling'; s.updatedAt = nowS();
    const via = cosignerOf(s.version);
    const leg = makerLeg({ offer: book.offer, coin: book.coin, quote: book.quote, message: book.message, signature: book.signature, sold: s.want, received: s.pay, via });
    const outs: TxOutput[] = [{ script: s.payTo, amount: s.carrier, assets: [{ assetId: usd, amount: s.want }] }, leg.change];
    if (s.fee > 0n) outs.push({ script: o.feeTo, amount: s.fee });
    const t0 = performance.now();
    const built = await buildTx(chain, [{ ...covenantInput(depositCoin, s.deposit.tree, s.deposit.script, [], DIRECTED_LEAF.fulfill), signer: taker }, leg.input], outs);
    // arkd-cosigned: one submitTx straight to arkd. Emulator-cosigned: through the emulator.
    let txid: string;
    if (via === 'arkd') {
      await attachPrevArkTxs(built.arkTx, built.prevTxids, chain.indexer);
      ({ txid } = await submitToArkd(chain, built.arkTx, built.checkpoints));
    } else ({ txid } = await submitBuilt(chain, built));
    s.fillMs = performance.now() - t0;
    book.coin = await coinAt(chain, book.offer.tree, txid);
    Object.assign(s, { state: 'settled', fillTxid: txid, updatedAt: nowS() });
    log(`filled ${s.rfqId.slice(0, 8)} in ${txid} (${s.fillMs.toFixed(0)} ms)`);
  }

  /** Watch quoted deposits. A deposit first seen after valid_until is never filled (§5); the
   * client reclaims it with `cancel`, which Striker cannot sign and does not need to. */
  let stopped = false;
  const loop = (async () => {
    while (!stopped) {
      for (const s of swaps.values()) {
        if (s.state !== 'quoted') continue;
        try {
          const coin = (await coinsAt(chain, s.deposit.tree)).find(c => BigInt(c.value) >= s.fromAmount);
          if (!coin) continue;
          if (nowS() > s.validUntil) { Object.assign(s, { state: 'refused', reason: 'funded after valid_until', updatedAt: nowS() }); continue; }
          s.state = 'funded'; s.updatedAt = nowS();
          await fill(s, coin);
        } catch (e) {
          Object.assign(s, { state: 'stuck', reason: String((e as Error).message ?? e).slice(0, 300), updatedAt: nowS() });
          log(`fill ${s.rfqId.slice(0, 8)} failed: ${s.reason}`);
        }
      }
      await new Promise(r => setTimeout(r, 250));
    }
  })();

  return {
    pubkey: pub, swaps, book,
    async stop() { stopped = true; await loop; sub.close(); pool.close(o.relays); },
  };
}
