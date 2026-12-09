# Harness

Black-box tests for Striker. The harness starts the system under test (SUT) as a process and
reaches it only through external interfaces: the launch contract ([sut.ts](./sut.ts)), Nostr RFQ,
and arkd with its indexer. It imports no Striker code, so the same suite runs against the spike
today and the Rust Striker and maker later.

```sh
npm run regtest -- start                  # Ark Labs' arkade-regtest, pinned; arkd ≥ v0.9.27
(cd harness/actors/taker-a && npm ci)     # once: Taker A's own pinned dependencies
npm run harness                           # starts strfry in Docker if no relay answers on :7777
STRIKER_SUT='["./target/release/striker-sut"]' npm run harness   # another SUT
```

## Pieces

| File | What |
|---|---|
| [env.ts](./env.ts) | The regtest world: arkd version check, relay, faucet, fresh keys, a bank that issues the test asset, indexer views. |
| [sut.ts](./sut.ts) | The launch contract and `launch()`: config in, `wallets` → harness funds them → `ready` with the solver key and each maker's offer address. |
| [actors/taker-a.ts](./actors/taker-a.ts) | Taker A: Ark Labs' Intents client (`@arkade-os/swap`, own lockfile) on its defaults, so `asset-swap-directed-nonce-v2` with arkd as co-signer. |
| [process.ts](./process.ts) | Runs a child process that reports JSON events per line. |
| [tests/](./tests) | Scenarios. |

## Rules

- **Outcomes are checked on arkd's indexer,** not taken from the SUT: what the client received,
  what each maker's offer sold and was paid, against the maker's own price.
- **Fresh keys every run.** Makers, takers, Striker and the asset issuer get new keys and are funded
  from the faucet; nothing depends on what an earlier run left behind.
- **Goals not met yet are `todo` tests, not skipped ones.** They run and must fail for the stated
  reason (e.g. two fills where one was required), so they turn green when the rewrite gets there.

## Scenarios

| Test | Status against the spike |
|---|---|
| Taker A alone: quote over Nostr, deposit, settled by arkd | passes |
| Two Taker A at once against one maker settle in one transaction | todo: the spike fills one deposit at a time |
| Two makers: Taker A is quoted the better price | todo: the spike holds one maker book |

Next: the attacker suite (a malicious taker and a malicious Striker, each refused by arkd), then
Taker B once the Striker API is specified.
