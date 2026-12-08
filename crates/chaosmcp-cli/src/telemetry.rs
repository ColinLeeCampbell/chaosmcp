//! Diagnostics and optional OpenTelemetry export.
//!
//! Human-readable diagnostics always go to stderr (never stdout, which
//! carries MCP traffic). OTLP export is off unless requested, so ChaosMCP
//! works without a collector.

use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

use crate::OtlpArgs;

#[derive(Default)]
pub struct Telemetry {
    #[cfg(feature = "otlp")]
    tracer: Option<opentelemetry_sdk::trace::SdkTracerProvider>,
    #[cfg(feature = "otlp")]
    meter: Option<opentelemetry_sdk::metrics::SdkMeterProvider>,
}

impl Telemetry {
    /// Flush and stop exporters. Call outside the async runtime.
    pub fn shutdown(self) {
        #[cfg(feature = "otlp")]
        {
            if let Some(t) = self.tracer
                && let Err(e) = t.shutdown()
            {
                eprintln!("chaosmcp: trace export shutdown failed: {e}");
            }
            if let Some(m) = self.meter
                && let Err(e) = m.shutdown()
            {
                eprintln!("chaosmcp: metric export shutdown failed: {e}");
            }
        }
    }
}

fn stderr_filter(verbose: u8) -> EnvFilter {
    let default = match verbose {
        0 => "warn",
        1 => "info",
        _ => "debug",
    };
    EnvFilter::try_from_env("CHAOSMCP_LOG").unwrap_or_else(|_| EnvFilter::new(default))
}

pub fn init(otlp: &OtlpArgs, verbose: u8) -> anyhow::Result<Telemetry> {
    let fmt = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_target(false)
        .with_filter(stderr_filter(verbose));

    let enabled = otlp.otlp || otlp.otlp_endpoint.is_some();
    if !enabled {
        let _ = tracing_subscriber::registry().with(fmt).try_init();
        return Ok(Telemetry::default());
    }

    #[cfg(feature = "otlp")]
    {
        use opentelemetry::trace::TracerProvider as _;
        use opentelemetry_otlp::WithExportConfig;
        use opentelemetry_sdk::Resource;

        let resource = Resource::builder()
            .with_service_name("chaosmcp")
            .with_attribute(opentelemetry::KeyValue::new(
                "service.version",
                chaosmcp_core::VERSION,
            ))
            .build();
        let base = otlp
            .otlp_endpoint
            .as_deref()
            .map(|b| b.trim_end_matches('/').to_owned());

        let mut span_exporter = opentelemetry_otlp::SpanExporter::builder().with_http();
        if let Some(b) = &base {
            span_exporter = span_exporter.with_endpoint(format!("{b}/v1/traces"));
        }
        let tracer_provider = opentelemetry_sdk::trace::SdkTracerProvider::builder()
            .with_batch_exporter(span_exporter.build()?)
            .with_resource(resource.clone())
            .build();

        let mut metric_exporter = opentelemetry_otlp::MetricExporter::builder().with_http();
        if let Some(b) = &base {
            metric_exporter = metric_exporter.with_endpoint(format!("{b}/v1/metrics"));
        }
        let meter_provider = opentelemetry_sdk::metrics::SdkMeterProvider::builder()
            .with_periodic_exporter(metric_exporter.build()?)
            .with_resource(resource)
            .build();
        opentelemetry::global::set_meter_provider(meter_provider.clone());

        let otel_targets = Targets::new()
            .with_target("chaosmcp_proxy", LevelFilter::INFO)
            .with_target("chaosmcp_cli", LevelFilter::INFO)
            .with_target("chaosmcp", LevelFilter::INFO);
        let otel = tracing_opentelemetry::layer()
            .with_tracer(tracer_provider.tracer("chaosmcp"))
            .with_filter(otel_targets);
        let _ = tracing_subscriber::registry()
            .with(fmt)
            .with(otel)
            .try_init();
        Ok(Telemetry {
            tracer: Some(tracer_provider),
            meter: Some(meter_provider),
        })
    }
    #[cfg(not(feature = "otlp"))]
    {
        let _ = (Targets::new(), LevelFilter::INFO);
        let _ = tracing_subscriber::registry().with(fmt).try_init();
        anyhow::bail!("this build of chaosmcp was compiled without the `otlp` feature")
    }
}
