use super::types::{get_info, graph_routes, payments, router_send, stream_wrapper};
use crate::{
    Api, CreateInvoiceRequest, CreatedInvoice, Error, Health, InvoiceState, InvoiceStatus,
    api::validate_commit_quote,
    lnd::{Config, types::route_hints},
    types::{PayRequest, PayResponse, QuoteRequest, QuoteResponse, RevealRequest, RevealResponse},
};
use async_trait::async_trait;
use futures::StreamExt;
use reqwest::{Method, RequestBuilder};
use serde::de::DeserializeOwned;
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::sync::Mutex;

#[derive(Debug)]
pub struct Client {
    config: Config,
    client: reqwest::Client,
    lookup_table: ThreadSafeLookupTable<[u8; 32], ([u8; 32], u64)>,
    last_cache_update: Arc<Mutex<u64>>,
}

pub type ThreadSafeLookupTable<K, V> = Arc<Mutex<HashMap<K, V>>>;

impl TryFrom<Config> for Client {
    type Error = Error;

    fn try_from(value: Config) -> crate::Result<Self> {
        let mut client_builder = reqwest::Client::builder().timeout(Duration::from_secs(30));
        if let Some(cert_bytes) = value.tls_certificate.as_ref() {
            let cert = reqwest::Certificate::from_pem(cert_bytes)
                .map_err(|e| Error::Init(format!("Failed to parse PEM: {}", e)))?;
            client_builder = client_builder.add_root_certificate(cert);
        }

        let client = client_builder
            .build()
            .map_err(|e| Error::Init(format!("Failed to build client: {}", e)))?;

        Ok(Self {
            config: value,
            client,
            lookup_table: Arc::new(Mutex::new(HashMap::new())),
            last_cache_update: Arc::new(Mutex::new(0)),
        })
    }
}

impl Client {
    fn url(&self, path: &str) -> String {
        format!("{}/{}", self.config.base_url, path)
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.client
            .request(method, self.url(path))
            .header("Grpc-Metadata-Macaroon", hex::encode(&self.config.macaroon))
    }

    fn get(&self, path: &str) -> RequestBuilder {
        self.request(Method::GET, path)
    }

    fn post(&self, path: &str) -> RequestBuilder {
        self.request(Method::POST, path)
    }

    async fn execute<T: DeserializeOwned>(&self, builder: RequestBuilder) -> crate::Result<T> {
        let response = builder.send().await?;
        if !response.status().is_success() {
            let status = response.status().into();
            let message = response.text().await?;
            return Err(Error::ApiError { status, message });
        }
        Ok(response.json().await?)
    }

    /// Stream handler that parses until a JSON object is complete.
    async fn execute_stream<T, F>(
        &self,
        builder: RequestBuilder,
        is_terminal: F,
    ) -> crate::Result<T>
    where
        T: DeserializeOwned,
        F: Fn(&T) -> bool,
    {
        let response = builder.send().await?;
        if !response.status().is_success() {
            let status = response.status().into();
            let message = response.text().await?;
            return Err(Error::ApiError { status, message });
        }

        let mut stream = response.bytes_stream();
        let mut buffer = Vec::new();
        let mut total_bytes_received = 0;

        while let Some(chunk_result) = stream.next().await {
            let chunk = chunk_result.map_err(|e| Error::Init(e.to_string()))?;
            total_bytes_received += chunk.len();
            buffer.extend_from_slice(&chunk);

            loop {
                let mut it = serde_json::Deserializer::from_slice(&buffer)
                    .into_iter::<stream_wrapper::StreamWrapper<T>>();
                match it.next() {
                    Some(Ok(wrapper)) => {
                        let offset = it.byte_offset();
                        let terminal = is_terminal(&wrapper.result);
                        if terminal {
                            return Ok(wrapper.result);
                        }
                        buffer.drain(..offset);
                        while !buffer.is_empty() && buffer[0].is_ascii_whitespace() {
                            buffer.remove(0);
                        }
                        continue;
                    }
                    Some(Err(e)) if e.is_eof() => {
                        break;
                    }
                    Some(Err(e)) => {
                        let snippet_len = std::cmp::min(buffer.len(), 100);
                        let snippet = String::from_utf8_lossy(&buffer[..snippet_len]);
                        println!(
                            "DEBUG: JSON Parse Error: {}. Buffer start: {}...",
                            e, snippet
                        );

                        if let Some(pos) = buffer.iter().position(|&b| b == b'\n') {
                            println!(
                                "DEBUG: Found newline at pos {}. Skipping invalid line.",
                                pos
                            );
                            buffer.drain(..pos + 1);
                            continue;
                        }
                        return Err(Error::ApiError {
                            status: 500,
                            message: format!("Unrecoverable JSON parse error in stream: {}", e),
                        });
                    }
                    None => break,
                }
            }
        }

        Err(Error::ApiError {
            status: 500,
            message: format!(
                "Stream closed without reaching terminal state. Total bytes received: {}",
                total_bytes_received
            ),
        })
    }

    pub async fn v1_getinfo(&self) -> crate::Result<get_info::GetInfo> {
        self.execute(self.get("v1/getinfo")).await
    }

    pub async fn create_invoice(
        &self,
        request: CreateInvoiceRequest,
    ) -> crate::Result<CreatedInvoice> {
        if request.amount_msat == 0 {
            return Err(Error::InvalidData(
                "invoice amount must be greater than zero".into(),
            ));
        }

        #[derive(serde::Serialize)]
        struct AddInvoiceRequest {
            memo: String,
            value_msat: String,
        }

        #[derive(serde::Deserialize)]
        struct AddInvoiceResponse {
            payment_request: String,
        }

        let response: AddInvoiceResponse = self
            .execute(self.post("v1/invoices").json(&AddInvoiceRequest {
                memo: request.description,
                value_msat: request.amount_msat.to_string(),
            }))
            .await?;

        Ok(CreatedInvoice {
            bolt11: response.payment_request,
        })
    }

    pub async fn v1_graph_routes(
        &self,
        payee: [u8; 33],
        amount_msat: u64,
        route_hints: &route_hints::RouteHints,
    ) -> crate::Result<graph_routes::GraphRoutes> {
        let path = format!(
            "v1/graph/routes/{}/{}",
            hex::encode(payee),
            amount_msat / 1000 + 1
        );
        self.execute(self.post(&path).json(route_hints)).await
    }

    pub async fn v1_payments(
        &self,
        query: &payments::Request,
    ) -> crate::Result<payments::Response> {
        self.execute(self.get("v1/payments").query(query)).await
    }

    pub async fn v2_router_send(
        &self,
        body: router_send::Request,
    ) -> crate::Result<router_send::Response> {
        let builder = self.post("v2/router/send").json(&body);
        self.execute_stream(builder, |res: &router_send::Response| {
            res.status == "SUCCEEDED" || res.status == "FAILED"
        })
        .await
    }

    async fn block_height(&self) -> crate::Result<u64> {
        self.v1_getinfo().await.map(|x| x.block_height as u64)
    }
}

#[async_trait]
impl Api for Client {
    async fn health(&self) -> crate::Result<Health> {
        let info = self.v1_getinfo().await?;
        Ok(Health {
            backend: "lnd".into(),
            identity_pubkey: Some(info.identity_pubkey),
            alias: Some(info.alias),
            network: info.chains.first().map(|chain| chain.network.clone()),
            block_height: Some(info.block_height),
            synced_to_chain: Some(info.synced_to_chain),
            synced_to_graph: Some(info.synced_to_graph),
            num_peers: Some(info.num_peers),
            num_active_channels: Some(info.num_active_channels),
        })
    }

    async fn create_invoice(&self, request: CreateInvoiceRequest) -> crate::Result<CreatedInvoice> {
        Client::create_invoice(self, request).await
    }

    async fn invoice_status(&self, payment_hash: [u8; 32]) -> crate::Result<InvoiceStatus> {
        // Only the fields the status needs: the full `types::invoices::Invoice`
        // is strict and breaks on fields LND versions disagree about.
        #[serde_with::serde_as]
        #[derive(serde::Deserialize)]
        struct LookupInvoice {
            state: String,
            #[serde_as(as = "Option<serde_with::DisplayFromStr>")]
            #[serde(default)]
            amt_paid_msat: Option<u64>,
            #[serde_as(as = "Option<serde_with::base64::Base64>")]
            #[serde(default)]
            r_preimage: Option<Vec<u8>>,
        }

        let invoice: LookupInvoice = self
            .execute(self.get(&format!("v1/invoice/{}", hex::encode(payment_hash))))
            .await?;
        let state = match invoice.state.as_str() {
            "OPEN" | "ACCEPTED" => InvoiceState::Open,
            "SETTLED" => InvoiceState::Paid,
            "CANCELED" => InvoiceState::Canceled,
            other => {
                return Err(Error::Parse(format!("unknown LND invoice state {other:?}")));
            }
        };
        let paid = state == InvoiceState::Paid;
        Ok(InvoiceStatus {
            state,
            amount_received_msat: invoice.amt_paid_msat.filter(|_| paid),
            preimage: invoice
                .r_preimage
                .filter(|preimage| paid && !preimage.is_empty())
                .map(hex::encode),
        })
    }

    async fn quote(&self, req: QuoteRequest) -> crate::Result<QuoteResponse> {
        let routes = self
            .v1_graph_routes(req.payee, req.amount_msat, &req.route_hints.clone().into())
            .await?;
        let route = routes.routes.first().ok_or(Error::ApiError {
            status: 404,
            message: "No route".into(),
        })?;

        let blocks = route
            .total_time_lock
            .checked_sub(self.block_height().await?)
            .ok_or(Error::Time)?;
        let relative_timeout = self
            .config
            .block_time
            .checked_mul(blocks as u32)
            .ok_or(Error::Time)?;

        Ok(QuoteResponse {
            backend: "lnd".into(),
            amount_msat: req.amount_msat,
            payee: req.payee,
            relative_timeout,
            fee_msat: route.total_fees_msat,
        })
    }

    async fn commit(&self, req: PayRequest) -> crate::Result<PayResponse> {
        validate_commit_quote("lnd", &req.quote, &req.invoice)?;
        let blocks = req
            .quote
            .relative_timeout
            .as_secs()
            .div_ceil(self.config.block_time.as_secs());

        let body = router_send::Request {
            cltv_limit: Some(blocks),
            fee_limit_msat: Some(req.quote.fee_msat),
            payment_request: Some(req.invoice.into()),
            ..Default::default()
        };

        let res = self.v2_router_send(body).await?;
        if res.status == "FAILED" {
            Err(Error::ApiError {
                status: 500,
                message: format!(
                    "LND payment failed ({}): {}",
                    if res.failure_reason.is_empty() {
                        "unspecified failure"
                    } else {
                        &res.failure_reason
                    },
                    res.payment_error
                ),
            })
        } else if res.payment_preimage.is_empty() {
            Err(Error::ApiError {
                status: 503,
                message: "Payment succeeded but no preimage returned".into(),
            })
        } else {
            Ok(PayResponse {
                secret: res.payment_preimage.as_slice().try_into().ok(),
            })
        }
    }

    async fn reveal(&self, req: RevealRequest) -> crate::Result<RevealResponse> {
        {
            let cache = self.lookup_table.lock().await;
            if let Some(secret) = cache.get(&req.lock) {
                return Ok(RevealResponse {
                    secret: Some(secret.0),
                });
            }
        }

        let last_update = *self.last_cache_update.lock().await;
        let res = self
            .v1_payments(&payments::Request {
                index_offset: Some(last_update),
                include_incomplete: false,
                ..Default::default()
            })
            .await?;

        let mut cache = self.lookup_table.lock().await;
        let mut last_idx = self.last_cache_update.lock().await;

        *last_idx = res.last_index_offset;
        for p in res.payments {
            if let Some(preimage) = p.payment_preimage {
                cache.insert(p.payment_hash, (preimage, p.payment_index));
            }
        }

        if cache.len() > self.config.max_cache_size {
            let threshold = res
                .last_index_offset
                .saturating_sub((self.config.max_cache_size / 2) as u64);
            cache.retain(|_, v| v.1 >= threshold);
        }

        Ok(RevealResponse {
            secret: cache.get(&req.lock).map(|s| s.0),
        })
    }
}
