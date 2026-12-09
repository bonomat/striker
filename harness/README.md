# Harness

Black-box tests for Striker. The harness starts the system under test (SUT) as a process and
reaches it only through external interfaces: the launch contract ([sut.ts](./sut.ts)), Nostr RFQ,
and arkd with its indexer. It imports no Striker code, only the shared contract definitions in
[contracts/](../contracts), so the same suite runs against any implementation. The default SUT is
the Rust Striker ([crates/striker](../crates/striker)); `STRIKER_SUT` names another, e.g. the
historical spike adapter (`spike/serve.ts`: Taker A only, one deposit at a time).

```sh
npm run regtest -- start                  # Ark Labs' arkade-regtest, pinned; arkd ≥ v0.9.27
(cd harness/actors/taker-a && npm ci)     # once: Taker A's own pinned dependencies
npm run harness                           # builds the Rust SUT; starts strfry in Docker if no relay answers on :7777
STRIKER_SUT='["./target/release/striker-sut"]' npm run harness   # another SUT
(cd harness/actors/taker-a && node gen-contracts.mjs)              # after bumping @arkade-os/swap: refresh their deposit contract
```

## Pieces

| File                                     | What                                                                                                                                                                                                                           |
| ---------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| [env.ts](./env.ts)                       | The regtest world: arkd version check, relay, faucet, fresh keys, a bank that issues the test asset, indexer views.                                                                                                            |
| [sut.ts](./sut.ts)                       | The launch contract and `launch()`: config in, `wallets` → harness funds them → `ready` with the solver key and each maker's offer address.                                                                                    |
| [actors/taker-a.ts](./actors/taker-a.ts) | Taker A: Ark Labs' Intents client (`@arkade-os/swap`, own lockfile) on its defaults, so `asset-swap-directed-nonce-v2` with arkd as co-signer. `gen-contracts.mjs` copies their deposit contract and vector into `contracts/`. |
| [process.ts](./process.ts)               | Runs a child process that reports JSON events per line.                                                                                                                                                                        |
| [tx.ts](./tx.ts)                         | Hand-built Arkade transactions (asset packet, covenant witnesses), submitted straight to arkd; `refusedByCovenant`.                                                                                                            |
| [tests/](./tests)                        | Scenarios.                                                                                                                                                                                                                     |

## Rules

- **Outcomes are checked on arkd's indexer,** not taken from the SUT: what the client received,
  what each maker's offer sold and was paid, against the maker's own price.
- **Fresh keys every run.** Makers, takers, Striker and the asset issuer get new keys and are funded
  from the faucet; nothing depends on what an earlier run left behind.
- **Goals not met yet are `todo` tests, not skipped ones.** They run and must fail for the stated
  reason (e.g. two fills where one was required), so they turn green when the rewrite gets there.

## Scenarios

| Test                                                                                                        | Status against the default SUT              |
| ----------------------------------------------------------------------------------------------------------- | ------------------------------------------- |
| **10 Taker A**                                                                                              |                                             |
| Taker A alone: quote over Nostr, deposit, settled by arkd                                                   | passes                                      |
| Two Taker A at once against one maker settle in one transaction                                             | passes                                      |
| Two makers: Taker A is quoted the better price                                                              | passes                                      |
| **20 Attacks** (a malicious taker holding a genuine maker quote; each refused by arkd on the maker's input) |                                             |
| The maker's `offerAddress` is `contracts/offer.ark` for its key, epoch and asset                            | passes                                      |
| Control: an honest fill built by the harness settles                                                        | passes                                      |
| Underpaying the maker by one sat                                                                            | refused: price check                        |
| A quote not signed by the maker; a maker quote for another epoch                                            | refused: `OP_CHECKSIGFROMSTACK`             |
| An expired quote; below `min_fill`; below the floor                                                         | refused: each at its own check              |
| The maker's change sent anywhere but the offer                                                              | refused: `OP_TUNNEL` (script not preserved) |
| Two coins of one offer counting one change output (index pairing)                                           | refused on input 1                          |
| **30 Renew** (the harness plays Striker; arkd is the only co-signer)                                        |                                             |
| Striker renews an offer through a batch: same script, value and assets, later expiry                        | passes                                      |
| Renewal with value − 1, another script, assets − 1                                                          | refused at registration: `OP_TUNNEL`        |
| An onchain output; another cosigner; an extra cosigner; before the window                                   | refused: each at its own check              |
| A renewal proof Striker did not sign                                                                        | refused: no signature                       |
| An offchain spend through the renew leaf                                                                    | refused: no intent message                  |
| **40 Taker B** (the TypeScript taker SDK over the Striker API, docs/api.md)                                 |                                             |
| Taker B alone: order, the SDK checks and signs, arkd settles                                                | passes                                      |
| Taker A and Taker B at once against one maker, in one transaction                                           | passes                                      |
| Two makers: Taker B fills at the better price                                                               | passes                                      |
| A taker that never signs is dropped; the round settles without it                                           | passes                                      |
| **70 Covenant paths** (the harness holds the maker key and builds the offers; no SUT)                       |                                             |
| sellBtc fills a pure-sats offer (no units of the asset), then change that holds some                        | passes                                      |
| sellBtc: one unit under the price; below `min_fill`; below the floor; an expired quote                      | refused: each at its own `OP_VERIFY`        |
| sellBtc: a quote signed for the sellUsd side                                                                | refused: `OP_CHECKSIGFROMSTACK`             |
| sellBtc: change sent elsewhere, or at another output index                                                  | refused: `OP_TUNNEL` (script not preserved) |
| sellBtc: two coins of one offer counting one change output                                                  | refused on input 1                          |
| sellUsd with `sold × rate_num` > 2^64: one sat short refused, exact fill settles                            | passes                                      |
| Owner leaf: the maker withdraws with arkd co-signing; without the maker's signature                         | passes; refused                             |
| **Exit** (`npm run harness:exit`, [slow/exit.test.ts](./slow/exit.test.ts): ~30 min of wall clock)          |                                             |
| An offer coin unrolled to L1; the exit leaf refused before the delay, spent by the maker alone after it     | passes                                      |

`HARNESS_DEBUG=1` prints each refusal arkd returned (opcode and position).

The exit test is not part of `npm run harness`: the exit delay is BIP68 time (1536 s), judged by
the median time of past blocks, so it waits in real time and mines a block a minute. On a shared
stack run it as `HARNESS_LOCK=/tmp/striker-harness.lock npm run harness:exit` (not under an outer
`flock`): it then holds the lock only while it broadcasts and mines.

Next: the SDK's refusals of a malicious Striker are tested offline (`sdk/ts/test/check.test.ts`);
end to end once the Rust Striker has a test flag for them. Unhappy Taker A paths (a deposit below
the quote or after `valid_until`, a lapsed quote) are handled by the solver but not yet scenarios.
