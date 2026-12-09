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

    pub async fn vtxos(&self, q: Query<'_>) -> Result<Vec<Coin>> {
        let request = match q {
            Query::Outpoints(o) => GetVtxosRequest::new_for_outpoints(o),
            Query::Addresses(a) => GetVtxosRequest::new_for_addresses(a.iter().copied())
                .spendable_only()
                .context("vtxo filter")?,
        };
        let response = self
            .client
            .list_vtxos(request)
            .await
            .context("indexer listVtxos")?;
        Ok(response.vtxos)
    }
}
