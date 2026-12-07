//! Counters from events, rendered as Prometheus text.
//!
//! Every event whose message is an event name (`<area>.<what>`, see the crate docs) is
//! counted, and the counter takes the event's name: `claim.tx_landed` under prefix
//! `konduit_server` is `konduit_server_claim_tx_landed_total`. A counter appears once its event
//! has fired. Records bridged from `log` are not counted: they carry prose, not names.
//!
//! The layer has its own filter, so what is counted doesn't change with `RUST_LOG`.

use std::{
    collections::{BTreeMap, HashMap},
    fmt::Write as _,
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use tracing::{
    Event, Subscriber,
    callsite::Identifier,
    field::{Field, Visit},
};
use tracing_log::NormalizeEvent;
use tracing_subscriber::layer::Context;

type Counter = Arc<AtomicU64>;

/// The counters, shared by the layer that counts and whoever renders them.
pub struct Metrics {
    prefix: String,
    info: Vec<(String, Vec<(String, String)>)>,
    start: f64,
    /// Per callsite: its counter, or `None` if its message is not an event name. A message is
    /// read once per callsite.
    callsites: RwLock<HashMap<Identifier, Option<Counter>>>,
    /// By metric name, for rendering.
    counters: RwLock<BTreeMap<String, Counter>>,
}

impl Metrics {
    /// `prefix`: every metric's name starts with `<prefix>_`, e.g. `konduit_server`.
    pub fn new(prefix: impl Into<String>) -> Self {
        Self {
            prefix: prefix.into(),
            info: Vec::new(),
            start: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or_default(),
            callsites: RwLock::default(),
            counters: RwLock::default(),
        }
    }

    /// A gauge fixed at 1 that carries labels: `<prefix>_<name>{k="v"} 1`, e.g. `build_info`.
    pub fn with_info(mut self, name: &str, labels: &[(&str, &str)]) -> Self {
        let labels = labels
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        self.info.push((name.to_owned(), labels));
        self
    }

    /// The counter for an event name, made on first use.
    fn counter(&self, event: &str) -> Counter {
        let name = format!("{}_{}_total", self.prefix, event.replace('.', "_"));
        let mut counters = self.counters.write().unwrap_or_else(|e| e.into_inner());
        counters.entry(name).or_default().clone()
    }

    fn count(&self, event: &Event<'_>) {
        let id = event.metadata().callsite();
        let known = self
            .callsites
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .cloned();
        let counter = match known {
            Some(counter) => counter,
            None => {
                let mut message = Message(None);
                event.record(&mut message);
                let counter = message
                    .0
                    .filter(|m| is_event_name(m))
                    .map(|m| self.counter(&m));
                self.callsites
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(id, counter.clone());
                counter
            }
        };
        if let Some(counter) = counter {
            counter.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Prometheus text format (0.0.4): the info gauges, `process_start_time_seconds`, then the
    /// counters by name.
    pub fn render(&self) -> String {
        let mut out = String::new();
        for (name, labels) in &self.info {
            let name = format!("{}_{name}", self.prefix);
            let labels = labels
                .iter()
                .map(|(k, v)| format!("{k}=\"{}\"", escape(v)))
                .collect::<Vec<_>>()
                .join(",");
            let _ = write!(out, "# TYPE {name} gauge\n{name}{{{labels}}} 1\n");
        }
        let _ = write!(
            out,
            "# TYPE process_start_time_seconds gauge\nprocess_start_time_seconds {}\n",
            self.start
        );
        let counters = self.counters.read().unwrap_or_else(|e| e.into_inner());
        for (name, counter) in counters.iter() {
            let n = counter.load(Ordering::Relaxed);
            let _ = write!(out, "# TYPE {name} counter\n{name} {n}\n");
        }
        out
    }
}

/// Counts events into [`Metrics`].
pub struct Layer(pub Arc<Metrics>);

impl<S: Subscriber> tracing_subscriber::Layer<S> for Layer {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        // `log` records share one callsite per level, and their messages are prose.
        if event.normalized_metadata().is_some() {
            return;
        }
        self.0.count(event);
    }
}

struct Message(Option<String>);

impl Visit for Message {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.0 = Some(value.to_owned());
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0 = Some(format!("{value:?}"));
        }
    }
}

/// `^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)+$`
pub fn is_event_name(s: &str) -> bool {
    let mut parts = 0;
    for part in s.split('.') {
        let mut chars = part.chars();
        if !chars.next().is_some_and(|c| c.is_ascii_lowercase()) {
            return false;
        }
        if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
            return false;
        }
        parts += 1;
    }
    parts >= 2
}

fn escape(v: &str) -> String {
    v.replace('\\', r"\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing_subscriber::layer::SubscriberExt;

    #[test]
    fn event_names() {
        assert!(is_event_name("claim.tx_landed"));
        assert!(is_event_name("a.b.c2"));
        assert!(!is_event_name("claim"));
        assert!(!is_event_name("claim tick failed"));
        assert!(!is_event_name("Claim.landed"));
        assert!(!is_event_name("claim..landed"));
        assert!(!is_event_name("claim.2x"));
    }

    #[test]
    fn counts_named_events_only() {
        let metrics =
            Arc::new(Metrics::new("k").with_info("build_info", &[("version", "1 (\"x\")")]));
        let subscriber = tracing_subscriber::registry().with(Layer(metrics.clone()));
        tracing::subscriber::with_default(subscriber, || {
            for _ in 0..3 {
                tracing::info!(tx = "ab", "claim.tx_landed");
            }
            tracing::debug!("index.synced");
            tracing::warn!("not an event name");
            let n = 2;
            tracing::info!("formatted {n}");
        });
        let text = metrics.render();
        assert!(text.contains("k_build_info{version=\"1 (\\\"x\\\")\"} 1\n"));
        assert!(
            text.contains("# TYPE k_claim_tx_landed_total counter\nk_claim_tx_landed_total 3\n")
        );
        assert!(text.contains("k_index_synced_total 1\n"));
        assert!(text.contains("process_start_time_seconds "));
        assert_eq!(text.matches(" counter\n").count(), 2, "{text}");
    }
}
