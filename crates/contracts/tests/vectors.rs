//! The Rust loader reproduces `contracts/vectors/offer.json`, written by the TypeScript side
//! (`contracts/gen-vectors.ts`), byte for byte.

use bitcoin::secp256k1::Keypair;
use bitcoin::secp256k1::PublicKey;
use bitcoin::secp256k1::Secp256k1;
use bitcoin::secp256k1::SecretKey;
use bitcoin::Network;
use bitcoin::XOnlyPublicKey;
use serde_json::Value as Json;
use std::str::FromStr;
use striker_contracts::offer::encode_quote;
use striker_contracts::offer::quote_digest;
use striker_contracts::offer::quote_tag_hash;
use striker_contracts::offer::sign_quote;
use striker_contracts::offer::Offer;
use striker_contracts::offer::Quote;
use striker_contracts::offer::QuoteTerms;
use striker_contracts::offer::RenewTerms;
use striker_contracts::offer::Side;
use striker_contracts::Operator;

fn vectors() -> Json {
    serde_json::from_str(include_str!("../../../contracts/vectors/offer.json"))
        .expect("vectors parse")
}

fn s<'a>(v: &'a Json, path: &str) -> &'a str {
    path.split('.')
        .fold(v, |v, k| &v[k])
        .as_str()
        .unwrap_or_else(|| panic!("vector {path} is not a string"))
}

fn n(v: &Json, path: &str) -> u64 {
    s(v, path)
        .parse()
        .unwrap_or_else(|_| panic!("vector {path} is not a number"))
}

fn offer(v: &Json) -> Offer {
    let operator = Operator {
        key: XOnlyPublicKey::from_str(s(v, "inputs.operatorKey")).expect("operator key"),
        exit_delay_seconds: n(v, "inputs.exitDelaySeconds") as u32,
    };
    Offer::new(
        terms(v),
        RenewTerms {
            striker: PublicKey::from_str(s(v, "inputs.striker")).expect("striker key"),
            renew_window: n(v, "inputs.renewWindow") as i64,
        },
        operator,
        Network::Regtest,
    )
    .expect("offer instantiates")
}

fn terms(v: &Json) -> QuoteTerms {
    QuoteTerms {
        maker: XOnlyPublicKey::from_str(s(v, "inputs.maker")).expect("maker key"),
        epoch: n(v, "inputs.epoch"),
        asset: s(v, "inputs.asset").into(),
    }
}

fn quote(v: &Json) -> Quote {
    Quote {
        side: if n(v, "quote.fields.side") == 0 {
            Side::SellBtc
        } else {
            Side::SellUsd
        },
        rate_num: n(v, "quote.fields.rateNum"),
        rate_den: n(v, "quote.fields.rateDen"),
        floor: n(v, "quote.fields.floor"),
        min_fill: n(v, "quote.fields.minFill"),
        expiry: n(v, "quote.fields.expiry"),
    }
}

#[test]
fn arkade_scripts() {
    let v = vectors();
    let o = offer(&v);
    let scripts = v["arkadeScripts"].as_object().expect("arkadeScripts");
    assert_eq!(scripts.len(), o.instance.arkade.len());
    for (name, expected) in scripts {
        assert_eq!(
            hex::encode(o.instance.arkade[name].as_bytes()),
            expected.as_str().unwrap_or_default(),
            "{name}"
        );
    }
}

#[test]
fn leaves_in_tree_order() {
    let v = vectors();
    let o = offer(&v);
    let expected: Vec<(String, String)> = v["leaves"]
        .as_array()
        .expect("leaves")
        .iter()
        .map(|l| {
            (
                l["name"].as_str().unwrap_or_default().into(),
                l["script"].as_str().unwrap_or_default().into(),
            )
        })
        .collect();
    let actual: Vec<(String, String)> = o
        .instance
        .leaves
        .iter()
        .map(|(n, s)| (n.clone(), hex::encode(s.as_bytes())))
        .collect();
    assert_eq!(actual, expected);
    for (name, _) in &expected {
        o.instance
            .leaf(name)
            .expect("every leaf has a control block");
    }
}

#[test]
fn pk_script_and_address() {
    let v = vectors();
    let o = offer(&v);
    assert_eq!(
        hex::encode(o.instance.script_pubkey().as_bytes()),
        s(&v, "pkScript")
    );
    assert_eq!(o.instance.address().encode(), s(&v, "address"));
}

#[test]
fn quote_tag_digest_signature_and_witness() {
    let v = vectors();
    let t = terms(&v);
    assert_eq!(
        hex::encode(quote_tag_hash(&t, Side::SellBtc).expect("tag")),
        s(&v, "quoteTagHash.sellBtc")
    );
    assert_eq!(
        hex::encode(quote_tag_hash(&t, Side::SellUsd).expect("tag")),
        s(&v, "quoteTagHash.sellUsd")
    );

    let q = quote(&v);
    let message = encode_quote(&q).expect("quote encodes");
    assert_eq!(hex::encode(&message), s(&v, "quote.encoded"));
    assert_eq!(
        hex::encode(quote_digest(&t, q.side, &message).expect("digest")),
        s(&v, "quote.digest")
    );

    let secret = SecretKey::from_str(s(&v, "quote.makerSecret")).expect("maker secret");
    let maker = Keypair::from_secret_key(&Secp256k1::new(), &secret);
    let (signed, signature) = sign_quote(&t, &q, &maker, &[0; 32]).expect("signs");
    assert_eq!(signed, message);
    assert_eq!(
        hex::encode(signature.serialize()),
        s(&v, "quote.signatureAuxZero")
    );

    let witness: Vec<String> = offer(&v)
        .fill_witness(q.side, &message, &signature)
        .expect("witness")
        .iter()
        .map(hex::encode)
        .collect();
    let expected: Vec<String> = v["quote"]["fillWitness"]
        .as_array()
        .expect("fillWitness")
        .iter()
        .map(|w| w.as_str().unwrap_or_default().into())
        .collect();
    assert_eq!(witness, expected);
}

#[test]
fn the_embedded_artifact_is_the_checked_in_one() {
    let on_disk = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../contracts/offer.json"
    ))
    .expect("read");
    assert_eq!(striker_contracts::OFFER_ARTIFACT, on_disk);
}
