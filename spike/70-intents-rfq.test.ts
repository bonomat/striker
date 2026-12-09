// End to end, keys 120–129: Ark Labs' own Intents client asks Striker for a quote over a real
// Nostr relay, funds the deposit it derived itself, and a Striker maker's offer covenant pays it.
//
//   1. client (spike/intents-client: @arkade-os/swap@0.1.22, sdk 0.5.20, separate process)
//      ──rfq_request──▶ strfry ──▶ Striker (spike/solver.ts)
//   2. Striker prices from the maker's signed quote, answers rfq_quote (taker = Striker)
//   3. client verifies the address against its own derivation and funds it
//   4. Striker sees the deposit and settles one Arkade tx: deposit + maker offer → client, maker, fee
//
// Twice: with the client pinned to the separate emulator (asset-swap-directed-nonce, as Ark Labs'
// own e2e and their wallet run it today), and on the client's defaults (asset-swap-directed-nonce-v2,
// arkd co-signs, what their wallet moves to once it drops the pin). The second needs arkd ≥ 0.9.27
// and an arkd-cosigned maker offer.
//
// Needs the regtest stack (`npm run regtest -- start`) and a Nostr relay at STRIKER_RELAY
// (default ws://127.0.0.1:7777). With no relay there, the test starts strfry in Docker.
// The client has its own lockfile: `(cd spike/intents-client && npm ci)` once.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { existsSync } from 'node:fs';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';
import { ArkAddress } from '@arkade-os/sdk';
import {
  ARK_URL, EMULATOR_URL, ESPLORA_URL, coinAt, coinsAt, connect, disposeWallets, hex, publicKey, refillFaucet, regtest, secret,
  waitFor, walletCoins, type Chain,
} from './harness.js';
import { SELL_USD, demoUsd, ensureFunded, minReceived, offerTree, signQuote, sweepOffer, usdOf, type Cosigner, type Quote } from './offer.js';
import { startSolver } from './solver.js';

const USD = 100_000_000n;
const RELAY = process.env.STRIKER_RELAY ?? 'ws://127.0.0.1:7777';
const CLIENT = fileURLToPath(new URL('./intents-client/client.mjs', import.meta.url));
const now = () => BigInt(Math.floor(Date.now() / 1000));

async function relayUp() {
  const reachable = () => new Promise<boolean>(resolve => {
    const ws = new WebSocket(RELAY);
    ws.onopen = () => { ws.close(); resolve(true); };
    ws.onerror = () => resolve(false);
  });
  if (await reachable()) return;
  if (process.env.STRIKER_RELAY) throw new Error(`no Nostr relay at ${RELAY}`);
  // Stock strfry 1.0.4; the image's default write-policy plugin is a pubkey whitelist, so drop it.
  execFileSync('docker', ['run', '-d', '--rm', '--name', 'striker-spike-strfry', '-p', '127.0.0.1:7777:7777',
    '--tmpfs', '/app/strfry-db', '--ulimit', 'nofile=1000000:1000000', '--entrypoint', 'sh', 'dockurr/strfry:1.0.4', '-c',
    'sed \'s#plugin = "/app/write-policy.py"#plugin = ""#\' /etc/strfry.conf.default > /etc/strfry.conf && exec /app/strfry.sh'], { stdio: 'pipe' });
  await waitFor(async () => (await reachable()) || undefined, 'strfry', 30_000);
}

type ClientEvent = { event: string; at: number; [k: string]: any };
/** Runs Ark Labs' client as its own process; `events` resolves each event by name as it arrives. */
function runClient(cfg: Record<string, unknown>) {
  const child = spawn(process.execPath, ['--experimental-eventsource', CLIENT, JSON.stringify(cfg)], { stdio: ['ignore', 'pipe', 'pipe'] });
  const seen: ClientEvent[] = [];
  const waiters: { name: string; resolve: (e: ClientEvent) => void; reject: (e: Error) => void }[] = [];
  let stderr = '';
  child.stderr.on('data', d => { stderr += d; });
  createInterface({ input: child.stdout }).on('line', line => {
    let e: ClientEvent;
    try { e = { ...JSON.parse(line), at: performance.now() }; } catch { return; }
    seen.push(e);
    for (const w of waiters.splice(0)) {
      if (w.name === e.event) w.resolve(e);
      else if (e.event === 'error') w.reject(new Error(`client ${e.name}: ${e.message}`));
      else waiters.push(w);
    }
  });
  child.on('exit', code => { for (const w of waiters.splice(0)) w.reject(new Error(`client exited ${code} before "${w.name}"\n${stderr.slice(-2000)}`)); });
  return {
    seen,
    next(name: string, ms = 120_000): Promise<ClientEvent> {
      const hit = seen.find(e => e.event === name);
      if (hit) return Promise.resolve(hit);
      const err = seen.find(e => e.event === 'error');
      if (err && name !== 'error') return Promise.reject(new Error(`client ${err.name}: ${err.message}`));
      return new Promise((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error(`client: no "${name}" in ${ms} ms\n${stderr.slice(-2000)}`)), ms);
        waiters.push({ name, resolve: e => { clearTimeout(timer); resolve(e); }, reject: e => { clearTimeout(timer); reject(e); } });
      });
    },
    exited: new Promise<number | null>(resolve => child.on('exit', resolve)),
    kill: () => child.kill(),
  };
}

test('Ark Labs\' Intents client trades against a Striker maker through Striker, over Nostr', { timeout: 900_000 }, async t => {
  t.after(disposeWallets);
  if (!existsSync(new URL('./intents-client/node_modules/@arkade-os/swap', import.meta.url)))
    throw new Error('Install the client first: (cd spike/intents-client && npm ci)');
  await relayUp();
  const chain: Chain = await connect();
  const maker = await ensureFunded(chain, 120, 0);
  const strikerWallet = await ensureFunded(chain, 122, 0);   // Striker's fee address

  for (const id of (await walletCoins(chain, maker)).flatMap(c => (c.assets ?? []).map(a => a.assetId)))
    for (const cosigner of ['emulator', 'arkd', 'both'] as const) await sweepOffer(chain, offerTree(chain, maker.publicKey, 0n, id, 1536n, cosigner), maker);
  await ensureFunded(chain, 120, 400_000);
  const usd = await demoUsd(chain, maker);
  const quote: Quote = { side: SELL_USD, rateNum: 1n, rateDen: 100_000n, floor: 0n, minFill: 1n * USD, expiry: now() + 3_600n };
  const want = 50n * USD, pay = minReceived(quote, want), fee = 500n, carrier = chain.dust;

  let tamper: ((q: Record<string, any>) => Record<string, any>) | undefined;
  const lines: string[] = [];
  /** The maker rests 100 000 sats + 1 000 USD at 100 000 USD/BTC; Striker (key `n`) holds its signed quote. */
  async function market(cosigner: Cosigner | 'both', n: number) {
    const offer = offerTree(chain, maker.publicKey, 0n, usd, 1536n, cosigner);
    const coin = await coinAt(chain, offer.tree, await maker.wallet.send({ address: offer.address, amount: 100_000, assets: [{ assetId: usd, amount: 1_000n * USD }] }));
    t.after(() => sweepOffer(chain, offer, maker).catch(() => undefined));
    const solver = startSolver({
      chain, relays: [RELAY], secret: secret(n), feeSats: fee, feeTo: strikerWallet.pkScript,
      book: { offer, coin, quote, ...signQuote(offer, quote, secret(120)) },
      tamper: q => (tamper ? tamper(q) : q), log: l => { lines.push(`${cosigner}: ${l}`); if (process.env.SPIKE_DEBUG) console.error(`striker: ${l}`); },
    });
    t.after(() => solver.stop());
    assert.equal(solver.pubkey, hex(publicKey(n)));
    return { offer, start: coin, solver };
  }
  const clientCfg = (solverPubkey: string, n: number, needSats: number, pinEmulator: boolean) => ({
    secretHex: hex(secret(n)), arkUrl: ARK_URL, emulatorUrl: EMULATOR_URL, esploraUrl: ESPLORA_URL,
    relays: [RELAY], solverPubkey, wantAsset: usd, amount: want.toString(),
    maxFromAmount: (pay + fee + carrier).toString(), needSats,
    // Pinned: their own e2e does this to get emulator-cosigned covenants. Unpinned: the client's
    // default, arkd's own key (nonce-v2 first); their wallet uses it once it drops the emulator pin.
    ...(pinEmulator && { emulatorPubkey: '02' + hex(chain.emulatorKey) }),
  });

  /** One trade, client key `n`, end to end; asserts every party's outcome. */
  async function trade(m: Awaited<ReturnType<typeof market>>, n: number, pinEmulator: boolean, version: string) {
    const client = runClient(clientCfg(m.solver.pubkey, n, Number(pay + fee + carrier) + 5_000, pinEmulator));
    try {
      const ready = await client.next('ready', 60_000);
      // Reruns reuse client keys. Count plain sats only: the carrier coin holding last run's USD is not spendable sats to the wallet.
      const have = (await coinsAt(chain, { pkScript: ArkAddress.decode(ready.address).pkScript }))
        .filter(c => !c.assets?.length).reduce((s, c) => s + BigInt(c.value), 0n);
      const need = pay + fee + carrier + 5_000n;
      if (have < need) {
        refillFaucet(Number(need));
        regtest('ark', 'send', '--to', ready.address, '--amount', String(need - have), '--password', 'secret');
      }

      const requesting = await client.next('requesting');
      const q = await client.next('quote');
      const funded = await client.next('funded');
      const settled = await client.next('settled', 120_000);

      // 2. Striker's quote, as the client accepted it.
      assert.equal(q.quote.contract_version, version);
      assert.equal(q.quote.solver_pubkey, m.solver.pubkey);
      assert.equal(q.quote.to_amount, want.toString());
      assert.equal(q.quote.from_amount, (pay + fee + carrier).toString());
      assert.equal(q.address, q.quote.profile.offer_address, 'client derived the same address Striker quoted');
      const swap = m.solver.swaps.get(q.rfqId)!;
      assert.equal(swap.address, q.address);

      // 4. Settled: Striker's status reports the fill, and its output 0 pays the client's own script.
      assert.equal(settled.status.state, 'settled');
      assert.equal(settled.status.profile.fill_txid, swap.fillTxid);
      const payout = (await coinsAt(chain, { pkScript: ArkAddress.decode(ready.address).pkScript })).find(c => c.txid === swap.fillTxid && c.vout === 0);
      assert.ok(payout, 'client payout at output 0 of the fill');
      assert.equal(usdOf(payout!, usd), want);

      // The maker was paid out of the client's deposit; Striker took only the fee.
      const change = await coinAt(chain, m.offer.tree, swap.fillTxid);
      assert.equal(BigInt(change.value), BigInt(m.start.value) + pay, 'maker change gains the payment');
      assert.equal(usdOf(change, usd), usdOf(m.start, usd) - want, 'maker change keeps the rest of its USD');
      m.start = change;   // the next trade on this market spends the change
      const feeCoin = (await walletCoins(chain, strikerWallet)).find(c => c.txid === swap.fillTxid && c.vout === 2);
      assert.equal(BigInt(feeCoin?.value ?? 0), fee);

      t.diagnostic(`${version}: quote round trip over Nostr (client-side, incl. operator info + derivation) ${(q.at - requesting.at).toFixed(0)} ms; Striker fill submit ${swap.fillMs!.toFixed(0)} ms; client saw settled ${(settled.at - funded.at).toFixed(0)} ms after funding`);
    } finally { client.kill(); }
  }

  const viaEmulator = await market('emulator', 122);
  await t.test('the client refuses to fund when Striker quotes an address it cannot derive', async () => {
    // Striker points the client at an address that is not the covenant the client derives.
    tamper = q => ({ ...q, profile: { offer_address: viaEmulator.offer.address, offer_pk_script: hex(viaEmulator.offer.tree.pkScript) } });
    const client = runClient(clientCfg(viaEmulator.solver.pubkey, 123, 0, true));
    try {
      const err = await client.next('error');
      assert.match(`${err.name}: ${err.message}`, /AddressMismatch|QuoteVerificationFailed|lockup_address/);
      assert.ok(!client.seen.some(e => e.event === 'funded'), 'nothing funded');
      t.diagnostic(`client refused: ${err.name}: ${err.message.slice(0, 200)}`);
    } finally { tamper = undefined; client.kill(); }
  });

  await t.test('client pinned to the emulator: asset-swap-directed-nonce, settled through the emulator', () =>
    trade(viaEmulator, 121, true, 'asset-swap-directed-nonce'));

  await t.test('client on its defaults (arkd as co-signer): asset-swap-directed-nonce-v2, settled by arkd alone', async () =>
    trade(await market('arkd', 124), 125, false, 'asset-swap-directed-nonce-v2'));

  // One offer coin with Fill leaves for both co-signers: the same liquidity serves a mainnet-style
  // client (emulator pinned) and a mutinynet-style one (defaults), one after the other.
  const both = await market('both', 126);
  await t.test('one dual-cosigner offer: an emulator-pinned client, settled through the emulator', () =>
    trade(both, 127, true, 'asset-swap-directed-nonce'));
  await t.test('the same offer\'s change: a default client, nonce-v2, settled by arkd alone', () =>
    trade(both, 128, false, 'asset-swap-directed-nonce-v2'));

  t.after(() => { for (const l of lines) t.diagnostic(`striker ${l}`); });
});
