//! One `server.request` span per request, and one `server.responded` event when it is done.
//! Replaces actix's access `Logger`. Debug: a request is per item, not progress.
use actix_web::{
    Error,
    body::MessageBody,
    dev::{ServiceRequest, ServiceResponse},
    middleware::Next,
};
use std::time::Instant;
use tracing::Instrument;

pub async fn request(
    req: ServiceRequest,
    next: Next<impl MessageBody>,
) -> Result<ServiceResponse<impl MessageBody>, Error> {
    let span = tracing::debug_span!(
        "server.request",
        method = %req.method(),
        path = req.path(),
        keytag = tracing::field::Empty,
    );
    let start = Instant::now();
    let result = next.call(req).instrument(span.clone()).await;
    let elapsed_ms = start.elapsed().as_millis() as u64;
    let status = match &result {
        Ok(res) => res.status(),
        Err(e) => e.as_response_error().status_code(),
    };
    span.in_scope(|| {
        tracing::debug!(status = status.as_u16(), elapsed_ms, "server.responded");
    });
    result
}
