//! The Rust Striker as the harness's system under test: meets the launch contract in
//! harness/sut.ts. Makers run in-process; Striker serves the API (docs/api.md) on localhost.
//!
//!   striker-sut '<LaunchConfig JSON>'

use ark_core::asset::AssetId;
use ark_core::ArkAddress;
use bitcoin::key::Keypair;
use bitcoin::secp256k1::Secp256k1;
use bitcoin::secp256k1::SecretKey;
use serde::Deserialize;
use serde_json::json;
use serde_json::Value;
use std::io::Write;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use striker::book::RestingOffer;
use striker::error::Context;
use striker::indexer::Indexer;
use striker::round::Config;
use striker::round::State;
use striker::round::Striker;
use striker::wire::parse_amount;
use striker::Result;
use striker_maker::wallet::Maker;
use striker_maker::wallet::OfferSpec;
use striker_maker::wallet::RENEW_WINDOW;
use tokio::sync::mpsc;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LaunchConfig {
    ark_url: String,
    /// Nostr relays for the Intents RFQ solver (Taker A).
    relays: Vec<String>,
    striker: StrikerConfig,
    makers: Vec<MakerConfig>,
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
        let r = maker.rest(&client, &info, offer, &spec, &coins).await?;
        offers.push(RestingOffer {
            offer: r.offer,
            asset: r.asset,
            quote: r.quote,
            message: r.message,
            signature: r.signature,
            coin: r.coin,
            sats: r.sats,
            units: r.units,
            prev_tx: r.prev_tx,
        });
    }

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
            fee_address: ArkAddress::decode(&cfg.striker.fee_address).context("feeAddress")?,
            window: Duration::from_secs(2),
            sign_timeout: Duration::from_secs(5),
            min_order: 10_000,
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
