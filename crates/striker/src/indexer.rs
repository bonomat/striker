//! arkd's indexer `GET /v1/indexer/vtxos`, queried directly.
//!
//! TODO: use `ark_rest::Client::list_vtxos` again once arkade-os/rust-sdk#312 is merged (bump the
//! workspace `rev`). ark-rest models an asset amount as `i32` while arkd sends a uint64 as a JSON
//! string, so listing any coin that carries an asset fails.

use crate::error::Context;
use crate::Result;
use ark_core::asset::AssetId;
use ark_core::server::Asset;
use bitcoin::Amount;
use bitcoin::OutPoint;
use bitcoin::ScriptBuf;
use bitcoin::Txid;
use serde::Deserialize;
use std::str::FromStr;

/// A virtual coin as the indexer reports it.
#[derive(Debug, Clone)]
pub struct Coin {
    pub outpoint: OutPoint,
    pub amount: Amount,
    pub script: ScriptBuf,
    pub is_spent: bool,
    pub is_swept: bool,
    pub is_unrolled: bool,
    pub assets: Vec<Asset>,
    /// When arkd created the coin (unix seconds; 0 if not reported).
    pub created_at: u64,
}

#[derive(Deserialize)]
struct Response {
    #[serde(default)]
    vtxos: Vec<RawVtxo>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawVtxo {
    outpoint: RawOutpoint,
    amount: String,
    script: String,
    #[serde(default)]
    is_spent: bool,
    #[serde(default)]
    is_swept: bool,
    #[serde(default)]
    is_unrolled: bool,
    #[serde(default)]
    assets: Vec<RawAsset>,
    #[serde(default)]
    created_at: Option<String>,
}

#[derive(Deserialize)]
struct RawOutpoint {
    txid: String,
    vout: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAsset {
    asset_id: String,
    amount: String,
}

pub enum Query<'a> {
    Outpoints(&'a [OutPoint]),
    /// Spendable coins at these scripts (hex of the P2TR script).
    Scripts(&'a [ScriptBuf]),
}

pub struct Indexer {
    base: String,
    http: reqwest::Client,
}

impl Indexer {
    pub fn new(ark_url: &str) -> Self {
        Self {
            base: ark_url.trim_end_matches('/').to_string(),
            http: reqwest::Client::new(),
        }
    }

    pub async fn vtxos(&self, q: Query<'_>) -> Result<Vec<Coin>> {
        let params: Vec<(&str, String)> = match q {
            Query::Outpoints(o) => o
                .iter()
                .map(|o| ("outpoints", format!("{}:{}", o.txid, o.vout)))
                .collect(),
            Query::Scripts(s) => s
                .iter()
                .map(|s| ("scripts", hex::encode(s.as_bytes())))
                .chain(std::iter::once(("spendableOnly", "true".to_string())))
                .collect(),
        };
        let res = self
            .http
            .get(format!("{}/v1/indexer/vtxos", self.base))
            .query(&params)
            .send()
            .await
            .context("indexer listVtxos")?;
        let status = res.status();
        let text = res.text().await.context("indexer listVtxos")?;
        if !status.is_success() {
            return Err(crate::Error(format!("indexer listVtxos: {status}: {text}")));
        }
        let parsed: Response = serde_json::from_str(&text).context("indexer listVtxos")?;
        parsed.vtxos.into_iter().map(convert).collect()
    }
}

fn convert(v: RawVtxo) -> Result<Coin> {
    let assets = v
        .assets
        .into_iter()
        .map(|a| {
            Ok(Asset {
                asset_id: AssetId::from_str(&a.asset_id).context("indexer asset id")?,
                amount: a.amount.parse().context("indexer asset amount")?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Coin {
        outpoint: OutPoint::new(
            Txid::from_str(&v.outpoint.txid).context("indexer txid")?,
            v.outpoint.vout,
        ),
        amount: Amount::from_sat(v.amount.parse().context("indexer amount")?),
        script: ScriptBuf::from_bytes(hex::decode(&v.script).context("indexer script")?),
        is_spent: v.is_spent,
        is_swept: v.is_swept,
        is_unrolled: v.is_unrolled,
        assets,
        created_at: v
            .created_at
            .map(|t| t.parse().context("indexer createdAt"))
            .transpose()?
            .unwrap_or(0),
    })
}
