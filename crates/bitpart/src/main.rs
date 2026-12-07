// Bitpart
// Copyright (C) 2025 Throneless Tech

// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.

// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU Affero General Public License for more details.

// You should have received a copy of the GNU Affero General Public License
// along with this program.  If not, see <http://www.gnu.org/licenses/>.

pub mod api;
mod channels;
mod csml;
pub mod db;
mod limits;
mod metrics;
mod socket;
mod tls;
mod utils;

use axum::{
    Router,
    extract::{Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::Response,
    routing::any,
};
use bitpart_common::error::{BitpartErrorKind, Result};
use clap::Parser;
use clap_verbosity_flag::Verbosity;
use directories::ProjectDirs;
use figment::{
    Figment,
    providers::{Env, Format, Serialized, Toml},
};
use figment_file_provider_adapter::FileAdapter;
use opentelemetry::trace::TracerProvider;
use opentelemetry_sdk::{metrics::SdkMeterProvider, trace::SdkTracer};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use subtle::ConstantTimeEq;
use tokio::sync::Mutex;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::{Instrument, info};
use tracing_log::AsTrace;
use tracing_opentelemetry::MetricsLayer;
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::prelude::*;

use api::ApiState;
use bitpart_common::db::migration::migrate;
use channels::signal;

/// Bitpart is a messaging tool that runs on top of Signal to support activists, journalists, and human rights defenders.
#[derive(Parser, Serialize, Deserialize)]
#[command(version, about, long_about = None)]
struct Cli {
    /// Verbosity
    #[command(flatten)]
    verbose: Verbosity,

    /// API authentication token
    #[arg(short, long)]
    #[serde(skip_serializing_if = "::std::option::Option::is_none")]
    auth: Option<String>,

    /// IP address and port to bind to
    #[arg(short, long)]
    #[serde(skip_serializing_if = "::std::option::Option::is_none")]
    bind: Option<String>,

    /// Path to sqlcipher database file
    #[arg(short, long)]
    #[serde(skip_serializing_if = "::std::option::Option::is_none")]
    database: Option<String>,

    /// Database encryption key
    #[arg(short, long)]
    #[serde(skip_serializing_if = "::std::option::Option::is_none")]
    key: Option<String>,

    /// Enable Opentelemetry
    #[arg(short, long)]
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    opentelemetry: bool,

    /// PEM certificate chain to serve the API over TLS (needs --tls-key)
    #[arg(long)]
    #[serde(skip_serializing_if = "::std::option::Option::is_none")]
    tls_cert: Option<String>,

    /// PEM private key for --tls-cert
    #[arg(long)]
    #[serde(skip_serializing_if = "::std::option::Option::is_none")]
    tls_key: Option<String>,

    /// PEM CA certificates; when set, clients must present a certificate signed by one of them
    #[arg(long)]
    #[serde(skip_serializing_if = "::std::option::Option::is_none")]
    tls_client_ca: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Config {
    /// Verbosity
    verbose: Verbosity,

    /// API authentication token
    auth: String,

    /// IP address and port to bind to
    bind: String,

    /// Path to sqlcipher database file
    database: String,

    /// Database encryption key
    key: String,

    /// Enable Opentelemetry
    #[serde(default)]
    opentelemetry: bool,

    /// PEM certificate chain to serve the API over TLS
    tls_cert: Option<String>,

    /// PEM private key for tls_cert
    tls_key: Option<String>,

    /// PEM CA certificates that client certificates must be signed by
    tls_client_ca: Option<String>,
}

/// Placeholder rendered in `Debug` output in place of sensitive values.
const REDACTED: &str = "<redacted>";

impl std::fmt::Debug for Cli {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cli")
            .field("verbose", &self.verbose)
            .field("auth", &self.auth.as_ref().map(|_| REDACTED))
            .field("bind", &self.bind)
            .field("database", &self.database)
            .field("key", &self.key.as_ref().map(|_| REDACTED))
            .field("opentelemetry", &self.opentelemetry)
            .field("tls_cert", &self.tls_cert)
            .field("tls_key", &self.tls_key)
            .field("tls_client_ca", &self.tls_client_ca)
            .finish()
    }
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("verbose", &self.verbose)
            .field("auth", &REDACTED)
            .field("bind", &self.bind)
            .field("database", &self.database)
            .field("key", &REDACTED)
            .field("opentelemetry", &self.opentelemetry)
            .field("tls_cert", &self.tls_cert)
            .field("tls_key", &self.tls_key)
            .field("tls_client_ca", &self.tls_client_ca)
            .finish()
    }
}

async fn authenticate(
    State(state): State<ApiState>,
    req: Request,
    next: Next,
) -> std::result::Result<Response, StatusCode> {
    let auth_header = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|header| header.to_str().ok());

    match auth_header {
        Some(auth_header) if auth_header.as_bytes().ct_eq(state.auth.as_bytes()).into() => {
            Ok(next.run(req).await)
        }
        _ => Err(StatusCode::UNAUTHORIZED),
    }
}

fn telemetry_tracer_init() -> Result<SdkTracer> {
    let otlp_exporter = opentelemetry_otlp::SpanExporter::builder().with_http();

    let tracer_provider = opentelemetry_sdk::trace::SdkTracerProvider::builder()
        .with_batch_exporter(otlp_exporter.build()?)
        .build();

    Ok(tracer_provider.tracer("bitpart_tracer"))
}

fn exported_span(meta: &tracing::Metadata<'_>) -> bool {
    meta.is_span() && meta.target().starts_with(env!("CARGO_CRATE_NAME"))
}

fn logged_event(meta: &tracing::Metadata<'_>, debug_logging: bool) -> bool {
    debug_logging
        || *meta.level() <= tracing::Level::ERROR
        || !["presage", "libsignal"]
            .iter()
            .any(|dependency| meta.target().starts_with(dependency))
}

fn telemetry_meter_init() -> Result<SdkMeterProvider> {
    let metric_exporter = opentelemetry_otlp::MetricExporter::builder().with_http();

    let meter_provider = opentelemetry_sdk::metrics::SdkMeterProvider::builder()
        .with_periodic_exporter(metric_exporter.build()?)
        .build();

    Ok(meter_provider)
}

struct SignalInstruments {
    _sent: opentelemetry::metrics::ObservableCounter<u64>,
    _received: opentelemetry::metrics::ObservableCounter<u64>,
    _status: opentelemetry::metrics::ObservableGauge<u64>,
    _bots: opentelemetry::metrics::ObservableGauge<u64>,
    _users: opentelemetry::metrics::ObservableGauge<u64>,
}

fn register_signal_metrics(registry: &metrics::MetricsRegistry) -> SignalInstruments {
    use opentelemetry::KeyValue;

    let meter = opentelemetry::global::meter("bitpart_signal");

    let sent = {
        let registry = registry.clone();
        meter
            .u64_observable_counter("bitpart.signal.messages.sent")
            .with_description("Signal messages sent by a bot channel")
            .with_callback(move |observer| {
                for (bot_id, channel, snap) in registry.snapshot_all() {
                    observer.observe(
                        snap.sent,
                        &[
                            KeyValue::new("bot_id", bot_id),
                            KeyValue::new("channel", channel),
                        ],
                    );
                }
            })
            .build()
    };

    let received = {
        let registry = registry.clone();
        meter
            .u64_observable_counter("bitpart.signal.messages.received")
            .with_description("Signal messages received by a bot channel")
            .with_callback(move |observer| {
                for (bot_id, channel, snap) in registry.snapshot_all() {
                    observer.observe(
                        snap.received,
                        &[
                            KeyValue::new("bot_id", bot_id),
                            KeyValue::new("channel", channel),
                        ],
                    );
                }
            })
            .build()
    };

    let status = {
        let registry = registry.clone();
        meter
            .u64_observable_gauge("bitpart.signal.connection_state")
            .with_description(
                "1 for a bot channel's current Signal connection state (unlinked, linked or failing), 0 for the others",
            )
            .with_callback(move |observer| {
                for (bot_id, channel, state, value) in registry.connection_states() {
                    observer.observe(
                        value,
                        &[
                            KeyValue::new("bot_id", bot_id),
                            KeyValue::new("channel", channel),
                            KeyValue::new("state", state),
                        ],
                    );
                }
            })
            .build()
    };

    let bots = {
        let registry = registry.clone();
        meter
            .u64_observable_gauge("bitpart.bots")
            .with_description("Bots stored on this bitpart instance")
            .with_callback(move |observer| observer.observe(registry.bots(), &[]))
            .build()
    };

    let users = {
        let registry = registry.clone();
        meter
            .u64_observable_gauge("bitpart.users")
            .with_description(
                "People who have messaged a bot and not deleted their data (window=all), or who were active in the last 30d or 7d",
            )
            .with_callback(move |observer| {
                for (bot_id, window, count) in registry.user_counts() {
                    observer.observe(
                        count,
                        &[
                            KeyValue::new("bot_id", bot_id),
                            KeyValue::new("window", window),
                        ],
                    );
                }
            })
            .build()
    };

    SignalInstruments {
        _sent: sent,
        _received: received,
        _status: status,
        _bots: bots,
        _users: users,
    }
}

async fn refresh_user_counts(pool: bitpart_common::db::Pool, registry: metrics::MetricsRegistry) {
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        match db::conversation::count_users(&pool).await {
            Ok(users) => registry.set_users(users),
            Err(error) => tracing::warn!(%error, "could not count users"),
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    // Set project directories
    let proj_dirs = ProjectDirs::from("tech", "throneless", "bitpart").ok_or(
        BitpartErrorKind::Directory("Failed to find project directories.".to_owned()),
    )?;

    // Merge the configuration from CLI, environment, files, container secrets
    let server: Config = Figment::new()
        .merge(FileAdapter::wrap(Toml::file(
            proj_dirs.config_dir().join("config.toml"),
        )))
        .merge(FileAdapter::wrap(Env::prefixed("BITPART_")))
        .merge(Serialized::defaults(Cli::parse()))
        .extract()?;

    let tls_files = tls::TlsFiles::from_settings(
        server.tls_cert.as_deref(),
        server.tls_key.as_deref(),
        server.tls_client_ca.as_deref(),
    )?;
    let bind_addr = server.bind.parse::<SocketAddr>().ok();
    if tls_files.is_some() && bind_addr.is_none() {
        return Err(BitpartErrorKind::Tls(
            "TLS needs an IP address and port to bind to, not a Unix socket".to_owned(),
        )
        .into());
    }
    let tls_config = tls_files.as_ref().map(|f| f.rustls_config()).transpose()?;

    let debug_logging =
        server.verbose.log_level_filter().as_trace() >= tracing::level_filters::LevelFilter::DEBUG;
    let metrics_registry = metrics::MetricsRegistry::new();
    let _signal_instruments;
    if server.opentelemetry {
        let meter_provider = telemetry_meter_init()?;
        opentelemetry::global::set_meter_provider(meter_provider.clone());
        _signal_instruments = Some(register_signal_metrics(&metrics_registry));
        tracing_subscriber::registry()
            .with(server.verbose.log_level_filter().as_trace())
            .with(
                tracing_subscriber::fmt::layer()
                    .with_filter(filter_fn(move |meta| logged_event(meta, debug_logging))),
            )
            .with(
                tracing_opentelemetry::layer()
                    .with_tracer(telemetry_tracer_init()?)
                    .with_filter(filter_fn(exported_span)),
            )
            .with(MetricsLayer::new(meter_provider))
            .init();
    } else {
        _signal_instruments = None;
        tracing_subscriber::registry()
            .with(server.verbose.log_level_filter().as_trace())
            .with(
                tracing_subscriber::fmt::layer()
                    .with_filter(filter_fn(move |meta| logged_event(meta, debug_logging))),
            )
            .init();
    }

    // Initialize database.
    let pool = bitpart_common::db::build_pool(
        std::path::Path::new(&server.database),
        server.key.clone(),
        bitpart_common::db::DEFAULT_POOL_SIZE,
    )?;
    migrate(&pool)
        .instrument(tracing::info_span!("db.migrate"))
        .await?;

    metrics_registry.set_bots(db::bot::count(&pool).await?);
    if server.opentelemetry {
        tokio::spawn(refresh_user_counts(pool.clone(), metrics_registry.clone()));
    }

    // Start incoming message channels
    let channels = db::channel::list(None, None, &pool).await?;
    let token = CancellationToken::new();
    let tracker = TaskTracker::new();
    let tokens: HashMap<String, CancellationToken> = HashMap::new();
    let mut state = ApiState {
        pool,
        auth: server.auth,
        parent_token: token.clone(),
        tokens: Arc::new(Mutex::new(tokens)),
        tracker: tracker.clone(),
        manager: Arc::new(signal::SignalManager::new()),
        metrics: metrics_registry,
        limits: limits::RateLimits::default(),
    };
    for channel in channels.iter() {
        let res = api::start_channel(&channel.id, &mut state).await?;
        info!("Started channel: {}", res);
    }

    // Run client API
    let app = Router::new()
        .route("/ws", any(socket::handler))
        .route_layer(middleware::from_fn_with_state(state.clone(), authenticate))
        .with_state(state);

    println!("Server is running 🤖");

    if let (Some(files), Some(config)) = (tls_files, tls_config.clone()) {
        tokio::spawn(files.watch(config, tls::RELOAD_INTERVAL, token.clone()));
    }

    {
        let tracker = tracker.clone();
        tokio::spawn(async move {
            tokio::signal::ctrl_c()
                .await
                .expect("Failed to listen for signal");
            tracker.close();
            token.cancel();
        });
    }

    if let (Some(addr), Some(config)) = (bind_addr, tls_config) {
        let handle = axum_server::Handle::new();
        {
            let handle = handle.clone();
            tokio::spawn(async move {
                tracker.wait().await;
                handle.graceful_shutdown(None);
            });
        }
        info!("Serving the API over TLS on {addr}");
        axum_server::bind_rustls(addr, config)
            .handle(handle)
            .serve(app.into_make_service_with_connect_info::<SocketAddr>())
            .await?;
    } else if let Some(addr) = bind_addr {
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .expect("Unable to bind to address");
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move { tracker.wait().await })
        .await?;
    } else {
        let Ok(path) = server.bind.parse::<PathBuf>();
        let _ = tokio::fs::remove_file(&path).await;
        let listener = tokio::net::UnixListener::bind(path).expect("Unable to bind to address");
        axum::serve(listener, app.into_make_service())
            .with_graceful_shutdown(async move { tracker.wait().await })
            .await?;
    };

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::result_large_err)]
    fn opentelemetry_enabled(args: &[&str], env: Option<&str>) -> bool {
        let mut enabled = false;
        figment::Jail::expect_with(|jail| {
            if let Some(value) = env {
                jail.set_env("BITPART_OPENTELEMETRY", value);
            }
            let cli = Cli::try_parse_from(
                ["bitpart", "-a", "a", "-b", "b", "-d", "d", "-k", "k"]
                    .iter()
                    .chain(args),
            )
            .map_err(|e| e.to_string())?;
            let config: Config = Figment::new()
                .merge(FileAdapter::wrap(Env::prefixed("BITPART_")))
                .merge(Serialized::defaults(cli))
                .extract()?;
            enabled = config.opentelemetry;
            Ok(())
        });
        enabled
    }

    #[test]
    fn opentelemetry_from_env_is_not_overridden_by_cli_default() {
        assert!(opentelemetry_enabled(&[], Some("true")));
    }

    #[test]
    fn opentelemetry_from_cli_flag() {
        assert!(opentelemetry_enabled(&["--opentelemetry"], None));
    }

    #[test]
    fn opentelemetry_defaults_off() {
        assert!(!opentelemetry_enabled(&[], None));
    }

    #[test]
    fn signal_library_logs_only_errors_below_debug() {
        let events = |debug_logging: bool| {
            let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let writer = {
                let seen = seen.clone();
                move || Collect(seen.clone())
            };
            let subscriber = tracing_subscriber::registry().with(
                tracing_subscriber::fmt::layer()
                    .with_writer(writer)
                    .with_ansi(false)
                    .with_filter(filter_fn(move |meta| logged_event(meta, debug_logging))),
            );
            tracing::subscriber::with_default(subscriber, || {
                tracing::info!(target: "presage::manager", "presage info");
                tracing::error!(target: "libsignal_service::cipher", "libsignal error");
                tracing::info!("bitpart info");
            });
            let seen = String::from_utf8(seen.lock().unwrap().clone()).unwrap();
            ["presage info", "libsignal error", "bitpart info"]
                .into_iter()
                .filter(|m| seen.contains(m))
                .collect::<Vec<_>>()
        };

        assert_eq!(events(false), vec!["libsignal error", "bitpart info"]);
        assert_eq!(
            events(true),
            vec!["presage info", "libsignal error", "bitpart info"]
        );
    }

    struct Collect(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Collect {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn only_bitpart_spans_are_exported() {
        use tracing_subscriber::layer::Context;

        struct Exported(std::sync::Mutex<Vec<String>>);
        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for &'static Exported {
            fn on_new_span(
                &self,
                attrs: &tracing::span::Attributes<'_>,
                _: &tracing::span::Id,
                _: Context<'_, S>,
            ) {
                self.0
                    .lock()
                    .unwrap()
                    .push(attrs.metadata().name().to_owned());
            }
            fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
                self.0
                    .lock()
                    .unwrap()
                    .push(format!("event {}", event.metadata().target()));
            }
        }
        let exported: &'static Exported = Box::leak(Box::new(Exported(Default::default())));
        let filter = filter_fn(exported_span);

        let subscriber = tracing_subscriber::registry().with(exported.with_filter(filter));
        tracing::subscriber::with_default(subscriber, || {
            let _ours = tracing::info_span!("ours", user = "someone").entered();
            tracing::info!(user = "someone", "an event inside our span");
            let _theirs =
                tracing::info_span!(target: "libsignal_service::cipher", "theirs").entered();
            let _interpreter =
                tracing::info_span!(target: "bitpart_csml::interpreter", "interpreter").entered();
        });

        assert_eq!(
            *exported.0.lock().unwrap(),
            vec!["ours".to_owned(), "interpreter".to_owned()]
        );
    }
}
