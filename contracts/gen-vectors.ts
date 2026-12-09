// Writes contracts/vectors/offer.json: fixed inputs → every byte the offer contract derives.
// Each loader (TypeScript here, Rust later) must reproduce it exactly.
//   node --import tsx contracts/gen-vectors.ts
import { schnorr, secp256k1 } from '@noble/curves/secp256k1.js';
import { mkdirSync, writeFileSync } from 'node:fs';
import { encodeQuote, offerContract, type Quote, quoteDigest, quoteTagHash, SELL_BTC, SELL_USD } from './offer.js';

const hex = (b: Uint8Array) => Buffer.from(b).toString('hex');
const key = (n: number) => new Uint8Array(32).fill(n);

export function offerVectors() {
  const operator = { key: schnorr.getPublicKey(key(0x0a)), exitDelaySeconds: 1536n };
  const makerSecret = key(0x0b);
  const terms = {
    maker: schnorr.getPublicKey(makerSecret),
    epoch: 7n,
    asset: hex(key(0x0c)) + '0100',
    striker: secp256k1.getPublicKey(key(0x0d), true),
    renewWindow: 43_200n,
  };
  const c = offerContract(terms, operator);
  const quote: Quote = {
    side: SELL_USD,
    rateNum: 1n,
    rateDen: 100_000n,
    floor: 0n,
    minFill: 100_000_000n,
    expiry: 1_800_000_000n,
  };
  const message = encodeQuote(quote), digest = quoteDigest(terms, quote.side, message);
  // Fixed aux bytes make the BIP340 signature deterministic, so it can be pinned too.
  const signature = schnorr.sign(digest, makerSecret, new Uint8Array(32));
  return {
    description:
      'Offer contract (contracts/offer.ark → offer.json) instantiated with fixed inputs. Keys are x-only hex except striker (compressed); leaves are in tree order.',
    inputs: {
      operatorKey: hex(operator.key),
      exitDelaySeconds: operator.exitDelaySeconds.toString(),
      maker: hex(terms.maker),
      epoch: terms.epoch.toString(),
      asset: terms.asset,
      striker: hex(terms.striker),
      renewWindow: terms.renewWindow.toString(),
    },
    quoteTagHash: { sellBtc: hex(quoteTagHash(terms, SELL_BTC)), sellUsd: hex(quoteTagHash(terms, SELL_USD)) },
    arkadeScripts: { sellBtc: hex(c.arkade.sellBtc!), sellUsd: hex(c.arkade.sellUsd!), renew: hex(c.renew) },
    leaves: Object.entries(c.leafScripts).map(([name, script]) => ({ name, script: hex(script) })),
    pkScript: hex(c.tree.pkScript),
    address: c.address('tark', operator.key),
    quote: {
      fields: Object.fromEntries(Object.entries(quote).map(([k, v]) => [k, v.toString()])),
      makerSecret: hex(makerSecret),
      encoded: hex(message),
      digest: hex(digest),
      signatureAuxZero: hex(signature),
      fillWitness: c.fillWitness(quote.side, message, signature).map(hex),
    },
  };
}

if (import.meta.url === `file://${process.argv[1]}`) {
  mkdirSync(new URL('./vectors/', import.meta.url), { recursive: true });
  writeFileSync(new URL('./vectors/offer.json', import.meta.url), JSON.stringify(offerVectors(), null, 2) + '\n');
  console.log('wrote contracts/vectors/offer.json');
}
