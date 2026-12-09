# Contracts

The covenants Striker settles with, written once in Arkade Language and shared by every
implementation. Rust and TypeScript load the same compiled artifact; golden vectors pin the bytes.

| File                                       | What                                                                                                                                        |
| ------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------- |
| [offer.ark](./offer.ark)                   | The maker's offer: fill at the signed price (sell BTC, sell the asset), renewal by Striker, owner withdraw, unilateral exit                 |
| `offer.json`                               | Its artifact, compiled by `arkadec` 0.2.0. Checked in; never edit by hand                                                                   |
| [loader.ts](./loader.ts)                   | Artifact → scripts, taproot tree, address. arkd is the only co-signer: `<OPERATOR_KEY:fn>` is arkd's key tweaked by `fn`                    |
| [offer.ts](./offer.ts)                     | The offer's constructor values (maker, epoch, asset; Striker's renew key and window), quote encoding, quote tag and signature, fill witness |
| [crates/contracts](../crates/contracts)    | The Rust twin of `loader.ts` and `offer.ts` (`striker-contracts`), on ark-core/ark-script; embeds `offer.json`                              |
| [vectors/offer.json](./vectors/offer.json) | Fixed inputs → Arkade Scripts, leaves (tree order), pkScript, address, quote digest, fill witness                                           |

```sh
cargo install arkade-compiler --version 0.2.0 --locked   # once: the pinned compiler
npm run contracts   # compile offer.ark → offer.json, regenerate vectors/offer.json
npm test            # offline: artifact matches its source; the loader reproduces the vectors
cargo test          # offline: the Rust loader reproduces the same vectors
```

A change to `offer.ark` changes the address of every new offer. Regenerate the artifact and the
vectors in the same commit, and review the vector diff like code.

## Checked so far

- Both loaders, TypeScript and Rust, reproduce `vectors/offer.json` byte for byte: Arkade
  Scripts, leaves, pkScript, address, quote tag and digest, signature, fill witness.
- The loader's owner, exit and Fill leaves equal the spike's hand-built ones for the same keys and
  script, byte for byte.
- On regtest (arkd v0.9.27), the spike's arkd offers are now built from this artifact: Ark Labs'
  Intents client trades against it over Nostr (`npm run harness`, `spike/70`), and arkd itself
  rejects a fill that underpays the maker by one sat (`input 1: … OP_VERIFY failed`, `spike/60`).
- Renewal (`harness/tests/30-renew`): Striker renews an offer through a real batch with arkd as
  the only co-signer (no emulator); script, value and assets carry over and the expiry moves out.
  arkd refuses, at registration, a renewal that changes value, script or assets, adds an onchain
  output, names another or an extra cosigner, comes before the window, or lacks Striker's
  signature, and refuses an offchain spend through the renew leaf.

## Renewal

Offers rest unattended, so Striker renews them: `renew` is a batch-registration-only path whose
leaf needs Striker's key (`striker`), so nobody else can register a renewal and lock the offer out
of fills for a round. The renewed output must keep script, value and assets exactly, which is free
while arkd's intent fee program charges nothing for inputs near expiry (true on Mutinynet and
regtest today); a fee-capped variant is in the spike if that changes. `cosigner` pins Striker's
tree-signer key as the batch's only cosigner, so the renewed tree is signed by arkd and Striker
alone. Quotes are bound to maker, epoch, asset and side, not to the Striker key or window: the
epoch is the maker's explicit nonce, and bumping it is how a maker voids every earlier quote.
