//! Traces over OTLP/HTTP. Off unless `OTEL_EXPORTER_OTLP_ENDPOINT` or
//! `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` is set. Agent spans use the
//! OpenTelemetry `gen_ai.*` attribute names.

use std::borrow::Cow;

use anyhow::{Context as _, Result};
use opentelemetry::trace::{Span as _, TraceContextExt as _, Tracer as _};
use opentelemetry::{Context, ContextGuard, KeyValue, global};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::trace::SdkTracerProvider;

pub struct Exporter(Option<SdkTracerProvider>);

/// Start exporting when an endpoint is configured. Call before the async
/// runtime starts: the exporter owns a blocking HTTP client.
///
/// # Errors
/// When the configured endpoint cannot be used.
pub fn init() -> Result<Exporter> {
    let configured = [
        "OTEL_EXPORTER_OTLP_ENDPOINT",
        "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
    ]
    .iter()
    .any(|k| std::env::var_os(k).is_some());
    if !configured {
        return Ok(Exporter(None));
    }
    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .build()
        .context("cannot export traces to the configured OTLP endpoint")?;
    let provider = SdkTracerProvider::builder()
        .with_batch_exporter(exporter)
        .with_resource(Resource::builder().with_service_name("tokengrid").build())
        .build();
    global::set_tracer_provider(provider.clone());
    Ok(Exporter(Some(provider)))
}

impl Exporter {
    /// Send what is buffered. Call after the async runtime has stopped.
    pub fn flush(self) {
        if let Some(Err(e)) = self.0.map(|p| p.shutdown()) {
            eprintln!("traces not delivered: {e}");
        }
    }
}

/// Start a span under the current one. It ends when the guard is dropped, so
/// guards must be dropped in the reverse of the order they were made.
#[must_use]
pub fn span(
    name: impl Into<Cow<'static, str>>,
    attributes: impl IntoIterator<Item = KeyValue>,
) -> ContextGuard {
    let mut span = global::tracer("tokengrid").start(name);
    span.set_attributes(attributes);
    Context::current_with_span(span).attach()
}

/// Set an attribute on the current span.
pub fn set(key: &'static str, value: impl Into<opentelemetry::Value>) {
    Context::current()
        .span()
        .set_attribute(KeyValue::new(key, value));
}
