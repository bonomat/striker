// Striker as an Arkade Intents solver (keys 110–119). An Intents client funds Ark Labs' directed
// asset-swap deposit naming Striker as the taker; Striker fills it from a maker's offer covenant in
// one transaction, fronting nothing:
//
//   in 0  client deposit (fulfill: Striker sig + emulator)  → out 0  client: wanted USD + carrier
//   in 1  maker offer    (Fill sell-USD, signed quote)      → out 1  maker change: USD − sold, sats + paid
//                                                             out 2  Striker fee (sats)
//
// Both covenants pair an input with the output at its own index, so they compose.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { SingleKey } from '@arkade-os/sdk';
import { coinAt, connect, submitToArkd, disposeWallets, publicKey, refused, secret, submitBuilt, walletCoins, type Chain } from './harness.js';
import { SELL_USD, buildTx, covenantInput, demoUsd, ensureFunded, makerLeg, minReceived, offerTree, signQuote, sweepOffer, usdOf, type Coin, type Quote, type TxInput, type TxOutput } from './offer.js';
import { DIRECTED_LEAF, directedSwapTree, rfqNonce, type DirectedSwap } from './intents.js';
import { randomBytes } from 'node:crypto';
import { attachPrevArkTxs } from '@arkade-os/sdk';

const USD = 100_000_000n;
const hex = (b: Uint8Array) => Buffer.from(b).toString('hex');
const now = () => BigInt(Math.floor(Date.now() / 1000));

for (const version of ['asset-swap-directed', 'asset-swap-directed-nonce', 'asset-swap-directed-nonce-v2']) test(`${version} covenant matches @arkade-os/swap@0.1.22 byte for byte`, () => {
  const v = JSON.parse(readFileSync(new URL(`./vectors/${version}.json`, import.meta.url), 'utf8'));
  const u = (s: string) => Uint8Array.from(Buffer.from(s, 'hex'));
  if (v.inputs.rfqId) assert.equal(hex(rfqNonce(v.inputs.rfqId)), v.inputs.nonce);
  const d = directedSwapTree({ receiver: u(v.inputs.receiver), user: u(v.inputs.user), taker: u(v.inputs.taker), server: u(v.inputs.server), emulator: u(v.inputs.emulator),
    assetId: v.inputs.assetId, wantAmount: BigInt(v.inputs.wantAmount), exitDelay: BigInt(v.inputs.exitDelaySeconds), ...(v.inputs.rfqId && { nonce: rfqNonce(v.inputs.rfqId) }), operatorSigns: version.endsWith('-v2') });
  assert.equal(hex(d.script), v.fulfillArkadeScript);
  assert.equal(hex(d.fulfill), v.fulfillLeaf);
  assert.equal(hex(d.cancel), v.cancelLeaf);
  assert.equal(hex(d.exit!), v.exitLeaf);
  assert.deepEqual(v.leafOrder, ['fulfill', 'cancel', 'exit']);
  assert.equal(hex(d.tree.pkScript), v.pkScript);
});

test('Striker fills an Intents deposit from a maker offer covenant', { timeout: 600_000 }, async t => {
  t.after(disposeWallets);
  const chain: Chain = await connect();
  const maker = await ensureFunded(chain, 110, 0);
  const client = await ensureFunded(chain, 111, 200_000);
  const striker = SingleKey.fromPrivateKey(secret(112));
  const strikerKey = publicKey(112);
  const strikerWallet = await ensureFunded(chain, 112, 0);   // receives the fee

  for (const epoch of [0n]) for (const id of (await walletCoins(chain, maker)).flatMap(c => (c.assets ?? []).map(a => a.assetId)))
    await sweepOffer(chain, offerTree(chain, maker.publicKey, epoch, id), maker);
  await ensureFunded(chain, 110, 300_000);
  const usd = await demoUsd(chain, maker);

  // Maker rests liquidity: 100 000 sats + 1 000 USD at 100 000 USD/BTC (1 unit = 1/100 000 sat).
  const offer = offerTree(chain, maker.publicKey, 0n, usd);
  let offerCoin: Coin = await coinAt(chain, offer.tree, await maker.wallet.send({ address: offer.address, amount: 100_000, assets: [{ assetId: usd, amount: 1_000n * USD }] }));
  const quote: Quote = { side: SELL_USD, rateNum: 1n, rateDen: 100_000n, floor: 0n, minFill: 1n * USD, expiry: now() + 600n };

  // Client buys 50 USD. The Intents quote (Striker's RFQ answer) prices it at 50 000 sats + 330
  // carrier + 500 fee; the client funds the directed deposit naming Striker as taker.
  const want = 50n * USD, carrier = BigInt(chain.dust), fee = 500n;
  const pay = minReceived(quote, want);                                       // 50 000 sats to the maker
  const terms = (over: Partial<DirectedSwap> = {}): DirectedSwap => ({ receiver: client.pkScript.slice(2), user: client.publicKey, taker: strikerKey, server: chain.server,
    emulator: chain.emulatorKey, assetId: usd, wantAmount: want, exitDelay: BigInt(chain.info.unilateralExitDelay), ...over });
  const deposit = directedSwapTree(terms());
  const depositTxid = await client.wallet.send({ address: deposit.tree.address('tark', chain.server).encode(), amount: Number(pay + carrier + fee) });
  const depositCoin = await coinAt(chain, deposit.tree, depositTxid);

  /** in 0 the deposit (fulfill), in 1 the maker (Fill sell-USD); `signer` signs the deposit's taker slot. */
  async function fill(o: { signer?: SingleKey | null; payUsd?: bigint; payTo?: Uint8Array; maker?: Coin; dep?: { tree: typeof deposit.tree; script: Uint8Array; coin: Coin } } = {}) {
    const dep = o.dep ?? { tree: deposit.tree, script: deposit.script, coin: depositCoin };
    const { message, signature } = signQuote(offer, quote, secret(110));
    const leg = makerLeg({ offer, coin: o.maker ?? offerCoin, quote, message, signature, sold: want, received: pay });
    const depositIn: TxInput = { ...covenantInput(dep.coin, dep.tree, dep.script, [], DIRECTED_LEAF.fulfill), signer: o.signer === null ? undefined : o.signer ?? striker };
    const outs: TxOutput[] = [
      { script: o.payTo ?? client.pkScript, amount: carrier, assets: [{ assetId: usd, amount: o.payUsd ?? want }] },
      leg.change,
      { script: strikerWallet.pkScript, amount: fee },
    ];
    // The maker's USD that does not go to the client stays in its change; the client's sats pay the maker and the fee.
    if (o.payUsd !== undefined && o.payUsd < want) outs[1] = { ...leg.change, assets: [{ assetId: usd, amount: usdOf(o.maker ?? offerCoin, usd) - o.payUsd }] };
    return buildTx(chain, [depositIn, leg.input], outs);
  }
  await t.test('only the quoting solver can fill: a valid covenant spend without its signature is rejected', async () => {
    // An observer who reads the deposit can build the same tx but cannot sign the taker slot.
    let msg = '';
    await assert.rejects(async () => submitBuilt(chain, await fill({ signer: null })), e => { msg = String((e as Error).message); return true; });
    assert.doesNotMatch(msg, /failed to execute arkade script/, 'must fail on the missing signature, not on the covenant');
    t.diagnostic(`no-solver-signature rejection: ${msg.slice(0, 300)}`);
  });
  await t.test('underpaying the client is refused by the Intents covenant', async () => {
    await refused(async () => submitBuilt(chain, await fill({ payUsd: want - 1n })), /input 0: .*position=45: OP_VERIFY failed/);
  });
  await t.test('paying someone other than the client is refused', async () => {
    await refused(async () => submitBuilt(chain, await fill({ payTo: strikerWallet.pkScript })), /input 0: .*OP_EQUAL/);
  });

  await t.test('one tx: client gets 50 USD, maker gets 50 000 sats, Striker gets the fee, no Striker float', async () => {
    const before = BigInt(offerCoin.value);
    const t0 = performance.now();
    const { txid } = await submitBuilt(chain, await fill());
    const ms = performance.now() - t0;
    offerCoin = await coinAt(chain, offer.tree, txid);
    assert.equal(BigInt(offerCoin.value), before + pay, 'maker change gains the payment');
    assert.equal(usdOf(offerCoin, usd), 950n * USD, 'maker change keeps the rest of its USD');
    const paid = (await walletCoins(chain, client)).find(c => c.txid === txid && c.vout === 0);
    assert.ok(paid, 'client payout at output 0');
    assert.equal(usdOf(paid!, usd), want);
    const fee0 = (await walletCoins(chain, strikerWallet)).find(c => c.txid === txid && c.vout === 2);
    assert.equal(BigInt(fee0?.value ?? 0), fee);
    t.diagnostic(`fill tx ${txid}: emulator submitTx + attachPrevArkTxs ${ms.toFixed(0)} ms`);
  });

  // asset-swap-directed-nonce-v2: arkd co-signs `fulfill` itself. Its key tweak cannot share a tx
  // with a separately emulator-signed input, so the maker's offer moves to arkd's key as well.
  const offerA = offerTree(chain, maker.publicKey, 0n, usd, 1536n, 'arkd');
  await sweepOffer(chain, offerA, maker);
  let offerACoin: Coin = await coinAt(chain, offerA.tree, await maker.wallet.send({ address: offerA.address, amount: 100_000, assets: [{ assetId: usd, amount: 1_000n * USD }] }));
  const signedA = signQuote(offerA, quote, secret(110));
  async function depositV2() {
    const v2 = directedSwapTree(terms({ nonce: rfqNonce(randomBytes(32).toString('hex')), operatorSigns: true }));
    const coin = await coinAt(chain, v2.tree, await client.wallet.send({ address: v2.tree.address('tark', chain.server).encode(), amount: Number(pay + carrier + fee) }));
    return { ...v2, coin };
  }
  async function fillV2(dep: Awaited<ReturnType<typeof depositV2>>, o: { signer?: SingleKey | null; payUsd?: bigint; received?: bigint; withOffer?: typeof offer; withCoin?: Coin } = {}) {
    const book = o.withOffer ?? offerA, coin = o.withCoin ?? offerACoin;
    const sig = o.withOffer ? signQuote(book, quote, secret(110)) : signedA;
    const leg = makerLeg({ offer: book, coin, quote, ...sig, sold: want, received: o.received ?? pay });
    const outs: TxOutput[] = [{ script: client.pkScript, amount: carrier, assets: [{ assetId: usd, amount: o.payUsd ?? want }] }, leg.change, { script: strikerWallet.pkScript, amount: pay + fee - (o.received ?? pay) }];
    if (o.payUsd !== undefined && o.payUsd < want) outs[1] = { ...leg.change, assets: [{ assetId: usd, amount: usdOf(coin, usd) - o.payUsd }] };
    const built = await buildTx(chain, [{ ...covenantInput(dep.coin, dep.tree, dep.script, [], DIRECTED_LEAF.fulfill), signer: o.signer === null ? undefined : o.signer ?? striker }, leg.input], outs);
    await attachPrevArkTxs(built.arkTx, built.prevTxids, chain.indexer);
    return built;
  }
  // One deposit serves every case: refusals leave it unspent, the last test fills it.
  const dV2 = await depositV2();
  const viaArkd = async (b: Awaited<ReturnType<typeof fillV2>>) => submitToArkd(chain, b.arkTx, b.checkpoints);

  await t.test('nonce-v2: only the quoting solver can fill', async () => {
    const d = dV2;
    await assert.rejects(async () => viaArkd(await fillV2(d, { signer: null })), /missing tapscript spend sig in ark tx input 0/);
  });
  await t.test('nonce-v2: arkd itself refuses underpaying the client', async () => {
    // The nonce push moves the amount VERIFY from 45 to 79.
    const d = dV2;
    await refused(async () => viaArkd(await fillV2(d, { payUsd: want - 1n })), /input 0: .*position=79: OP_VERIFY failed/);
  });
  await t.test('nonce-v2: arkd itself enforces the maker\'s signed quote', async () => {
    const d = dV2;
    await refused(async () => viaArkd(await fillV2(d, { received: pay - 1n })), /input 1: .*OP_VERIFY failed/);
  });
  await t.test('nonce-v2: cannot share a tx with an emulator-signed offer, by either route', async () => {
    const d = dV2;
    // The emulator demands arkd's tweaked-key signature up front; arkd has no emulator signature.
    await assert.rejects(async () => submitBuilt(chain, await fillV2(d, { withOffer: offer, withCoin: offerCoin })), /checkpoint 0: missing signature for/);
    await assert.rejects(async () => viaArkd(await fillV2(d, { withOffer: offer, withCoin: offerCoin })), /missing tapscript spend sig in ark tx input 1/);
  });
  await t.test('nonce-v2: one tx straight to arkd, no emulator at all', async () => {
    const d = dV2;
    const before = BigInt(offerACoin.value);
    const t0 = performance.now();
    const { txid, finalizedOnSubmit } = await viaArkd(await fillV2(d));
    const ms = performance.now() - t0;
    assert.ok(finalizedOnSubmit, 'arkd finalized inside submitTx');
    offerACoin = await coinAt(chain, offerA.tree, txid);
    assert.equal(BigInt(offerACoin.value), before + pay);
    const paid = (await walletCoins(chain, client)).find(c => c.txid === txid && c.vout === 0);
    assert.equal(usdOf(paid!, usd), want);
    t.diagnostic(`nonce-v2 fill ${txid}: arkd submitTx ${ms.toFixed(0)} ms`);
  });

  t.after(() => sweepOffer(chain, offer, maker).catch(() => undefined));
  t.after(() => sweepOffer(chain, offerA, maker).catch(() => undefined));
});
