//! Resting offers and matching. Takers sell sats for a maker's asset (the makers' `sellUsd`
//! quotes), exact-in: the taker gives `sats`, Striker keeps a flat `fee`, the maker receives the
//! rest and pays out at its quoted rate, rounded in its favour.

use crate::error::Context;
use crate::wire;
use crate::Result;
use ark_core::asset::AssetId;
use ark_core::send::VtxoInput;
use ark_core::server::Asset;
use bitcoin::secp256k1::schnorr;
use bitcoin::Amount;
use bitcoin::OutPoint;
use bitcoin::Transaction;
use striker_contracts::offer::Offer;
use striker_contracts::offer::Quote;
use striker_contracts::offer::Side;

/// The fill leaf every taker order spends (the maker sells the asset for sats).
pub const SIDE: Side = Side::SellUsd;

/// A maker's offer resting with Striker: its covenant, signed quote and current coin.
#[derive(Debug, Clone)]
pub struct RestingOffer {
    pub offer: Offer,
    pub asset: AssetId,
    pub quote: Quote,
    pub message: Vec<u8>,
    pub signature: schnorr::Signature,
    pub coin: OutPoint,
    pub sats: u64,
    pub units: u64,
    /// The transaction that created `coin` (for the `prevarktx` PSBT field).
    pub prev_tx: Transaction,
}

impl RestingOffer {
    pub fn liquidity(&self) -> Liquidity {
        Liquidity {
            rate_num: self.quote.rate_num,
            rate_den: self.quote.rate_den,
            floor: self.quote.floor,
            min_fill: self.quote.min_fill,
            expiry: self.quote.expiry,
            units: self.units,
        }
    }

    /// The offer coin as an input spent through the fill leaf.
    pub fn input(&self) -> Result<VtxoInput> {
        let (script, control) = self
            .offer
            .instance
            .leaf(SIDE.function())
            .context("offer fill leaf")?;
        let assets = if self.units > 0 {
            vec![Asset {
                asset_id: self.asset,
                amount: self.units,
            }]
        } else {
            vec![]
        };
        Ok(VtxoInput::new(
            script,
            None,
            control,
            self.offer
                .instance
                .leaves
                .iter()
                .map(|(_, s)| s.clone())
                .collect(),
            self.offer.instance.script_pubkey(),
            Amount::from_sat(self.sats),
            self.coin,
            assets,
        ))
    }

    pub fn wire(&self) -> wire::BookOffer {
        wire::BookOffer {
            maker: self.offer.quote_terms.maker.to_string(),
            epoch: self.offer.quote_terms.epoch.to_string(),
            asset: self.offer.quote_terms.asset.clone(),
            renew: wire::BookRenew {
                striker: self.offer.renew_terms.striker.to_string(),
                window: self.offer.renew_terms.renew_window.to_string(),
            },
            coin: wire::BookCoin {
                txid: self.coin.txid.to_string(),
                vout: self.coin.vout,
                sats: self.sats.to_string(),
                units: self.units.to_string(),
            },
            quotes: vec![wire::BookQuote {
                side: SIDE.function().into(),
                rate: wire::Rate {
                    num: self.quote.rate_num.to_string(),
                    den: self.quote.rate_den.to_string(),
                },
                floor: self.quote.floor.to_string(),
                min_fill: self.quote.min_fill.to_string(),
                expiry: self.quote.expiry.to_string(),
                message: hex::encode(&self.message),
                signature: hex::encode(self.signature.serialize()),
            }],
        }
    }
}

/// What matching needs to know of an offer: its quote and the asset it holds.
#[derive(Debug, Clone, Copy)]
pub struct Liquidity {
    pub rate_num: u64,
    pub rate_den: u64,
    pub floor: u64,
    pub min_fill: u64,
    pub expiry: u64,
    pub units: u64,
}

/// An exact-in order selling `sats` for the asset; `limit` is units × den ≥ sats × num.
#[derive(Debug, Clone, Copy)]
pub struct Want {
    pub sats: u64,
    pub fee: u64,
    pub limit_num: u64,
    pub limit_den: u64,
}

/// One order's fill: which offer pays it, and how much.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Allocation {
    pub offer: usize,
    /// Sats the maker receives (the order's sats less the fee).
    pub maker_sats: u64,
    /// Asset units the taker receives.
    pub units: u64,
}

/// Quotes must outlive the round by this much (seconds): arkd checks them at submission.
const EXPIRY_MARGIN_SECS: u64 = 60;

/// Matches orders in arrival order, each against the best-priced offer that can fill it whole
/// within its limit. `None`: nothing fills it this round.
pub fn match_orders(
    offers: &[Liquidity],
    wants: &[Want],
    now_secs: u64,
) -> Vec<Option<Allocation>> {
    // Best rate for the taker first: most units per sat, i.e. the largest den / num.
    let mut by_rate: Vec<usize> = (0..offers.len()).collect();
    by_rate.sort_by(|&a, &b| {
        let (a, b) = (&offers[a], &offers[b]);
        (u128::from(b.rate_den) * u128::from(a.rate_num))
            .cmp(&(u128::from(a.rate_den) * u128::from(b.rate_num)))
    });
    let mut used = vec![0u64; offers.len()];
    wants
        .iter()
        .map(|w| {
            let maker_sats = w.sats.checked_sub(w.fee).filter(|s| *s > 0)?;
            by_rate.iter().find_map(|&o| {
                let l = &offers[o];
                if l.expiry <= now_secs.saturating_add(EXPIRY_MARGIN_SECS) || l.rate_num == 0 {
                    return None;
                }
                let units = u64::try_from(
                    u128::from(maker_sats) * u128::from(l.rate_den) / u128::from(l.rate_num),
                )
                .ok()?;
                let free = l.units.saturating_sub(l.floor).saturating_sub(used[o]);
                let within_limit = u128::from(units) * u128::from(w.limit_den)
                    >= u128::from(w.sats) * u128::from(w.limit_num);
                if units == 0 || units < l.min_fill || units > free || !within_limit {
                    return None;
                }
                used[o] += units;
                Some(Allocation {
                    offer: o,
                    maker_sats,
                    units,
                })
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNIT: u64 = 100_000_000;

    fn offer(num: u64, den: u64) -> Liquidity {
        Liquidity {
            rate_num: num,
            rate_den: den,
            floor: 0,
            min_fill: 1,
            expiry: 2_000_000_000,
            units: 1_000 * UNIT,
        }
    }

    fn want(sats: u64) -> Want {
        Want {
            sats,
            fee: 500,
            limit_num: 99_000,
            limit_den: 1,
        }
    }

    #[test]
    fn fills_at_the_quote_net_of_the_fee() {
        let m = match_orders(&[offer(1, 100_000)], &[want(50_000)], 0);
        assert_eq!(
            m,
            vec![Some(Allocation {
                offer: 0,
                maker_sats: 49_500,
                units: 4_950_000_000,
            })]
        );
    }

    #[test]
    fn best_price_wins() {
        let m = match_orders(
            &[offer(1, 100_000), offer(95, 10_000_000)],
            &[want(50_000)],
            0,
        );
        assert_eq!(m[0].map(|a| a.offer), Some(1));
    }

    #[test]
    fn respects_the_limit_and_liquidity() {
        // 98 000 units per sat is below the taker's 99 000 limit.
        assert_eq!(
            match_orders(&[offer(1, 98_000)], &[want(50_000)], 0),
            vec![None]
        );
        let mut small = offer(1, 100_000);
        small.units = 6_000_000_000;
        let m = match_orders(&[small], &[want(50_000), want(50_000)], 0);
        assert!(m[0].is_some());
        assert_eq!(m[1], None, "the second order exceeds what is left");
    }

    #[test]
    fn skips_expiring_quotes() {
        let mut o = offer(1, 100_000);
        o.expiry = 1_000;
        assert_eq!(match_orders(&[o], &[want(50_000)], 990), vec![None]);
    }
}
