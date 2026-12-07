//! The line format, as a `tracing_subscriber` layer.
//!
//! JSON, one object per line, keys in this order:
//! `{"timestamp","level","target","event","fields","spans"}`. `spans` is left out when the
//! event is in none; each span is `{"name", ..its fields}`, outermost first.
//!
//! Text: `<HH:MM:SS.mmm> <LEVEL> <event> k=v .. [span k=v > span k=v]`. A string value is
//! quoted (as JSON) only if it is empty or holds whitespace, `"`, `=`, `[` or `]`.
//!
//! Fields keep the order they were written in. A value is a number or a bool when it was
//! recorded as one, and otherwise its text: `%x` is `x`'s Display, `?x` its Debug. The text is
//! never parsed back into anything.

use std::{fmt::Write as _, io::Write as _};

use serde_json::Value;
use tracing::{
    Event, Level, Subscriber,
    field::{Field, Visit},
    span,
};
use tracing_log::NormalizeEvent;
use tracing_subscriber::{
    fmt::{
        MakeWriter,
        format::Writer,
        time::{FormatTime, SystemTime},
    },
    layer::Context,
    registry::LookupSpan,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Json,
    Text,
}

/// Writes each event as one line to `writer`.
pub struct Layer<W> {
    format: Format,
    ansi: bool,
    writer: W,
}

impl<W> Layer<W> {
    /// `ansi` colours text lines; JSON ignores it.
    pub fn new(format: Format, ansi: bool, writer: W) -> Self {
        Self {
            format,
            ansi,
            writer,
        }
    }
}

type Fields = Vec<(&'static str, Value)>;

/// A span's fields, kept in its extensions.
struct SpanFields(Fields);

impl<S, W> tracing_subscriber::Layer<S> for Layer<W>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: for<'w> MakeWriter<'w> + 'static,
{
    fn on_new_span(&self, attrs: &span::Attributes<'_>, id: &span::Id, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(id) else { return };
        let mut fields = Fields::new();
        attrs.record(&mut Collect(&mut fields));
        span.extensions_mut().insert(SpanFields(fields));
    }

    fn on_record(&self, id: &span::Id, values: &span::Record<'_>, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(id) else { return };
        if let Some(SpanFields(fields)) = span.extensions_mut().get_mut::<SpanFields>() {
            values.record(&mut Collect(fields));
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        // Records bridged from `log` arrive under one generic callsite, with the real
        // target and location as `log.*` fields.
        let normalized = event.normalized_metadata();
        let meta = normalized.as_ref().unwrap_or_else(|| event.metadata());

        let mut fields = Fields::new();
        event.record(&mut Collect(&mut fields));
        fields.retain(|(k, _)| !k.starts_with("log."));
        let name = match take(&mut fields, "message") {
            Some(Value::String(message)) => message,
            Some(other) => other.to_string(),
            None => meta.target().to_owned(),
        };

        let spans: Vec<(&'static str, Fields)> = ctx
            .event_scope(event)
            .into_iter()
            .flat_map(|scope| scope.from_root())
            .map(|span| {
                let fields = span
                    .extensions()
                    .get::<SpanFields>()
                    .map(|f| f.0.clone())
                    .unwrap_or_default();
                (span.name(), fields)
            })
            .collect();

        let mut stamp = String::new();
        let _ = SystemTime.format_time(&mut Writer::new(&mut stamp));

        let line = match self.format {
            Format::Json => json_line(&stamp, meta.level(), meta.target(), &name, &fields, &spans),
            Format::Text => text_line(&stamp, meta.level(), &name, &fields, &spans, self.ansi),
        };
        let _ = self.writer.make_writer_for(meta).write_all(line.as_bytes());
    }
}

fn take(fields: &mut Fields, key: &str) -> Option<Value> {
    let at = fields.iter().position(|(k, _)| *k == key)?;
    Some(fields.remove(at).1)
}

fn json_line(
    stamp: &str,
    level: &Level,
    target: &str,
    name: &str,
    fields: &Fields,
    spans: &[(&'static str, Fields)],
) -> String {
    let mut out = String::from("{");
    json_entry(&mut out, "timestamp", &Value::from(stamp));
    out.push(',');
    json_entry(&mut out, "level", &Value::from(level.as_str()));
    out.push(',');
    json_entry(&mut out, "target", &Value::from(target));
    out.push(',');
    json_entry(&mut out, "event", &Value::from(name));
    out.push_str(",\"fields\":");
    json_object(&mut out, None, fields);
    if !spans.is_empty() {
        out.push_str(",\"spans\":[");
        for (i, (span, fields)) in spans.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            json_object(&mut out, Some(span), fields);
        }
        out.push(']');
    }
    out.push_str("}\n");
    out
}

fn json_entry(out: &mut String, key: &str, value: &Value) {
    let _ = write!(out, "{}:{value}", Value::from(key));
}

/// `{"name":..,fields..}`, or just the fields when `name` is `None`.
fn json_object(out: &mut String, name: Option<&str>, fields: &Fields) {
    out.push('{');
    let mut first = true;
    if let Some(name) = name {
        json_entry(out, "name", &Value::from(name));
        first = false;
    }
    for (k, v) in fields {
        if !std::mem::take(&mut first) {
            out.push(',');
        }
        json_entry(out, k, v);
    }
    out.push('}');
}

const RESET: &str = "\x1b[0m";
const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";

fn level_colour(level: &Level) -> &'static str {
    match *level {
        Level::ERROR => "\x1b[1;31m",
        Level::WARN => "\x1b[1;33m",
        Level::INFO => "\x1b[1;34m",
        Level::DEBUG => "\x1b[1;35m",
        Level::TRACE => "\x1b[2m",
    }
}

fn text_line(
    stamp: &str,
    level: &Level,
    name: &str,
    fields: &Fields,
    spans: &[(&'static str, Fields)],
    ansi: bool,
) -> String {
    // `SystemTime` writes RFC 3339 in UTC with microseconds: keep `HH:MM:SS.mmm`.
    let time = stamp.get(11..23).unwrap_or(stamp);
    let level_str = level.as_str();
    let mut out = String::new();
    if ansi {
        let _ = write!(
            out,
            "{DIM}{time}{RESET} {}{level_str:<5}{RESET} {BOLD}{name}{RESET}",
            level_colour(level)
        );
    } else {
        let _ = write!(out, "{time} {level_str:<5} {name}");
    }
    text_fields(&mut out, fields, ansi);
    if !spans.is_empty() {
        out.push_str(if ansi { " \x1b[2m[" } else { " [" });
        for (i, (span, fields)) in spans.iter().enumerate() {
            if i > 0 {
                out.push_str(" > ");
            }
            out.push_str(span);
            text_fields(&mut out, fields, false);
        }
        out.push(']');
        if ansi {
            out.push_str(RESET);
        }
    }
    out.push('\n');
    out
}

fn text_fields(out: &mut String, fields: &Fields, ansi: bool) {
    for (k, v) in fields {
        if ansi {
            let _ = write!(out, " {DIM}{k}={RESET}");
        } else {
            let _ = write!(out, " {k}=");
        }
        match v {
            Value::String(s) if needs_quotes(s) => {
                let _ = write!(out, "{v}");
            }
            Value::String(s) => out.push_str(s),
            other => {
                let _ = write!(out, "{other}");
            }
        }
    }
}

fn needs_quotes(s: &str) -> bool {
    s.is_empty()
        || s.chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '=' | '[' | ']'))
}

/// Records fields in order. A field recorded again (a span's `record`) replaces its value.
struct Collect<'a>(&'a mut Fields);

impl Collect<'_> {
    fn put(&mut self, field: &Field, value: Value) {
        let name = field.name();
        match self.0.iter_mut().find(|(k, _)| *k == name) {
            Some(slot) => slot.1 = value,
            None => self.0.push((name, value)),
        }
    }
}

impl Visit for Collect<'_> {
    fn record_f64(&mut self, field: &Field, value: f64) {
        let value = serde_json::Number::from_f64(value)
            .map_or_else(|| Value::from(value.to_string()), Value::Number);
        self.put(field, value);
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.put(field, value.into());
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.put(field, value.into());
    }

    fn record_i128(&mut self, field: &Field, value: i128) {
        let value = i64::try_from(value).map_or_else(|_| value.to_string().into(), Value::from);
        self.put(field, value);
    }

    fn record_u128(&mut self, field: &Field, value: u128) {
        let value = u64::try_from(value).map_or_else(|_| value.to_string().into(), Value::from);
        self.put(field, value);
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.put(field, value.into());
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.put(field, value.into());
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.put(field, value.to_string().into());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.put(field, format!("{value:?}").into());
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tracing_subscriber::layer::SubscriberExt;

    use super::*;

    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Buf {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn capture(format: Format, f: impl FnOnce()) -> String {
        let buf = Buf::default();
        let writer = buf.clone();
        let subscriber =
            tracing_subscriber::registry().with(Layer::new(format, false, move || writer.clone()));
        tracing::subscriber::with_default(subscriber, f);
        String::from_utf8(buf.0.lock().unwrap().clone()).unwrap()
    }

    fn emit() {
        let span = tracing::info_span!("claim.tick", tip = 81234_u64, tx = tracing::field::Empty);
        let _guard = span.enter();
        span.record("tx", "ab12");
        tracing::info!(
            keytag = %"00ff",
            claims = 3,
            ok = true,
            note = "two words",
            list = %"[1,2]",
            "claim.tx_landed"
        );
    }

    #[test]
    fn json_line_is_flat_and_typed() {
        let out = capture(Format::Json, emit);
        assert!(out.ends_with('\n'));
        assert!(
            out.starts_with(r#"{"timestamp":""#),
            "keys out of order: {out}"
        );
        let line: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(line["level"], "INFO");
        assert_eq!(line["target"], module_path!());
        assert_eq!(line["event"], "claim.tx_landed");
        assert_eq!(
            line["fields"],
            serde_json::json!({
                "keytag": "00ff",
                "claims": 3,
                "ok": true,
                "note": "two words",
                // Display text that looks like JSON stays text.
                "list": "[1,2]",
            })
        );
        assert_eq!(
            line["spans"],
            serde_json::json!([{ "name": "claim.tick", "tip": 81234, "tx": "ab12" }])
        );
    }

    #[test]
    fn json_keeps_field_order() {
        let out = capture(Format::Json, emit);
        let fields = &out[out.find("\"fields\":").unwrap()..];
        let order: Vec<usize> = ["keytag", "claims", "ok", "note", "list"]
            .iter()
            .map(|k| fields.find(&format!("\"{k}\"")).unwrap())
            .collect();
        assert!(order.is_sorted(), "{out}");
    }

    #[test]
    fn text_line_reads_left_to_right() {
        let out = capture(Format::Text, emit);
        let (time, rest) = out.split_once(' ').unwrap();
        assert_eq!(time.len(), "12:04:31.123".len(), "{out}");
        assert_eq!(
            rest,
            "INFO  claim.tx_landed keytag=00ff claims=3 ok=true note=\"two words\" \
             list=\"[1,2]\" [claim.tick tip=81234 tx=ab12]\n"
        );
    }

    #[test]
    fn event_without_spans_or_fields() {
        let out = capture(Format::Json, || tracing::warn!("server.started"));
        let line: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(line["fields"], serde_json::json!({}));
        assert!(line.get("spans").is_none());
        let out = capture(Format::Text, || tracing::warn!("server.started"));
        assert!(out.ends_with(" WARN  server.started\n"), "{out}");
    }

    #[test]
    fn bridged_log_records_keep_their_target() {
        let out = capture(Format::Json, || {
            let record = log::Record::builder()
                .level(log::Level::Warn)
                .target("actix_web::middleware::logger")
                .args(format_args!("GET /info 200"))
                .build();
            tracing_log::format_trace(&record).unwrap();
        });
        let line: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(line["target"], "actix_web::middleware::logger");
        assert_eq!(line["event"], "GET /info 200");
        assert_eq!(line["fields"], serde_json::json!({}));
    }
}
