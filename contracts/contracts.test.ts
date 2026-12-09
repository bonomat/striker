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
