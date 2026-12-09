//! The Rust Striker as the harness's system under test: meets the launch contract in
//! harness/sut.ts. Striker serves the API (docs/api.md) on localhost; each maker is a
//! `striker-maker` process (crates/maker, next to this binary or `STRIKER_MAKER_BIN`) that rests
//! its offer through that API.
//!
//!   striker-sut '<LaunchConfig JSON>'

use ark_core::ArkAddress;
use bitcoin::key::Keypair;
use bitcoin::secp256k1::Secp256k1;
use bitcoin::secp256k1::SecretKey;
use serde::Deserialize;
use serde_json::json;
use serde_json::Value;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use striker::error::Context;
use striker::indexer::Indexer;
use striker::round::Config;
use striker::round::State;
use striker::round::Striker;
use striker::wire::parse_amount;
use striker::Result;
use tokio::io::AsyncBufReadExt;
use tokio::io::BufReader;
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
        state: Mutex::new(State::default()),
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

    // Makers are `striker-maker` processes resting their offers through the API.
    let dir = std::env::temp_dir().join(format!("striker-sut-{}", std::process::id()));
    let _cleanup = RemoveOnDrop(dir.clone());
    let mut makers = vec![];
    for (i, m) in cfg.makers.iter().enumerate() {
        makers.push(MakerProcess::spawn(i, m, &cfg.ark_url, &api, &dir)?);
    }
    let mut wallets = vec![];
    for m in &mut makers {
        wallets.push(json!({ "address": m.next("wallet").await?["address"] }));
    }
    emit("wallets", json!({ "makers": wallets }));
    let mut resting = vec![];
    for m in &mut makers {
        let r = m.next("resting").await?;
        resting.push(json!({
            "pubkey": r["pubkey"],
            "epoch": r["epoch"],
            "striker": r["striker"],
            "renewWindow": r["renewWindow"],
            "offerAddress": r["offerAddress"],
        }));
    }

    emit(
        "ready",
        json!({
            "solverPubkey": striker_key.x_only_public_key().0.to_string(),
            "api": api,
            "makers": resting,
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

/// A `striker-maker` child process, killed when dropped.
struct MakerProcess {
    _child: tokio::process::Child,
    events: mpsc::UnboundedReceiver<Value>,
    label: String,
}

impl MakerProcess {
    /// Writes the maker's config (it holds the key: owner-only) and starts it.
    fn spawn(i: usize, m: &MakerConfig, ark_url: &str, api: &str, dir: &Path) -> Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .context("maker dir")?;
        let config = json!({
            "arkUrl": ark_url,
            "strikerUrl": api,
            "secretHex": m.secret_hex,
            "db": format!("maker-{i}.sqlite"),
            "quoteTtlSecs": 3_600,
            "offers": [{
                "assetId": m.asset_id,
                "rate": { "num": m.rate.num, "den": m.rate.den },
                "minFill": m.min_fill,
                "sats": m.offer.sats,
                "units": m.offer.asset_units,
            }],
        });
        let path = dir.join(format!("maker-{i}.json"));
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .context("maker config")?;
        f.write_all(config.to_string().as_bytes())
            .context("maker config")?;
        let bin = match std::env::var_os("STRIKER_MAKER_BIN") {
            Some(b) => PathBuf::from(b),
            None => std::env::current_exe()
                .context("current exe")?
                .with_file_name("striker-maker"),
        };
        let mut child = tokio::process::Command::new(&bin)
            .arg(&path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .context(format!("start {}", bin.display()))?;
        let stdout = child.stdout.take().context("maker stdout")?;
        let label = format!("maker{i}");
        let (tx, events) = mpsc::unbounded_channel();
        let prefix = label.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(e) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if e["event"] == "log" {
                    let text = e["line"].as_str().unwrap_or_default();
                    emit("log", json!({ "line": format!("{prefix}: {text}") }));
                } else if tx.send(e).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            _child: child,
            events,
            label,
        })
    }

    /// The maker's next event, which must be `name`.
    async fn next(&mut self, name: &str) -> Result<Value> {
        let e = self
            .events
            .recv()
            .await
            .context(format!("{} exited before \"{name}\"", self.label))?;
        if e["event"] == name {
            return Ok(e);
        }
        Err(striker::Error(format!(
            "{}: {} {}",
            self.label,
            e["event"].as_str().unwrap_or_default(),
            e["message"].as_str().unwrap_or_default()
        )))
    }
}

/// Removes a directory when dropped (best effort).
struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
