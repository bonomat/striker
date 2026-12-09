//! A Striker maker: a plain Ark wallet that rests liquidity in offer covenants
//! (`contracts/offer.ark`) and signs quotes on them. It depends on `striker-common`, never on the
//! server crate.
//!
//! - [`wallet`]: the maker's wallet, its offer covenant, funding the offer and signing quotes.

pub mod wallet;

use ark_core::asset::AssetId;
use bitcoin::secp256k1::schnorr;
use bitcoin::OutPoint;
use bitcoin::Transaction;
use striker_contracts::offer::Offer;
use striker_contracts::offer::Quote;
use striker_contracts::offer::Side;

/// The side makers quote: they sell the asset for sats (Striker's taker orders spend this leaf).
pub const SIDE: Side = Side::SellUsd;

/// An offer resting in its covenant, with its signed quote.
#[derive(Debug, Clone)]
pub struct Resting {
    pub offer: Offer,
    pub asset: AssetId,
    pub quote: Quote,
    pub message: Vec<u8>,
    pub signature: schnorr::Signature,
    pub coin: OutPoint,
    pub sats: u64,
    pub units: u64,
    /// The transaction that created `coin`.
    pub prev_tx: Transaction,
}
