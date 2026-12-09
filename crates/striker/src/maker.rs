//! A maker: a plain Ark wallet that moves its liquidity into an offer covenant and signs a quote
//! for it. Runs in-process with Striker in the harness SUT.

use crate::ark;
use crate::book::RestingOffer;
use crate::book::SIDE;
use crate::error::Context;
use crate::indexer::Coin;
use crate::indexer::Indexer;
use crate::indexer::Query;
use crate::Result;
use ark_core::asset::AssetId;
use ark_core::send::build_asset_send_transactions;
use ark_core::send::sign_ark_transaction;
use ark_core::send::sign_checkpoint_transaction;
use ark_core::send::SendReceiver;
use ark_core::send::VtxoInput;
use ark_core::server::Asset;
use ark_core::server::Info;
use ark_core::ArkAddress;
use ark_core::Vtxo;
use bitcoin::key::Keypair;
use bitcoin::secp256k1::PublicKey;
use bitcoin::secp256k1::Secp256k1;
use bitcoin::Amount;
use bitcoin::OutPoint;
use std::time::Duration;
use striker_contracts::offer::sign_quote;
use striker_contracts::offer::Offer;
use striker_contracts::offer::Quote;
use striker_contracts::offer::QuoteTerms;
use striker_contracts::offer::RenewTerms;
use striker_contracts::Operator;

/// Seconds before a coin's expiry from which Striker may renew an offer.
pub const RENEW_WINDOW: i64 = 43_200;

pub struct Maker {
    pub keypair: Keypair,
    pub wallet: Vtxo,
}

/// The price and size a maker rests with.
pub struct OfferSpec {
    pub asset: AssetId,
    pub rate_num: u64,
    pub rate_den: u64,
    pub min_fill: u64,
    pub sats: u64,
    pub units: u64,
    /// Unix seconds.
    pub expiry: u64,
}

impl Maker {
    pub fn new(keypair: Keypair, info: &Info) -> Result<Self> {
        let wallet = Vtxo::new_default(
            &Secp256k1::new(),
            info.signer_pk.x_only_public_key().0,
            keypair.x_only_public_key().0,
            info.unilateral_exit_delay,
            info.network,
        )
        .context("maker wallet")?;
        Ok(Self { keypair, wallet })
    }

    pub fn address(&self) -> ArkAddress {
        self.wallet.to_ark_address()
    }

    async fn coins(&self, indexer: &Indexer) -> Result<Vec<Coin>> {
        indexer
            .vtxos(Query::Scripts(&[self.wallet.script_pubkey()]))
            .await
    }

    /// Waits until the wallet holds `sats` and `units` of `asset`.
    pub async fn wait_funded(
        &self,
        indexer: &Indexer,
        sats: u64,
        asset: AssetId,
        units: u64,
        timeout: Duration,
    ) -> Result<Vec<Coin>> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let coins = self.coins(indexer).await?;
            let have_sats: u64 = coins.iter().map(|c| c.amount.to_sat()).sum();
            let have_units: u64 = coins
                .iter()
                .flat_map(|c| &c.assets)
                .filter(|a| a.asset_id == asset)
                .map(|a| a.amount)
                .sum();
            if have_sats >= sats && have_units >= units {
                return Ok(coins);
            }
            if tokio::time::Instant::now() > deadline {
                return Err(crate::Error(format!(
                    "maker funding: {have_sats}/{sats} sats, {have_units}/{units} units"
                )));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// The offer covenant for this maker at `epoch`, renewable by `striker`.
    pub fn offer(
        &self,
        info: &Info,
        asset: AssetId,
        epoch: u64,
        striker: PublicKey,
    ) -> Result<Offer> {
        Offer::new(
            QuoteTerms {
                maker: self.keypair.x_only_public_key().0,
                epoch,
                asset: asset.to_string(),
            },
            RenewTerms {
                striker,
                renew_window: RENEW_WINDOW,
            },
            Operator {
                key: info.signer_pk.x_only_public_key().0,
                exit_delay_seconds: ark::exit_delay_seconds(info)?,
            },
            info.network,
        )
        .context("offer contract")
    }

    /// Moves `spec.sats` and `spec.units` from the wallet into `offer` and signs the quote.
    pub async fn rest(
        &self,
        client: &ark_rest::Client,
        info: &Info,
        offer: Offer,
        spec: &OfferSpec,
        coins: &[Coin],
    ) -> Result<RestingOffer> {
        let (forfeit, control) = self.wallet.forfeit_spend_info().context("forfeit leaf")?;
        let inputs: Vec<VtxoInput> = coins
            .iter()
            .map(|c| {
                VtxoInput::new(
                    forfeit.clone(),
                    None,
                    control.clone(),
                    self.wallet.tapscripts(),
                    self.wallet.script_pubkey(),
                    c.amount,
                    c.outpoint,
                    c.assets.clone(),
                )
            })
            .collect();
        let receivers = [SendReceiver {
            address: offer.instance.address(),
            amount: Amount::from_sat(spec.sats),
            assets: vec![Asset {
                asset_id: spec.asset,
                amount: spec.units,
            }],
        }];
        let mut built = build_asset_send_transactions(&receivers, &self.address(), &inputs, info)
            .context("offer funding tx")?;
        for i in 0..inputs.len() {
            sign_ark_transaction(ark::signer(&self.keypair), &mut built.ark_tx, i)
                .context("sign funding")?;
        }
        for cp in &mut built.checkpoint_txs {
            sign_checkpoint_transaction(ark::signer(&self.keypair), cp)
                .context("sign checkpoint")?;
        }
        let prev_tx = built.ark_tx.unsigned_tx.clone();
        let txid = ark::submit_and_finalize(client, built.ark_tx, built.checkpoint_txs).await?;

        let quote = Quote {
            side: SIDE,
            rate_num: spec.rate_num,
            rate_den: spec.rate_den,
            floor: 0,
            min_fill: spec.min_fill,
            expiry: spec.expiry,
        };
        let aux: [u8; 32] = rand_aux();
        let (message, signature) =
            sign_quote(&offer.quote_terms, &quote, &self.keypair, &aux).context("sign quote")?;
        Ok(RestingOffer {
            offer,
            asset: spec.asset,
            quote,
            message,
            signature,
            coin: OutPoint::new(txid, 0),
            sats: spec.sats,
            units: spec.units,
            prev_tx,
        })
    }
}

/// BIP340 auxiliary randomness.
fn rand_aux() -> [u8; 32] {
    use bitcoin::secp256k1::rand::RngCore;
    let mut aux = [0u8; 32];
    bitcoin::secp256k1::rand::thread_rng().fill_bytes(&mut aux);
    aux
}
