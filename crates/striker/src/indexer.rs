//! arkd's indexer (`GET /v1/indexer/vtxos`) through ark-rest.

use crate::error::Context;
use crate::Result;
use ark_core::server::GetVtxosRequest;
use ark_core::ArkAddress;
use bitcoin::OutPoint;

/// A virtual coin as the indexer reports it.
pub type Coin = ark_core::server::VirtualTxOutPoint;

pub enum Query<'a> {
    Outpoints(&'a [OutPoint]),
    /// Spendable coins at these addresses.
    Addresses(&'a [ArkAddress]),
}

/// An ark-rest client of its own, used only for indexer queries.
pub struct Indexer {
    client: ark_rest::Client,
}

impl Indexer {
    pub async fn connect(ark_url: &str) -> Result<Self> {
        let client = ark_rest::Client::new(ark_url.to_string()).context("arkd client")?;
        // ark-rest guards its requests with the server info digest; fetch it once.
        client.get_info().await.context("arkd info")?;
        Ok(Self { client })
    }

    /// One request per outpoint or address. TODO: one request for all once ark-rest sends
    /// repeated query parameters: it joins `scripts` / `outpoints` with commas, which arkd
    /// refuses ("invalid script format" / "invalid outpoint format") for more than one.
    pub async fn vtxos(&self, q: Query<'_>) -> Result<Vec<Coin>> {
        let requests = match q {
            Query::Outpoints(o) => o
                .iter()
                .map(|o| Ok(GetVtxosRequest::new_for_outpoints(std::slice::from_ref(o))))
                .collect::<Result<Vec<_>>>()?,
            Query::Addresses(a) => a
                .iter()
                .map(|a| {
                    GetVtxosRequest::new_for_addresses(std::iter::once(*a))
                        .spendable_only()
                        .context("vtxo filter")
                })
                .collect::<Result<Vec<_>>>()?,
        };
        let responses =
            futures::future::join_all(requests.into_iter().map(|r| self.client.list_vtxos(r)))
                .await;
        let mut coins = vec![];
        for r in responses {
            coins.extend(r.context("indexer listVtxos")?.vtxos);
        }
        Ok(coins)
    }
}
