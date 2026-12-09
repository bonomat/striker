// Offline checks on the shared contract definitions: the checked-in artifact is compiled from the
// checked-in source, and the TypeScript loader reproduces the golden vectors byte for byte.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { offerVectors } from './gen-vectors.js';
import { OFFER_ARTIFACT } from './offer.js';

const read = (p: string) => readFileSync(new URL(p, import.meta.url), 'utf8');

test('offer.json is compiled from offer.ark as checked in (arkadec 0.2.0)', () => {
  const a = OFFER_ARTIFACT as any;
  assert.equal(a.compiler?.name, 'arkadec');
  assert.equal(a.compiler?.version, '0.2.0', 'recompile with the pinned arkadec: see contracts/README.md');
  const bundled = Object.values(a.source?.files ?? {}) as string[];
  assert.equal(bundled.length, 1);
  assert.equal(
    bundled[0],
    read('./offer.ark'),
    'offer.ark changed since offer.json was compiled: run npm run contracts',
  );
});

test('the TypeScript loader reproduces vectors/offer.json', () => {
  assert.deepEqual(offerVectors(), JSON.parse(read('./vectors/offer.json')));
});

test('the vectors cover a sellBtc quote and an asset group index at the script-number sign boundary', () => {
  const v = JSON.parse(read('./vectors/offer.json'));
  assert.equal(v.quote.fields.side, '1', 'quote: the maker sells the asset');
  assert.equal(v.quoteSellBtc.fields.side, '0', 'quoteSellBtc: the maker sells sats');
  assert.notDeepEqual(v.quoteSellBtc.fillWitness, v.quote.fillWitness);
  // gidx 0x8000 (u16 LE `0080`) is a 3-byte script number: push 03, then 00 80 00.
  assert.match(v.highGroupIndex.asset, /0080$/);
  assert.ok(v.highGroupIndex.arkadeScripts.sellUsd.startsWith('03008000'), 'gidx pushed as 3-byte script number');
  assert.notEqual(v.highGroupIndex.address, v.address);
});
