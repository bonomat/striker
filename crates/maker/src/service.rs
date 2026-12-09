//! The standalone maker: rests each configured offer with Striker and keeps it alive.
//!
//! For each offer (one per asset) it finds or funds the offer covenant, signs a quote and submits
//! it (`POST /v1/offers`). Then, every `pollSecs`, it re-signs a quote that is past half its
//! lifetime or whose price changed in the config file, and re-submits an offer Striker's book no
//! longer shows (e.g. after Striker restarted). Progress goes to stdout as JSON lines ([`emit`]).

use crate::api;
use crate::api::Response;
use crate::config::Config;
use crate::config::OfferConfig;
use crate::config::Price;
use crate::wallet::Liquidity;
use crate::wallet::Maker;
use crate::SIDE;
use ark_core::asset::AssetId;
use ark_core::server::Info;
use bitcoin::secp256k1::schnorr;
use bitcoin::secp256k1::PublicKey;
use serde_json::json;
use serde_json::Value;
use std::io::Write;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;
use std::time::SystemTime;
use striker_common::ark;
use striker_common::error::Context;
use striker_common::indexer::Indexer;
use striker_common::indexer::Query;
use striker_common::wire;
use striker_common::Error;
use striker_common::Result;
use striker_contracts::offer::Offer;
use striker_contracts::offer::Quote;

/// How long to wait for the wallet to be funded before saying so again.
const FUNDING_LOG_EVERY: Duration = Duration::from_secs(60);

/// One JSON event per stdout line: `wallet`, `resting`, `quote`, `log`, `error`.
pub fn emit(event: &str, body: Value) {
    let mut line = json!({ "event": event });
    if let (Some(l), Value::Object(b)) = (line.as_object_mut(), body) {
        l.extend(b);
    }
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn log(line: impl Into<String>) {
    emit("log", json!({ "line": line.into() }));
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// An offer the maker keeps resting, with its current signed quote.
struct Live {
    asset: AssetId,
    offer: Offer,
    quote: Quote,
    message: Vec<u8>,
    signature: schnorr::Signature,
}

impl Live {
    fn price(&self) -> Price {
        Price {
            rate_num: self.quote.rate_num,
            rate_den: self.quote.rate_den,
            min_fill: self.quote.min_fill,
        }
    }

    fn submission(&self) -> wire::OfferSubmission {
        let t = &self.offer.quote_terms;
        wire::OfferSubmission {
            maker: t.maker.to_string(),
            epoch: t.epoch.to_string(),
            asset: t.asset.clone(),
            renew: wire::BookRenew {
                striker: self.offer.renew_terms.striker.to_string(),
                window: self.offer.renew_terms.renew_window.to_string(),
            },
            quote: wire::BookQuote {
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
            },
        }
    }
}

pub struct Service {
    config_path: PathBuf,
    config: Config,
    maker: Maker,
    client: ark_grpc::Client,
    info: Info,
    indexer: Indexer,
    striker: api::Striker,
    /// Striker's tree-signer key, which every offer pins for renewal.
    cosigner: PublicKey,
    live: Vec<Live>,
}

impl Service {
    pub async fn start(config_path: PathBuf) -> Result<Self> {
        let config = Config::load(&config_path)?;
        let (client, info) = ark::connect(&config.ark_url).await?;
        let striker = api::Striker::new(&config.striker_url)?;
        let sinfo = striker.info().await?;
        if sinfo.network != info.network.to_string() {
            return Err(Error(format!(
                "Striker runs on {}, arkd on {}",
                sinfo.network, info.network
            )));
        }
        if sinfo.operator.pubkey != info.signer_pk.x_only_public_key().0.to_string() {
            return Err(Error::msg(
                "Striker works with another operator than arkUrl",
            ));
        }
        let cosigner =
            PublicKey::from_str(&sinfo.striker.cosigner).context("Striker cosigner key")?;
        let maker = Maker::new(config.keypair, &info)?;
        Ok(Self {
            config_path,
            config,
            maker,
            indexer: Indexer::new(client.clone()),
            client,
            info,
            striker,
            cosigner,
            live: vec![],
        })
    }

    /// Rests every configured offer, then keeps them alive until the process is stopped.
    pub async fn run(mut self) -> Result<()> {
        emit(
            "wallet",
            json!({
                "address": self.maker.address().encode(),
                "pubkey": self.maker.keypair.x_only_public_key().0.to_string(),
            }),
        );
        for o in self.config.offers.clone() {
            let (live, resumed) = self.rest(&o).await?;
            self.submit(&live).await?;
            emit(
                "resting",
                json!({
                    "asset": live.asset.to_string(),
                    "pubkey": live.offer.quote_terms.maker.to_string(),
                    "epoch": live.offer.quote_terms.epoch.to_string(),
                    "striker": live.offer.renew_terms.striker.to_string(),
                    "renewWindow": live.offer.renew_terms.renew_window.to_string(),
                    "offerAddress": live.offer.instance.address().encode(),
                    "expiry": live.quote.expiry.to_string(),
                    "resumed": resumed,
                }),
            );
            self.live.push(live);
        }
        loop {
            tokio::time::sleep(Duration::from_secs(self.config.poll_secs)).await;
            if let Err(e) = self.tick().await {
                log(format!("tick: {e}"));
            }
        }
    }

    /// Finds the offer's coin, or funds the offer from the wallet; then signs a quote.
    /// `true`: the offer was already resting.
    async fn rest(&mut self, o: &OfferConfig) -> Result<(Live, bool)> {
        let epoch = 0;
        let offer = self
            .maker
            .offer(&self.info, o.asset, epoch, self.cosigner)?;
        let resumed = self.has_coin(&offer).await?;
        if !resumed {
            let coins = loop {
                match self
                    .maker
                    .wait_funded(&self.indexer, o.sats, o.asset, o.units, FUNDING_LOG_EVERY)
                    .await
                {
                    Ok(coins) => break coins,
                    Err(e) => log(format!(
                        "waiting for funds at {}: {e}",
                        self.maker.address().encode()
                    )),
                }
            };
            let coin = self
                .maker
                .fund(
                    &self.client,
                    &self.info,
                    &offer,
                    Liquidity {
                        asset: o.asset,
                        sats: o.sats,
                        units: o.units,
                    },
                    &coins,
                )
                .await?;
            log(format!("offer {} funded at {coin}", o.asset));
        }
        let live = self.sign(o.asset, offer, o.price, 0)?;
        Ok((live, resumed))
    }

    async fn has_coin(&self, offer: &Offer) -> Result<bool> {
        let script = offer.instance.script_pubkey();
        Ok(self
            .indexer
            .vtxos(Query::Addresses(&[offer.instance.address()]))
            .await?
            .iter()
            .any(|c| c.script == script && !c.is_spent && !c.is_swept))
    }

    /// A fresh quote at `price`, expiring later than `previous` (Striker keeps only later quotes).
    fn sign(&self, asset: AssetId, offer: Offer, price: Price, previous: u64) -> Result<Live> {
        let quote = Quote {
            side: SIDE,
            rate_num: price.rate_num,
            rate_den: price.rate_den,
            floor: 0,
            min_fill: price.min_fill,
            expiry: (now_secs() + self.config.quote_ttl_secs).max(previous + 1),
        };
        let (message, signature) = self.maker.sign(&offer, &quote)?;
        Ok(Live {
            asset,
            offer,
            quote,
            message,
            signature,
        })
    }

    async fn submit(&self, live: &Live) -> Result<()> {
        match self.striker.submit(&live.submission()).await? {
            Response::Ok(b) => {
                log(format!(
                    "offer {} resting with Striker at {}:{}, quote until {}",
                    live.asset, b.coin.txid, b.coin.vout, live.quote.expiry
                ));
                Ok(())
            }
            Response::Err(e) => Err(Error(format!(
                "POST /v1/offers: {} {}: {}",
                e.status, e.code, e.message
            ))),
        }
    }

    /// Re-signs quotes that are due or re-priced, and re-submits offers Striker does not show.
    async fn tick(&mut self) -> Result<()> {
        match Config::load(&self.config_path) {
            Ok(c) => self.config = c,
            Err(e) => log(format!("config not reloaded: {e}")),
        }
        for i in 0..self.live.len() {
            let Some(live) = self.live.get(i) else { break };
            let asset = live.asset;
            let configured = self.config.offers.iter().find(|o| o.asset == asset);
            let price = configured.map(|o| o.price).unwrap_or(live.price());
            let due = live.quote.expiry <= now_secs() + self.config.quote_ttl_secs / 2;
            if due || price != live.price() {
                let next = self.sign(asset, live.offer.clone(), price, live.quote.expiry)?;
                self.submit(&next).await?;
                emit(
                    "quote",
                    json!({
                        "asset": asset.to_string(),
                        "rate": { "num": price.rate_num.to_string(), "den": price.rate_den.to_string() },
                        "expiry": next.quote.expiry.to_string(),
                    }),
                );
                self.live[i] = next;
                continue;
            }
            if !self.listed(live).await? {
                log(format!(
                    "offer {asset} missing from Striker's book: re-submitting"
                ));
                self.submit(live).await?;
            }
        }
        Ok(())
    }

    /// Whether Striker's book shows this offer with its current quote.
    async fn listed(&self, live: &Live) -> Result<bool> {
        let book = self.striker.book(&live.asset.to_string()).await?;
        let t = &live.offer.quote_terms;
        let (maker, epoch) = (t.maker.to_string(), t.epoch.to_string());
        let sig = hex::encode(live.signature.serialize());
        Ok(book.offers.iter().any(|o| {
            o.maker == maker && o.epoch == epoch && o.quotes.iter().any(|q| q.signature == sig)
        }))
    }
}
