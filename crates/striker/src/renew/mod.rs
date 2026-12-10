//! Striker renews every resting offer coin before it expires (DESIGN.md §8), as Ark Labs'
//! Executor does for delegated covenants: [`planner`] decides when, [`driver`] takes one coin
//! through one arkd batch, [`tree`] checks the batch before Striker co-signs it.
//!
//! Book interplay. While an offer's renewal intent is registered its coin cannot be filled (arkd
//! holds it for the batch), so the offer leaves matching, RFQ pricing and the published book
//! (`RestingOffer::renewing`) until the batch ends. A renewal never starts on an offer that is in
//! a round being built, signed or settled, or that an RFQ quote or deposit is reserved on; a round
//! never takes an offer under renewal (its funded deposits wait for it). After a renewal the offer
//! rests on the new coin with the same quote; after a failure on its old coin, if unspent.
//!
//! State is in memory: one [`Renewal`] record per offer (keyed by the offer's script), plain data
//! so it can move to Postgres. A restarted Striker has none, and simply renews again whatever is
//! in its window.

pub mod driver;
pub mod planner;
pub mod tree;
