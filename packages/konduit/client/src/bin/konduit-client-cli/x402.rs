//! Private demo mechanisms over the x402 v2 HTTP envelopes.
use crate::{errors::Error, output, run::Ctx};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use konduit_client::{pay::Payment, rail};
use konduit_core::{Duration, Keytag, Lock, Secret};
use konduit_l2_dto::squash;
use reqwest::{Client, Response, StatusCode, Url, header};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum Rail {
    Cln,
    #[cfg(feature = "bln")]
    Bln,
}

#[derive(Debug, clap::Args)]
pub struct FetchArgs {
    /// HTTPS resource URL (HTTP is allowed on loopback only).
    url: Url,
    #[arg(long, value_enum)]
    rail: Rail,
    /// Hard total debit limit in lovelace, including fees.
    #[arg(long)]
    max_debit: u64,
    /// Maximum invoice amount in millisatoshis (BLN).
    #[cfg(feature = "bln")]
    #[arg(long, required_if_eq("rail", "bln"))]
    max_msat: Option<u64>,
    /// Principal in lovelace, before fees (BLN).
    #[cfg(feature = "bln")]
    #[arg(long, required_if_eq("rail", "bln"))]
    bln_principal: Option<u64>,
    #[cfg(feature = "bln")]
    #[arg(long, default_value = "testnet", value_parser = ["testnet", "signet", "regtest"])]
    bitcoin_test_network: String,
    /// Smoke only: replay the proof without paying again, and require refusal.
    #[arg(long)]
    check_replay: bool,
}

fn fail(message: impl Into<String>) -> Error {
    Error::X402(message.into())
}

fn decode<T: DeserializeOwned>(response: &Response, name: &'static str) -> Result<T, Error> {
    let values = response.headers().get_all(name);
    let mut iter = values.iter();
    let value = iter.next().ok_or_else(|| fail(format!("missing {name}")))?;
    if iter.next().is_some() || value.len() > 8192 {
        return Err(fail(format!("invalid {name}")));
    }
    let bytes = STANDARD
        .decode(value)
        .map_err(|_| fail(format!("invalid {name}")))?;
    serde_json::from_slice(&bytes).map_err(|_| fail(format!("invalid {name}")))
}

fn amount(value: &Value) -> Option<u64> {
    let text = value.as_str()?;
    if text.bytes().any(|b| !b.is_ascii_digit()) {
        return None;
    }
    text.parse::<u64>()
        .ok()
        .filter(|n| *n > 0 && n.to_string() == text)
}

fn payment(request: &FetchArgs, offer: &Value) -> Result<Payment, Error> {
    let invalid = || fail("invalid or over-budget offer");
    let principal = amount(&offer["amount"]).ok_or_else(invalid)?;
    let lifetime = offer["maxTimeoutSeconds"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(invalid)?;
    let now = output::now_ms();
    let extra = &offer["extra"];
    if offer["scheme"] != "exact"
        || extra["paymentFlow"] != "upfront"
        || !extra["purchaseId"].as_str().is_some_and(|s| {
            s.len() == 32
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
    {
        return Err(invalid());
    }
    match request.rail {
        Rail::Cln => {
            let invoice = &extra["invoice"];
            let expires = invoice["expiresAtMs"].as_u64().ok_or_else(invalid)?;
            if offer["network"] != "cardano:devnet-42"
                || offer["asset"] != "lovelace"
                || principal > request.max_debit
                || expires <= now
                || expires - now > lifetime.saturating_mul(1000)
            {
                return Err(invalid());
            }
            let native = rail::cln::invoice::Response {
                payee: serde_json::from_value(offer["payTo"].clone()).map_err(|_| invalid())?,
                lock: serde_json::from_value(invoice["lock"].clone()).map_err(|_| invalid())?,
                amount: principal,
                timeout: Duration::from_millis(expires),
            };
            Ok(rail::cln::payment(request.url.as_str(), &native))
        }
        #[cfg(feature = "bln")]
        Rail::Bln => {
            let text = extra["invoice"].as_str().ok_or_else(invalid)?;
            let invoice: bln_sdk::types::Invoice = text.parse().map_err(|_| invalid())?;
            let inbound = request
                .bln_principal
                .filter(|n| *n > 0 && *n <= request.max_debit);
            if offer["network"] != format!("konduit-ln:{}", request.bitcoin_test_network)
                || invoice.test_network() != Some(request.bitcoin_test_network.as_str())
                || offer["asset"] != "BTC"
                || !request.max_msat.is_some_and(|max| principal <= max)
                || invoice.amount_msat != principal
                || offer["payTo"] != hex::encode(invoice.payee_compressed.serialize())
                || invoice.description.is_none()
                || invoice.description_hash.is_some()
                || invoice.expiry_seconds() != lifetime
                || invoice.created_at() > now / 1000 + 60
            {
                return Err(invalid());
            }
            let expiry = invoice
                .created_at()
                .checked_add(lifetime)
                .and_then(|seconds| seconds.checked_mul(1000))
                .filter(|ms| *ms > now)
                .ok_or_else(invalid)?;
            let mut payment = rail::bln::payment(text, &invoice, inbound.ok_or_else(invalid)?);
            payment.expires = Some(Duration::from_millis(expiry));
            Ok(payment)
        }
    }
}

pub async fn fetch(ctx: &mut Ctx, keytag: &Keytag, request: &FetchArgs) -> Result<Value, Error> {
    let url = &request.url;
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "[::1]"));
    if !(url.scheme() == "https" || url.scheme() == "http" && loopback)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(fail(
            "use HTTPS or a literal loopback HTTP URL, without credentials or fragments",
        ));
    }
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(std::time::Duration::from_secs(25))
        .build()
        .map_err(|_| fail("cannot initialize HTTP client"))?;
    let response = client
        .get(url.clone())
        .send()
        .await
        .map_err(|_| fail("resource unavailable"))?;
    if response.status() != StatusCode::PAYMENT_REQUIRED {
        return Err(fail(format!(
            "expected HTTP 402, got {}",
            response.status()
        )));
    }
    let required: Value = decode(&response, "payment-required")?;
    if required["x402Version"] != 2 || required["resource"]["url"] != url.as_str() {
        return Err(fail("challenge does not match the target resource"));
    }
    let (rail, method) = match request.rail {
        Rail::Cln => ("cln", "konduit-cln-v1"),
        #[cfg(feature = "bln")]
        Rail::Bln => ("bln", "konduit-bln-v1"),
    };
    let accepts = required["accepts"]
        .as_array()
        .ok_or_else(|| fail("missing offers"))?;
    #[cfg(feature = "bln")]
    if request.check_replay
        && ["konduit-cln-v1", "konduit-bln-v1"].iter().any(|method| {
            accepts
                .iter()
                .filter(|offer| offer["extra"]["assetTransferMethod"] == *method)
                .count()
                != 1
        })
    {
        return Err(fail("expected exactly one offer per demo rail"));
    }
    let mut offers = accepts
        .iter()
        .filter(|offer| offer["extra"]["assetTransferMethod"] == method);
    let offer = offers
        .next()
        .ok_or_else(|| fail("requested rail not offered"))?;
    if offers.next().is_some() {
        return Err(fail("ambiguous offers for the requested rail"));
    }
    let payment = payment(request, offer)?;
    let lock = payment.lock;
    let paid = ctx
        .pay_for_proof(keytag, payment, request.max_debit)
        .await
        .map_err(|_| fail("payment did not return a result; check the channel before retrying"))?;
    let secret = match paid.outcome.secret() {
        Some(secret) => secret,
        None => recover(ctx, keytag, lock, paid.quote.index).await?,
    };
    if Lock::from(secret) != lock {
        return Err(fail("payment returned a different proof; do not pay again"));
    }
    let payload = json!({
        "x402Version": 2, "accepted": offer, "payload": {"preimage": hex::encode(secret.0)}
    });
    let mut proof = header::HeaderValue::from_str(&STANDARD.encode(payload.to_string()))
        .map_err(|_| fail("could not encode proof"))?;
    proof.set_sensitive(true);
    let retry = || {
        client
            .get(url.clone())
            .header("payment-signature", proof.clone())
    };
    let mut delivered = retry()
        .send()
        .await
        .map_err(|_| fail("paid, delivery unknown; do not pay again"))?;
    let receipt: Value = decode(&delivered, "payment-response")
        .map_err(|_| fail("paid, no valid settlement response; do not pay again"))?;
    let transaction = hex::encode(lock.0);
    if !delivered.status().is_success()
        || receipt["success"] != true
        || receipt["network"] != offer["network"]
        || receipt["transaction"] != transaction
    {
        return Err(fail("paid, resource not delivered; do not pay again"));
    }
    let mut body = Vec::new();
    while let Some(chunk) = delivered
        .chunk()
        .await
        .map_err(|_| fail("paid, response interrupted; do not pay again"))?
    {
        if body.len().saturating_add(chunk.len()) > 65_536 {
            return Err(fail("paid, response too large; do not pay again"));
        }
        body.extend_from_slice(&chunk);
    }
    if request.check_replay {
        let response = retry()
            .send()
            .await
            .map_err(|_| fail("replay check unavailable"))?;
        let rejected: Value = decode(&response, "payment-response")?;
        if response.status() != StatusCode::PAYMENT_REQUIRED
            || rejected["errorReason"] != "duplicate_settlement"
        {
            return Err(fail("replay was not rejected"));
        }
    }
    Ok(json!({
        "rail": rail, "transaction": transaction, "network": receipt["network"],
        "body": String::from_utf8_lossy(&body), "replayRejected": request.check_replay
    }))
}

async fn recover(ctx: &mut Ctx, keytag: &Keytag, lock: Lock, index: u64) -> Result<Secret, Error> {
    let (key, tag) = keytag.split();
    for attempt in 0..5 {
        if attempt > 0 {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
        if let Ok(squash::Response::Incomplete(proposal) | squash::Response::Stale(proposal)) =
            ctx.squash_status(keytag).await
        {
            for cheque in proposal.unlockeds {
                if cheque.index() == index
                    && cheque.lock() == lock
                    && let Ok(verified) = cheque.try_verify(&key, &tag)
                {
                    return Ok(*verified.secret());
                }
            }
        }
    }
    Err(fail(
        "payment pending; proof not yet available, do not pay again",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    #[cfg(feature = "bln")]
    fn fetch_requires_explicit_spend_limits() {
        let args = [
            "konduit-client-cli",
            "l2",
            "fetch",
            "http://127.0.0.1:5675/resource",
            "--rail",
            "bln",
            "--max-debit",
            "3000000",
        ];
        assert!(crate::args::Cli::try_parse_from(args).is_err());
        assert!(
            crate::args::Cli::try_parse_from(args.into_iter().chain([
                "--max-msat",
                "100000",
                "--bln-principal",
                "2000000",
            ]))
            .is_ok()
        );
    }

    #[test]
    fn fetch_accepts_native_cln_with_only_a_debit_limit() {
        assert!(
            crate::args::Cli::try_parse_from([
                "konduit-client-cli",
                "l2",
                "fetch",
                "http://127.0.0.1:5675/resource",
                "--rail",
                "cln",
                "--max-debit",
                "3000000",
            ])
            .is_ok()
        );
    }

    #[test]
    fn native_offer_preserves_invoice_and_rejects_bad_terms() {
        let request = FetchArgs {
            url: "http://127.0.0.1:5675/resource".parse().unwrap(),
            rail: Rail::Cln,
            max_debit: 2_000,
            #[cfg(feature = "bln")]
            max_msat: None,
            #[cfg(feature = "bln")]
            bln_principal: None,
            #[cfg(feature = "bln")]
            bitcoin_test_network: "testnet".into(),
            check_replay: false,
        };
        let mut offer = json!({
            "scheme": "exact", "network": "cardano:devnet-42", "asset": "lovelace",
            "amount": "1000", "payTo": "01".repeat(32), "maxTimeoutSeconds": 300,
            "extra": {"paymentFlow": "upfront", "purchaseId": "ab".repeat(16),
                      "invoice": {"lock": "02".repeat(32), "expiresAtMs": output::now_ms() + 50_000}}
        });
        let pay = payment(&request, &offer).unwrap();
        assert_eq!(pay.amount, 1000);
        assert_eq!(pay.lock, Lock([2; 32]));
        offer["amount"] = json!("2001");
        assert!(payment(&request, &offer).is_err());
        offer["amount"] = json!("1000");
        offer["extra"]["invoice"]["expiresAtMs"] = json!(1);
        assert!(payment(&request, &offer).is_err());
    }
}
