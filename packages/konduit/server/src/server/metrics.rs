//! `GET /metrics` on its own listener (`telemetry.listen`), apart from the public one.
use std::sync::Arc;

use actix_web::{App, HttpResponse, HttpServer, dev::Server, web};
use konduit_telemetry::metrics::Metrics;

/// Bind `addr` now; the returned server runs when awaited.
pub fn serve(addr: &str, metrics: Arc<Metrics>) -> std::io::Result<Server> {
    let metrics = web::Data::from(metrics);
    let server = HttpServer::new(move || {
        App::new()
            .app_data(metrics.clone())
            .route("/metrics", web::get().to(render))
    })
    .workers(1)
    .bind(addr)?
    .run();
    tracing::info!(addr, "server.metrics_listening");
    Ok(server)
}

async fn render(metrics: web::Data<Metrics>) -> HttpResponse {
    HttpResponse::Ok()
        .content_type("text/plain; version=0.0.4")
        .body(metrics.render())
}
