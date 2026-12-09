// Regenerates the Intents covenant vectors from Ark Labs' own package (installed here):
//   cd spike/intents-client && node gen-vectors.mjs asset-swap-directed > ../vectors/asset-swap-directed.json
//   cd spike/intents-client && node gen-vectors.mjs asset-swap-directed-nonce > ../vectors/asset-swap-directed-nonce.json
//   cd spike/intents-client && node gen-vectors.mjs asset-swap-directed-nonce-v2 > ../vectors/asset-swap-directed-nonce-v2.json
import { assetRfqNonce, offerVtxoScript } from '@arkade-os/swap/protocol';
import { asset } from '@arkade-os/sdk';
import { schnorr } from '@noble/curves/secp256k1.js';
const version = process.argv[2] ?? 'asset-swap-directed';
const k = n => schnorr.getPublicKey(new Uint8Array(32).fill(n));
const hex = b => Buffer.from(b).toString('hex');
const unhex = s => Uint8Array.from(Buffer.from(s, 'hex'));
const EMU = unhex('999413c46fa10ada5cbc4bcc79a1d09160c2ba3cfc812705d7a13e5e545fb2a9');
const user = k(111), receiver = k(114), taker = k(112), server = k(2);
const pk = new Uint8Array(34); pk.set([0x51,0x20]); pk.set(receiver,2);
const assetId = Array.from({length:32},(_,i)=>(i+1).toString(16).padStart(2,'0')).join('') + '0100';
const wantAmount = 5_000_000_000n;
// What `createOffer` passes: arkd's unilateralExitDelay, as seconds once it is ≥ 512.
const exitDelay = { type: 'seconds', value: 1536n };
const rfqId = 'ab'.repeat(32);
const nonce = version.startsWith('asset-swap-directed-nonce') ? assetRfqNonce(rfqId) : undefined;
const s = offerVtxoScript({ wantAmount, wantAsset: asset.AssetId.fromString(assetId), makerPkScript: pk, makerPublicKey: user, emulatorPubkey: EMU, taker, exitDelay, ...(nonce && { nonce }) }, server, version);
const f = s.functionByName('fulfill'), c = s.functionByName('cancel'), x = s.functionByName('exit');
console.log(JSON.stringify({ source: `@arkade-os/swap@0.1.22 offerVtxoScript (${version})`, inputs: { receiver: hex(receiver), user: hex(user), taker: hex(taker), server: hex(server), emulator: hex(EMU), assetId, wantAmount: wantAmount.toString(), exitDelaySeconds: exitDelay.value.toString(), ...(nonce && { rfqId, nonce: hex(nonce) }) },
  pkScript: hex(s.pkScript), fulfillArkadeScript: hex(f.arkadeScript), fulfillLeaf: hex(f.leafScript), cancelLeaf: hex(c.leafScript), exitLeaf: hex(x.leafScript),
  leafOrder: s.compiled.map(x => x.name) }, null, 2));
