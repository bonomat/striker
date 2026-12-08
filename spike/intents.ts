// Ark Labs' Arkade Intents asset swap (directed), rebuilt with our SDK so a Striker fill can
// spend an Intents deposit. Source: `asset-swap-directed.ark` in `@arkade-os/swap@0.1.22`:
//
//   function fulfill() {                       // covenant: [taker, server, emulator⊕script]
//     int i = this.activeInputIndex;
//     require(tx.outputs[i].assets.lookup(assetTxid, assetGroupIndex) >= amount);
//     require(tx.outputs[i].script.version == 1 && tx.outputs[i].script.program == receiver);
//   }
//   function cancel(userSig, serverSig)        // [user, server]
//   exit                                       // [user] after CSV, when the client sets exitDelay
//
// `asset-swap-directed-nonce` is the same covenant with `<nonce> OP_DROP` in front of `fulfill`,
// nonce = SHA256("arkade/asset-rfq-nonce/v1" ‖ rfq_id), so two requests on identical terms get
// different deposit addresses. `vectors/asset-swap-directed-nonce.json` pins that variant.
// `asset-swap-directed-nonce-v2` is the same script with `fulfill` as `[taker, server⊕script]`:
// arkd's own key, tweaked, instead of server + a separate emulator. arkd ≥ 0.9.27 signs it.
//
// `createOffer` always sets exitDelay to arkd's unilateralExitDelay, so a real client's deposit
// has all three leaves.
//
// `vectors/asset-swap-directed.json` pins these bytes to the package's own `offerVtxoScript`.
import { arkade, MultisigTapscript, VtxoScript } from '@arkade-os/sdk';
import { sha256 } from '@noble/hashes/sha2.js';
import { exitLeaf } from './harness.js';
import { assetBytes } from './offer.js';

type Ops = Parameters<typeof arkade.ArkadeScript.encode>[0];

export interface DirectedSwap {
  /** Witness program (32 bytes) of the client's payout address: an Ark address, not a bare key. */
  receiver: Uint8Array;
  /** Client's x-only key for the cooperative `cancel` leaf. */
  user: Uint8Array;
  /** The quoting solver. Only it can complete `fulfill`; for Striker this is Striker's key. */
  taker: Uint8Array;
  server: Uint8Array;
  emulator: Uint8Array;
  /** Asset the client wants and the least it accepts at the output paired with its deposit. */
  assetId: string;
  wantAmount: bigint;
  /** CSV seconds of the client's unilateral `exit` leaf; omitted means no exit leaf. */
  exitDelay?: bigint;
  /** `asset-swap-directed-nonce` only: `rfqNonce(rfq_id)`. */
  nonce?: Uint8Array;
  /** `asset-swap-directed-nonce-v2`: arkd co-signs `fulfill` itself (no separate emulator key). */
  operatorSigns?: boolean;
}

/** The nonce `asset-swap-directed-nonce` commits to: SHA256("arkade/asset-rfq-nonce/v1" ‖ rfq_id bytes). */
export const rfqNonce = (rfqId: string) => sha256(new Uint8Array([...new TextEncoder().encode('arkade/asset-rfq-nonce/v1'), ...Buffer.from(rfqId, 'hex')]));

/** The `fulfill` Arkade script: the output at this input's index pays `receiver` ≥ `wantAmount` of the asset. */
export function fulfillScript(p: DirectedSwap): Uint8Array {
  const id = assetBytes(p.assetId);
  const gidx = new DataView(id.buffer, id.byteOffset + 32, 2).getUint16(0, true);
  const ops: Ops = [
    ...(p.nonce ? [p.nonce, 'DROP'] as Ops : []),
    'PUSHCURRENTINPUTINDEX', 'DUP', id.slice(0, 32).reverse(), gidx, 'INSPECTOUTASSETLOOKUP', 'VERIFY',
    p.wantAmount, 'GREATERTHANOREQUAL', 'VERIFY',
    'INSPECTOUTPUTSCRIPTPUBKEY', 1, 'NUMEQUALVERIFY', p.receiver, 'EQUAL',
  ];
  return arkade.ArkadeScript.encode(ops);
}

export const DIRECTED_LEAF = { fulfill: 0, cancel: 1, exit: 2 } as const;
export function directedSwapTree(p: DirectedSwap) {
  const script = fulfillScript(p);
  const fulfill = MultisigTapscript.encode({ pubkeys: p.operatorSigns
    ? [p.taker, arkade.computeArkadeScriptPublicKey(p.server, script)]
    : [p.taker, p.server, arkade.computeArkadeScriptPublicKey(p.emulator, script)] }).script;
  const cancel = MultisigTapscript.encode({ pubkeys: [p.user, p.server] }).script;
  const exit = p.exitDelay === undefined ? undefined : exitLeaf(p.user, p.exitDelay);
  return { script, fulfill, cancel, exit, tree: new VtxoScript(exit ? [fulfill, cancel, exit] : [fulfill, cancel]) };
}
