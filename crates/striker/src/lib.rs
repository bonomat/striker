//! Striker: matches takers against makers' resting offers (`contracts/offer.ark`) and settles each
//! round in one Arkade transaction that every taker checks and signs itself (docs/api.md).
//!
//! - [`order`]: order authentication (canonical JSON, BIP340) and validation against arkd.
//! - [`book`]: resting offers and matching (best rate first, fee included).
//! - [`round`]: building, collecting signatures for, and settling one round.
//! - [`api`]: the HTTP + WebSocket API (axum).
//! - [`rfq`]: the Arkade Intents solver (Taker A) over Nostr ([`nostr`]); funded deposits join the
//!   same rounds.
//! - [`maker`]: an in-process maker wallet that rests an offer (for the harness SUT).

pub mod api;
pub mod ark;
pub mod book;
pub mod canonical;
pub mod error;
pub mod indexer;
pub mod maker;
pub mod nostr;
pub mod order;
pub mod rfq;
pub mod round;
pub mod wire;

pub use error::Error;
pub use error::Result;
