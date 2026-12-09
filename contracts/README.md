# Contracts

The covenants Striker settles with, written once in Arkade Language and shared by every
implementation. Rust and TypeScript load the same compiled artifact; golden vectors pin the bytes.

| File | What |
|---|---|
| [offer.ark](./offer.ark) | The maker's offer: fill at the signed price (sell BTC, sell the asset), owner withdraw, unilateral exit |
| `offer.json` | Its artifact, compiled by `arkadec` 0.2.0. Checked in; never edit by hand |
| [loader.ts](./loader.ts) | Artifact → scripts, taproot tree, address. arkd is the only co-signer: `<OPERATOR_KEY:fn>` is arkd's key tweaked by `fn` |
| [offer.ts](./offer.ts) | The offer's constructor values, quote encoding, quote tag and signature, fill witness |
| [vectors/offer.json](./vectors/offer.json) | Fixed inputs → Arkade Scripts, leaves (tree order), pkScript, address, quote digest, fill witness |

```sh
cargo install arkade-compiler --version 0.2.0 --locked   # once: the pinned compiler
npm run contracts   # compile offer.ark → offer.json, regenerate vectors/offer.json
npm test            # offline: artifact matches its source; the loader reproduces the vectors
```

A change to `offer.ark` changes the address of every new offer. Regenerate the artifact and the
vectors in the same commit, and review the vector diff like code.

## Checked so far

- The loader's owner, exit and Fill leaves equal the spike's hand-built ones for the same keys and
  script, byte for byte.
- On regtest (arkd v0.9.27), the spike's arkd offers are now built from this artifact: Ark Labs'
  Intents client trades against it over Nostr (`npm run harness`, `spike/70`), and arkd itself
  rejects a fill that underpays the maker by one sat (`input 1: … OP_VERIFY failed`, `spike/60`).
