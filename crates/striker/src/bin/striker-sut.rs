//! The Rust Striker as the harness's system under test: meets the launch contract in
//! harness/sut.ts. Makers run in-process; Striker serves the API (docs/api.md) on localhost.
//!
//!   striker-sut '<LaunchConfig JSON>'
//!
//! Built only with the test-only feature `misbehave`, for the `malicious` flag: see [`Malicious`].

use ark_core::asset::AssetId;
use ark_core::ArkAddress;
use bitcoin::key::Keypair;
use bitcoin::secp256k1::Secp256k1;
use bitcoin::secp256k1::SecretKey;
use bitcoin::ScriptBuf;
use serde::Deserialize;
use serde_json::json;
use serde_json::Value;
use std::io::Write;
use std::str::FromStr;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use striker::book::Allocation;
use striker::book::RestingOffer;
use striker::error::Context;
use striker::indexer::Indexer;
use striker::maker::Maker;
use striker::maker::OfferSpec;
use striker::maker::RENEW_WINDOW;
use striker::order::ValidOrder;
use striker::round::lock;
use striker::round::Config;
use striker::round::Misbehave;
use striker::round::Round;
use striker::round::RoundOrder;
use striker::round::State;
use striker::round::Striker;
use striker::wire::parse_amount;
use striker::Result;
use tokio::sync::mpsc;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LaunchConfig {
    ark_url: String,
    /// Nostr relays for the Intents RFQ solver (Taker A).
    relays: Vec<String>,
    striker: StrikerConfig,
    makers: Vec<MakerConfig>,
    /// Test-only: Striker builds its first round with an order maliciously, then behaves.
    #[serde(default)]
    malicious: Option<Malicious>,
}

/// How a malicious Striker shortchanges the first order of its first round with an order. Every
/// mode builds a transaction arkd would settle if the taker signed it; the taker must refuse.
#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "kebab-case")]
enum Malicious {
    /// The taker receives 10 % fewer asset units than matched (the maker keeps them).
    UnderpayAsset,
    /// The taker's change is 1 000 sats short (they go to Striker's fee output).
    UnderpaySats,
    /// The bought units go to Striker's fee address; the taker keeps its change. Striker pays
    /// the payout's dust from its fee, so the taker sells exactly the order's amount.
    Redirect,
    /// No output for the taker: the bought units go to Striker's fee address, the change sats
    /// to its fee output.
    Drop,
}

/// [`Malicious`] as a [`Misbehave`] hook, armed for one round.
struct Misbehaviour {
    mode: Malicious,
    armed: AtomicBool,
    fee_address: ArkAddress,
    dust: u64,
    /// `Drop`: the taker's output script, removed once the round is built.
    dropped: Mutex<Option<ScriptBuf>>,
}

impl Misbehave for Misbehaviour {
    fn fills(&self, mut fills: Vec<(ValidOrder, Allocation)>) -> Vec<(ValidOrder, Allocation)> {
        let Some((order, alloc)) = fills.first_mut() else {
            return fills;
        };
        if !self.armed.swap(false, Ordering::SeqCst) {
            return fills;
        }
        match self.mode {
            Malicious::UnderpayAsset => alloc.units -= alloc.units / 10,
            Malicious::UnderpaySats => order.want.sats += 1_000,
            Malicious::Redirect => {
                // Payout (dust + units) to Striker, change (all the taker's coins return) as
                // before: the extra dust output comes out of Striker's fee.
                order.payout = self.fee_address;
                order.want.sats = order.want.sats.saturating_sub(self.dust);
            }
            Malicious::Drop => {
                // The bought units to Striker (the maker still sells them: its covenant wants a
                // fill), the taker's change output removed once built.
                *lock(&self.dropped) = Some(order.change.to_p2tr_script_pubkey());
                order.payout = self.fee_address;
            }
        }
        fills
    }

    fn round(&self, mut round: Round) -> Result<Round> {
        let Some(script) = lock(&self.dropped).take() else {
            return Ok(round);
        };
        let tx = &mut round.ark_tx;
        let fee_script = self.fee_address.to_p2tr_script_pubkey();
        let at = tx
            .unsigned_tx
            .output
            .iter()
            .position(|o| o.script_pubkey == script)
            .context("drop: no taker output")?;
        // Only outputs after the taker's change shift, and none of them may carry assets (the
        // packet points at outputs by index): one order whose coins hold sats only, and no
        // deposits (Striker signed those over the original outputs).
        let sats_only = |o: &RoundOrder| o.order.coins.iter().all(|c| c.assets.is_empty());
        if round.orders.len() != 1
            || !round.orders.iter().all(sats_only)
            || !round.deposits.is_empty()
        {
            return Err(striker::Error::msg("drop: only a round of one order"));
        }
        let out = tx.unsigned_tx.output.remove(at);
        tx.outputs.remove(at);
        // The fee is the last output to Striker (the redirected payout is an earlier one).
        let fee = tx
            .unsigned_tx
            .output
            .iter_mut()
            .rfind(|o| o.script_pubkey == fee_script)
            .context("drop: no fee output")?;
        fee.value += out.value;
        Ok(round)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StrikerConfig {
    secret_hex: String,
    fee_sats: String,
    fee_address: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MakerConfig {
    secret_hex: String,
    asset_id: String,
    rate: RateConfig,
    offer: OfferConfig,
    min_fill: String,
}

#[derive(Deserialize)]
struct RateConfig {
    num: String,
    den: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OfferConfig {
    sats: String,
    asset_units: String,
}

/// One JSON event per stdout line: the launch contract's only channel.
fn emit(event: &str, body: Value) {
    let mut line = json!({ "event": event });
    if let (Some(l), Value::Object(b)) = (line.as_object_mut(), body) {
        l.extend(b);
    }
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn keypair(secret_hex: &str) -> Result<Keypair> {
    let sk = SecretKey::from_str(secret_hex).context("secret key")?;
    Ok(Keypair::from_secret_key(&Secp256k1::new(), &sk))
}

fn amount(s: &str, what: &str) -> Result<u64> {
    parse_amount(s).context(format!("{what}: not an amount"))
}

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        emit("error", json!({ "name": "Error", "message": e.0 }));
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let arg = std::env::args()
        .nth(1)
        .context("usage: striker-sut '<LaunchConfig JSON>'")?;
    let cfg: LaunchConfig = serde_json::from_str(&arg).context("launch config")?;

    let (client, info) = striker::ark::connect(&cfg.ark_url).await?;
    let striker_key = keypair(&cfg.striker.secret_hex)?;
    let indexer = Indexer::new(client.clone());

    let makers = cfg
        .makers
        .iter()
        .map(|m| Maker::new(keypair(&m.secret_hex)?, &info))
        .collect::<Result<Vec<_>>>()?;
    emit(
        "wallets",
        json!({ "makers": makers.iter().map(|m| json!({ "address": m.address().encode() })).collect::<Vec<_>>() }),
    );

    let expiry = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
        + 3_600;
    let mut offers: Vec<RestingOffer> = vec![];
    for (maker, m) in makers.iter().zip(&cfg.makers) {
        let spec = OfferSpec {
            asset: AssetId::from_str(&m.asset_id).context("assetId")?,
            rate_num: amount(&m.rate.num, "rate.num")?,
            rate_den: amount(&m.rate.den, "rate.den")?,
            min_fill: amount(&m.min_fill, "minFill")?,
            sats: amount(&m.offer.sats, "offer.sats")?,
            units: amount(&m.offer.asset_units, "offer.assetUnits")?,
            expiry,
        };
        let coins = maker
            .wait_funded(
                &indexer,
                spec.sats,
                spec.asset,
                spec.units,
                Duration::from_secs(120),
            )
            .await?;
        let offer = maker.offer(&info, spec.asset, 0, striker_key.public_key())?;
        offers.push(maker.rest(&client, &info, offer, &spec, &coins).await?);
    }

    let fee_address = ArkAddress::decode(&cfg.striker.fee_address).context("feeAddress")?;
    let (replies_tx, replies_rx) = mpsc::unbounded_channel();
    let log_lock = Mutex::new(());
    let striker = Arc::new(Striker {
        client: client.clone(),
        indexer,
        info: info.clone(),
        keypair: striker_key,
        config: Config {
            ark_url: cfg.ark_url.clone(),
            fee_sats: amount(&cfg.striker.fee_sats, "feeSats")?,
            fee_address,
            window: Duration::from_secs(2),
            sign_timeout: Duration::from_secs(5),
            min_order: 10_000,
            misbehave: cfg.malicious.map(|mode| -> Box<dyn Misbehave> {
                Box::new(Misbehaviour {
                    mode,
                    armed: AtomicBool::new(true),
                    fee_address,
                    dust: info.dust.to_sat(),
                    dropped: Mutex::new(None),
                })
            }),
        },
        state: Mutex::new(State {
            offers: offers.clone(),
            ..State::default()
        }),
        hub: Default::default(),
        replies: replies_tx,
        log: Box::new(move |line| {
            let _guard = log_lock.lock();
            emit("log", json!({ "line": line }));
        }),
    });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .context("bind")?;
    let api = format!("http://{}", listener.local_addr().context("local addr")?);
    let app = striker::api::router(striker.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    tokio::spawn(striker.clone().run(replies_rx));
    tokio::spawn(striker.clone().watch(Duration::from_millis(250)));
    tokio::spawn(striker.clone().serve_rfq(cfg.relays.clone()));

    emit(
        "ready",
        json!({
            "solverPubkey": striker_key.x_only_public_key().0.to_string(),
            "api": api,
            "makers": offers.iter().map(|o| json!({
                "pubkey": o.offer.quote_terms.maker.to_string(),
                "epoch": o.offer.quote_terms.epoch.to_string(),
                "striker": o.offer.renew_terms.striker.to_string(),
                "renewWindow": RENEW_WINDOW.to_string(),
                "offerAddress": o.offer.instance.address().encode(),
            })).collect::<Vec<_>>(),
        }),
    );

    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .context("SIGTERM handler")?;
    tokio::select! {
        _ = term.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    Ok(())
}
