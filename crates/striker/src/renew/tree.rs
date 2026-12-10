//! Checks on a batch before Striker co-signs it for a renewal (the TS SDK's `validateVtxoTxGraph`
//! and `validateBatchRecipients`; rust-sdk PR #310 ports them, not merged at our pinned commit):
//!
//! - the tree is rooted in output 0 of the commitment transaction;
//! - every transaction spends one output of its parent, and its outputs add up to that output;
//! - every output a tree transaction spends (and the batch output) pays the aggregate key of the
//!   spending transaction's cosigners, tweaked with the operator's sweep leaf, so nobody but the
//!   cosigners (Striker among them) can move it before expiry;
//! - a leaf pays the renewed coin: the offer's script, the expected sats, and the offer's asset
//!   units, per the leaf's asset packet.
//!
//! ark-core cannot decode an asset packet, so [`asset_outputs`] reads one (the format of arkd's
//! `pkg/ark-lib/asset`).

use crate::error::Context;
use crate::Result;
use ark_core::asset::AssetId;
use ark_core::conversions::from_musig_xonly;
use ark_core::conversions::to_musig_pk;
use ark_core::extension;
use ark_core::script::csv_sig_script;
use ark_core::script::tr_script_pubkey;
use ark_core::TxGraph;
use ark_core::VTXO_COSIGNER_PSBT_KEY;
use bitcoin::hashes::Hash;
use bitcoin::key::Secp256k1;
use bitcoin::secp256k1::PublicKey;
use bitcoin::taproot::LeafVersion;
use bitcoin::taproot::TaprootBuilder;
use bitcoin::Amount;
use bitcoin::OutPoint;
use bitcoin::Psbt;
use bitcoin::ScriptBuf;
use bitcoin::Sequence;
use bitcoin::Transaction;
use bitcoin::Txid;
use bitcoin::XOnlyPublicKey;

/// The asset packet's extension type (arkd `pkg/ark-lib/asset`).
const ASSET_PACKET_TYPE: u8 = 0x00;

/// What the batch must pay for the renewal to count.
pub struct Expected<'a> {
    pub script: &'a ScriptBuf,
    pub sats: u64,
    /// The asset and units the renewed coin carries (`None`: sats only).
    pub asset: Option<(AssetId, u64)>,
}

/// The renewed coin as the batch tree creates it.
#[derive(Debug, Clone)]
pub struct Found {
    pub outpoint: OutPoint,
    /// The leaf transaction that creates it (for the `prevarktx` field of later spends).
    pub leaf: Transaction,
}

/// Checks the tree Striker is asked to co-sign (see the module docs) and returns the renewed coin.
pub fn check(
    graph: &TxGraph,
    commitment: &Psbt,
    batch_expiry: Sequence,
    operator: XOnlyPublicKey,
    cosigner: &PublicKey,
    expected: &Expected,
) -> Result<Found> {
    let txs = graph.as_map();
    let commitment_txid = commitment.unsigned_tx.compute_txid();
    let batch_output = commitment
        .unsigned_tx
        .output
        .first()
        .context("tree: the commitment tx has no batch output")?;
    let root = graph.root();
    let root_txid = root.unsigned_tx.compute_txid();
    // The operator's sweep leaf (ark-core's `TreeTxOutputScript`, private at our commit).
    let sweep = csv_sig_script(batch_expiry, operator);
    let secp = Secp256k1::new();

    for (txid, psbt) in &txs {
        let tx = &psbt.unsigned_tx;
        let [input] = tx.input.as_slice() else {
            return Err(crate::Error(format!(
                "tree: {txid} has {} inputs",
                tx.input.len()
            )));
        };
        let spent = if *txid == root_txid {
            if input.previous_output != OutPoint::new(commitment_txid, 0) {
                return Err(crate::Error::msg(
                    "tree: the root does not spend the commitment tx's batch output",
                ));
            }
            batch_output
        } else {
            let parent = txs
                .get(&input.previous_output.txid)
                .context(format!("tree: {txid} spends no transaction of the tree"))?;
            usize::try_from(input.previous_output.vout)
                .ok()
                .and_then(|v| parent.unsigned_tx.output.get(v))
                .context(format!("tree: {txid} spends a missing output"))?
        };
        let total = tx
            .output
            .iter()
            .try_fold(Amount::ZERO, |s, o| s.checked_add(o.value))
            .context("tree: output sum overflows")?;
        if total != spent.value {
            return Err(crate::Error(format!(
                "tree: {txid} pays {total} out of {}",
                spent.value
            )));
        }
        let cosigners = cosigners(psbt)?;
        if !cosigners.contains(cosigner) {
            return Err(crate::Error(format!(
                "tree: Striker is not a cosigner of {txid}"
            )));
        }
        if spent.script_pubkey != locked_to(&secp, &sweep, &cosigners)? {
            return Err(crate::Error(format!(
                "tree: the output {txid} spends is not locked to its cosigners"
            )));
        }
    }

    for leaf in graph.leaves() {
        let tx = &leaf.unsigned_tx;
        let txid = tx.compute_txid();
        let assets = asset_outputs(tx)?;
        for (vout, out) in tx.output.iter().enumerate() {
            if &out.script_pubkey != expected.script || out.value.to_sat() != expected.sats {
                continue;
            }
            let vout = u16::try_from(vout).context("tree: output index")?;
            let held: Vec<(AssetId, u64)> = assets
                .iter()
                .filter(|(_, v, _)| *v == vout)
                .map(|(a, _, n)| (*a, *n))
                .collect();
            let wanted: Vec<(AssetId, u64)> = expected.asset.into_iter().collect();
            if held == wanted {
                return Ok(Found {
                    outpoint: OutPoint::new(txid, u32::from(vout)),
                    leaf: tx.clone(),
                });
            }
        }
    }
    Err(crate::Error::msg(
        "tree: no leaf pays the renewed coin (script, sats and assets)",
    ))
}

/// The cosigner keys a tree transaction lists on its input.
fn cosigners(psbt: &Psbt) -> Result<Vec<PublicKey>> {
    let input = psbt.inputs.first().context("tree: no input")?;
    input
        .unknown
        .iter()
        .filter(|(k, _)| k.key.starts_with(&VTXO_COSIGNER_PSBT_KEY))
        .map(|(_, v)| PublicKey::from_slice(v).context("tree: cosigner key"))
        .collect()
}

/// The script of an output only `cosigners` (MuSig2, keys sorted) can spend before the sweep leaf
/// opens: as `ark_core::batch::sign_batch_tree_tx` derives it.
fn locked_to(
    secp: &Secp256k1<bitcoin::secp256k1::All>,
    sweep: &ScriptBuf,
    cosigners: &[PublicKey],
) -> Result<ScriptBuf> {
    let mut keys: Vec<musig::PublicKey> = cosigners.iter().map(|k| to_musig_pk(*k)).collect();
    keys.sort_by_key(|k| k.serialize());
    let refs: Vec<&musig::PublicKey> = keys.iter().collect();
    let agg = musig::musig::KeyAggCache::new(&refs).agg_pk();
    let spend = TaprootBuilder::new()
        .add_leaf_with_ver(0, sweep.clone(), LeafVersion::TapScript)
        .context("tree: sweep leaf")?
        .finalize(secp, from_musig_xonly(agg))
        .map_err(|_| crate::Error::msg("tree: sweep taproot"))?;
    Ok(tr_script_pubkey(&spend))
}

/// Every (asset, output index, amount) the transaction's asset packet assigns.
pub fn asset_outputs(tx: &Transaction) -> Result<Vec<(AssetId, u16, u64)>> {
    let Some(payload) =
        extension::find_packet_payload(tx, ASSET_PACKET_TYPE).context("asset packet")?
    else {
        return Ok(vec![]);
    };
    decode_packet(payload)
}

fn decode_packet(payload: &[u8]) -> Result<Vec<(AssetId, u16, u64)>> {
    let mut r = Reader(payload);
    let mut out = vec![];
    for _ in 0..r.uvarint()? {
        let presence = r.byte()?;
        let id = if presence & 0x01 != 0 {
            Some(r.asset_id()?)
        } else {
            None
        };
        if presence & 0x02 != 0 {
            // The control asset: by id, or by group index.
            match r.byte()? {
                0x01 => {
                    r.asset_id()?;
                }
                0x02 => {
                    r.take(2)?;
                }
                t => return Err(crate::Error(format!("asset packet: control ref type {t}"))),
            }
        }
        if presence & 0x04 != 0 {
            for _ in 0..r.uvarint()? {
                let key = r.uvarint()?;
                r.take(usize::try_from(key).context("asset packet: metadata")?)?;
                let value = r.uvarint()?;
                r.take(usize::try_from(value).context("asset packet: metadata")?)?;
            }
        }
        for _ in 0..r.uvarint()? {
            match r.byte()? {
                0x01 => {}
                0x02 => {
                    r.take(32)?;
                }
                t => return Err(crate::Error(format!("asset packet: input type {t}"))),
            }
            r.take(2)?;
            r.uvarint()?;
        }
        for _ in 0..r.uvarint()? {
            if r.byte()? != 0x01 {
                return Err(crate::Error::msg("asset packet: output type"));
            }
            let vout = u16::from_le_bytes([r.byte()?, r.byte()?]);
            let amount = r.uvarint()?;
            // An issuance (no id) creates a new asset: never the offer's.
            if let Some(id) = id {
                out.push((id, vout, amount));
            }
        }
    }
    if !r.0.is_empty() {
        return Err(crate::Error::msg("asset packet: trailing bytes"));
    }
    Ok(out)
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.0.len() < n {
            return Err(crate::Error::msg("asset packet: truncated"));
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Ok(head)
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn uvarint(&mut self) -> Result<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            value |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(crate::Error::msg("asset packet: varint overflows"))
    }

    /// txid in display byte order, then the group index (u16 LE).
    fn asset_id(&mut self) -> Result<AssetId> {
        let mut txid = [0u8; 32];
        txid.copy_from_slice(self.take(32)?);
        txid.reverse();
        let group_index = u16::from_le_bytes([self.byte()?, self.byte()?]);
        Ok(AssetId {
            txid: Txid::from_byte_array(txid),
            group_index,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_core::asset::packet::AssetGroup;
    use ark_core::asset::packet::AssetInput;
    use ark_core::asset::packet::AssetOutput;
    use ark_core::asset::packet::AssetRef;
    use ark_core::asset::packet::Packet;
    use std::str::FromStr;

    fn usd() -> AssetId {
        AssetId::from_str(&format!("{}0100", "ab".repeat(32))).expect("asset id")
    }

    #[test]
    fn decodes_what_ark_core_encodes() {
        let packet = Packet {
            groups: vec![
                AssetGroup {
                    asset_id: Some(usd()),
                    control_asset: None,
                    metadata: None,
                    inputs: vec![AssetInput {
                        input_index: 1,
                        amount: 500,
                    }],
                    outputs: vec![
                        AssetOutput {
                            output_index: 0,
                            amount: 300,
                        },
                        AssetOutput {
                            output_index: 2,
                            amount: 200,
                        },
                    ],
                },
                AssetGroup {
                    asset_id: None,
                    control_asset: Some(AssetRef::ByGroup(0)),
                    metadata: Some(vec![("ticker".into(), "X".into())]),
                    inputs: vec![],
                    outputs: vec![AssetOutput {
                        output_index: 1,
                        amount: 7,
                    }],
                },
            ],
        };
        assert_eq!(
            decode_packet(&packet.encode()).expect("decodes"),
            vec![(usd(), 0, 300), (usd(), 2, 200)]
        );
    }

    #[test]
    fn refuses_truncated_packets() {
        let packet = Packet {
            groups: vec![AssetGroup {
                asset_id: Some(usd()),
                control_asset: None,
                metadata: None,
                inputs: vec![],
                outputs: vec![AssetOutput {
                    output_index: 0,
                    amount: 1 << 40,
                }],
            }],
        };
        let bytes = packet.encode();
        assert!(decode_packet(&bytes[..bytes.len() - 1]).is_err());
        let mut longer = bytes;
        longer.push(0);
        assert!(decode_packet(&longer).is_err());
    }
}
