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

use axum_server::tls_rustls::RustlsConfig;
use bitpart_common::error::{BitpartErrorKind, Result};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio_util::sync::CancellationToken;
use tracing::{error, info};

pub const RELOAD_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq)]
pub struct TlsFiles {
    pub cert: PathBuf,
    pub key: PathBuf,
    pub client_ca: Option<PathBuf>,
}

impl TlsFiles {
    pub fn from_settings(
        cert: Option<&str>,
        key: Option<&str>,
        client_ca: Option<&str>,
    ) -> Result<Option<Self>> {
        match (cert, key) {
            (Some(cert), Some(key)) => Ok(Some(Self {
                cert: cert.into(),
                key: key.into(),
                client_ca: client_ca.map(Into::into),
            })),
            (None, None) if client_ca.is_none() => Ok(None),
            (None, None) => Err(BitpartErrorKind::Tls(
                "tls_client_ca needs tls_cert and tls_key to be set too".to_owned(),
            )
            .into()),
            _ => Err(
                BitpartErrorKind::Tls("tls_cert and tls_key must be set together".to_owned())
                    .into(),
            ),
        }
    }

    fn paths(&self) -> impl Iterator<Item = &Path> {
        [
            Some(self.cert.as_path()),
            Some(self.key.as_path()),
            self.client_ca.as_deref(),
        ]
        .into_iter()
        .flatten()
    }

    fn server_config(&self) -> Result<Arc<rustls::ServerConfig>> {
        Ok(Arc::new(bitpart_common::tls::server_config(
            &self.cert,
            &self.key,
            self.client_ca.as_deref(),
        )?))
    }

    pub fn rustls_config(&self) -> Result<RustlsConfig> {
        Ok(RustlsConfig::from_config(self.server_config()?))
    }

    // modification times follow symlinks, so this also notices the
    // symlink swap Kubernetes does when a mounted secret changes
    fn modified(&self) -> Vec<Option<SystemTime>> {
        self.paths()
            .map(|path| std::fs::metadata(path).and_then(|m| m.modified()).ok())
            .collect()
    }

    pub fn reload(&self, config: &RustlsConfig) -> bool {
        match self.server_config() {
            Ok(server) => {
                config.reload_from_config(server);
                info!("Reloaded TLS certificates");
                true
            }
            Err(e) => {
                error!("Keeping the current TLS certificates: {e}");
                false
            }
        }
    }

    pub async fn watch(self, config: RustlsConfig, interval: Duration, token: CancellationToken) {
        let mut seen = self.modified();
        let mut tick = tokio::time::interval(interval);
        tick.tick().await;
        #[cfg(unix)]
        let mut hangup =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();

        loop {
            #[cfg(unix)]
            let hup = async {
                match hangup.as_mut() {
                    Some(signal) => signal.recv().await,
                    None => std::future::pending().await,
                }
            };
            #[cfg(not(unix))]
            let hup = std::future::pending::<Option<()>>();

            tokio::select! {
                _ = token.cancelled() => return,
                _ = hup => {
                    seen = self.modified();
                    self.reload(&config);
                }
                _ = tick.tick() => {
                    let now = self.modified();
                    if now != seen {
                        seen = now;
                        self.reload(&config);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        extract::ws::{Message, WebSocketUpgrade},
        routing::any,
    };
    use futures::StreamExt;
    use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
    use std::net::SocketAddr;
    use tokio_tungstenite::Connector;

    struct Ca {
        cert: rcgen::Certificate,
        key: KeyPair,
    }

    impl Ca {
        fn new() -> Self {
            let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
            params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
            let key = KeyPair::generate().unwrap();
            let cert = params.self_signed(&key).unwrap();
            Self { cert, key }
        }

        fn issue(&self, name: &str) -> (String, String) {
            let key = KeyPair::generate().unwrap();
            let cert = CertificateParams::new(vec![name.to_owned()])
                .unwrap()
                .signed_by(&key, &self.cert, &self.key)
                .unwrap();
            (cert.pem(), key.serialize_pem())
        }
    }

    fn write(dir: &Path, name: &str, contents: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, contents).unwrap();
        path
    }

    async fn serve(config: RustlsConfig) -> SocketAddr {
        let app = Router::new().route(
            "/ws",
            any(|ws: WebSocketUpgrade| async {
                ws.on_upgrade(|mut socket| async move {
                    let _ = socket.send(Message::Text("hello".into())).await;
                })
            }),
        );
        let handle = axum_server::Handle::new();
        let server =
            axum_server::bind_rustls("127.0.0.1:0".parse().unwrap(), config).handle(handle.clone());
        tokio::spawn(server.serve(app.into_make_service()));
        handle.listening().await.unwrap()
    }

    async fn greet(
        addr: SocketAddr,
        ca: &Path,
        identity: Option<(&Path, &Path)>,
    ) -> std::result::Result<String, String> {
        let roots = bitpart_common::tls::load_roots(ca).unwrap();
        let client = bitpart_common::tls::client_config(roots, identity).unwrap();
        let url = format!("wss://localhost:{}/ws", addr.port());
        let (mut socket, _) = tokio_tungstenite::connect_async_tls_with_config(
            url,
            None,
            false,
            Some(Connector::Rustls(Arc::new(client))),
        )
        .await
        .map_err(|e| e.to_string())?;
        match socket.next().await {
            Some(Ok(message)) => Ok(message.into_text().unwrap().to_string()),
            other => Err(format!("{other:?}")),
        }
    }

    #[tokio::test]
    async fn serves_websockets_over_tls() {
        let dir = tempfile::tempdir().unwrap();
        let ca = Ca::new();
        let (cert, key) = ca.issue("localhost");
        let files = TlsFiles {
            cert: write(dir.path(), "cert.pem", &cert),
            key: write(dir.path(), "key.pem", &key),
            client_ca: None,
        };
        let ca_pem = write(dir.path(), "ca.pem", &ca.cert.pem());
        let other_ca = write(dir.path(), "other.pem", &Ca::new().cert.pem());

        let addr = serve(files.rustls_config().unwrap()).await;

        assert_eq!(greet(addr, &ca_pem, None).await.unwrap(), "hello");
        assert!(greet(addr, &other_ca, None).await.is_err());
    }

    #[tokio::test]
    async fn requires_a_trusted_client_certificate_for_mtls() {
        let dir = tempfile::tempdir().unwrap();
        let server_ca = Ca::new();
        let client_ca = Ca::new();
        let (cert, key) = server_ca.issue("localhost");
        let files = TlsFiles {
            cert: write(dir.path(), "cert.pem", &cert),
            key: write(dir.path(), "key.pem", &key),
            client_ca: Some(write(dir.path(), "client-ca.pem", &client_ca.cert.pem())),
        };
        let ca_pem = write(dir.path(), "ca.pem", &server_ca.cert.pem());
        let (good_cert, good_key) = client_ca.issue("dashboard");
        let good = (
            write(dir.path(), "good.pem", &good_cert),
            write(dir.path(), "good-key.pem", &good_key),
        );
        let (bad_cert, bad_key) = Ca::new().issue("dashboard");
        let bad = (
            write(dir.path(), "bad.pem", &bad_cert),
            write(dir.path(), "bad-key.pem", &bad_key),
        );

        let addr = serve(files.rustls_config().unwrap()).await;

        assert!(greet(addr, &ca_pem, None).await.is_err());
        assert!(greet(addr, &ca_pem, Some((&bad.0, &bad.1))).await.is_err());
        assert_eq!(
            greet(addr, &ca_pem, Some((&good.0, &good.1)))
                .await
                .unwrap(),
            "hello"
        );
    }

    #[tokio::test]
    async fn picks_up_changed_certificates_and_keeps_old_ones_on_errors() {
        let dir = tempfile::tempdir().unwrap();
        let (old_ca, new_ca) = (Ca::new(), Ca::new());
        let (cert, key) = old_ca.issue("localhost");
        let files = TlsFiles {
            cert: write(dir.path(), "cert.pem", &cert),
            key: write(dir.path(), "key.pem", &key),
            client_ca: None,
        };
        let old_pem = write(dir.path(), "old.pem", &old_ca.cert.pem());
        let new_pem = write(dir.path(), "new.pem", &new_ca.cert.pem());
        let config = files.rustls_config().unwrap();
        let addr = serve(config.clone()).await;
        let token = CancellationToken::new();
        tokio::spawn(
            files
                .clone()
                .watch(config.clone(), Duration::from_millis(20), token.clone()),
        );

        write(dir.path(), "cert.pem", "not a certificate");
        assert!(!files.reload(&config));
        assert_eq!(greet(addr, &old_pem, None).await.unwrap(), "hello");

        tokio::time::sleep(Duration::from_millis(20)).await;
        let (cert, key) = new_ca.issue("localhost");
        write(dir.path(), "key.pem", &key);
        write(dir.path(), "cert.pem", &cert);

        let mut swapped = false;
        for _ in 0..100 {
            if greet(addr, &new_pem, None).await.is_ok() {
                swapped = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        token.cancel();
        assert!(swapped, "the watcher never loaded the new certificate");
        assert!(greet(addr, &old_pem, None).await.is_err());
    }

    #[test]
    fn settings_must_come_together() {
        assert_eq!(TlsFiles::from_settings(None, None, None).unwrap(), None);
        assert_eq!(
            TlsFiles::from_settings(Some("c.pem"), Some("k.pem"), Some("ca.pem")).unwrap(),
            Some(TlsFiles {
                cert: "c.pem".into(),
                key: "k.pem".into(),
                client_ca: Some("ca.pem".into()),
            })
        );
        assert!(TlsFiles::from_settings(Some("c.pem"), None, None).is_err());
        assert!(TlsFiles::from_settings(None, Some("k.pem"), None).is_err());
        assert!(TlsFiles::from_settings(None, None, Some("ca.pem")).is_err());
    }
}
