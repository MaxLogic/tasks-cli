//! Read-only client diagnostics. A connection-only probe separates network
//! stages. Only the normal, independently verified client sends HTTP.
use super::{
    client::{parse_reply, transport_error, RemoteClient},
    config::{self, Profile},
    https,
    pending::PendingStore,
    signing::PROTOCOL_VERSION,
};
use crate::{cli::OutputFormat, output::write_stdout, AppError};
use hyper_util::client::legacy::connect::HttpConnector;
use rustls::pki_types::{pem::PemObject, CertificateDer, ServerName};
use serde_json::{json, Value};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::timeout_at,
};
use tower::ServiceExt;

#[derive(Default)]
struct Report {
    timings: Vec<(&'static str, f64)>,
    pending: Option<usize>,
    protocol: Option<u64>,
}

type Check<T> = Result<T, &'static str>;

impl Report {
    fn record(&mut self, stage: &'static str, start: Instant) {
        self.timings
            .push((stage, start.elapsed().as_micros() as f64 / 1000.0));
    }

    fn measure<T>(&mut self, stage: &'static str, run: impl FnOnce() -> Check<T>) -> Check<T> {
        let start = Instant::now();
        let result = run();
        self.record(stage, start);
        result
    }

    fn check(&mut self, root: &Path) -> Check<()> {
        self.pending = Some(self.measure("pending", || {
            PendingStore::count_existing(root).map_err(|_| "pending")
        })?);
        let profile = self.measure("profile", || config::load(root).map_err(|_| "profile"))?;
        let client = self.measure("credential", || {
            RemoteClient::new(&profile).map_err(|e| match e.code() {
                "remote_credential" => "credential",
                _ => "trust",
            })
        })?;
        self.probe(&profile)?;
        let reply = self.measure("info", || {
            let response = client
                .http
                .send(http::Method::GET, "/v1/info", b"", None)
                .map_err(|error| info_error(transport_error(error)))?;
            // An offline upstream often leaves the HTTPS gateway serving
            // empty or HTML errors. Keep the status until parsing succeeds.
            let status = response.status;
            parse_reply(response).map_err(|error| {
                if !matches!(status, 200 | 426) && error.code() == "remote_protocol" {
                    "info"
                } else {
                    info_error(error)
                }
            })
        })?;
        let server_id = reply["server_id"].as_str().ok_or("protocol")?;
        if server_id != client.server_id.to_string() {
            return Err("identity");
        }
        if !reply["ready"].as_bool().ok_or("protocol")? {
            return Err("readiness");
        }
        self.protocol = reply["protocol_version"].as_u64();
        client.validate_info(&reply).map_err(info_error)
    }

    async fn lookup(
        &mut self,
        address: impl tokio::net::ToSocketAddrs,
        deadline: tokio::time::Instant,
    ) -> Check<Vec<std::net::SocketAddr>> {
        let start = Instant::now();
        let resolved = timeout_at(deadline, tokio::net::lookup_host(address)).await;
        self.record("dns", start);
        let addrs: Vec<_> = resolved.map_err(|_| "dns")?.map_err(|_| "dns")?.collect();
        if addrs.is_empty() {
            return Err("dns");
        }
        Ok(addrs)
    }

    fn probe(&mut self, profile: &Profile) -> Check<()> {
        let Profile::Remote {
            server_url,
            connect_timeout_seconds,
            private_ca,
            ..
        } = profile;
        let origin = https::validate_origin(server_url).map_err(|_| "profile")?;
        let host = origin
            .host_str()
            .ok_or("profile")?
            .trim_matches(['[', ']'])
            .to_owned();
        let port = origin.port_or_known_default().ok_or("profile")?;
        let name = ServerName::try_from(host.clone()).map_err(|_| "tls")?;
        let config = self.measure("trust", || {
            tls_config(private_ca.as_deref()).map_err(|_| "trust")
        })?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| "connect")?;
        let timeout = Duration::from_secs(*connect_timeout_seconds);
        let deadline = tokio::time::Instant::now() + timeout;
        let result = runtime.block_on(async {
            let addrs = self.lookup((host.as_str(), port), deadline).await?;

            // Use the same connector as reqwest. In particular, a stalled
            // IPv6 route must not consume the entire budget before IPv4.
            let resolver = tower::service_fn(move |_| {
                std::future::ready(Ok::<_, std::io::Error>(addrs.clone().into_iter()))
            });
            let mut connector = HttpConnector::new_with_resolver(resolver);
            connector.set_connect_timeout(Some(timeout));
            connector.enforce_http(false);
            connector.set_nodelay(true);
            let uri = origin
                .as_str()
                .parse::<http::Uri>()
                .map_err(|_| "profile")?;
            let start = Instant::now();
            let connected = timeout_at(deadline, connector.oneshot(uri)).await;
            self.record("connect", start);
            let socket = connected
                .map_err(|_| "connect")?
                .map_err(|_| "connect")?
                .into_inner();
            let tls = tokio_rustls::TlsConnector::from(Arc::new(config));
            let start = Instant::now();
            let handshake = timeout_at(deadline, tls.connect(name, socket)).await;
            self.record("tls", start);
            let probe = handshake.map_err(|_| "tls")?.map_err(|_| "tls")?;
            finish_probe(probe, deadline).await;
            Ok(())
        });
        // A timed-out OS hostname lookup cannot be interrupted. It has no
        // access to the profile or signing key and cannot initiate HTTP.
        runtime.shutdown_background();
        result
    }

    fn data(&self, verified: bool) -> Value {
        let timings: serde_json::Map<_, _> = self
            .timings
            .iter()
            .map(|(k, v)| (k.to_string(), json!(v)))
            .collect();
        json!({"command":"remote_doctor","timings_ms":timings,
            "pending_count":self.pending,"client_protocol":PROTOCOL_VERSION,
            "server_protocol":self.protocol,"identity_verified":verified})
    }

    fn text(&self) -> String {
        let mut lines = Vec::new();
        if let Some(server) = self.protocol {
            lines.push(format!(
                "Client protocol {PROTOCOL_VERSION}, server protocol {server}"
            ));
        }
        if let Some(n) = self.pending {
            lines.push(format!("Pending requests {n}"));
            if n > 0 {
                lines.push("Check tasks remote pending before another write.".into());
            }
        }
        for (stage, ms) in &self.timings {
            let label = match *stage {
                "pending" => "Pending check",
                "profile" => "Profile",
                "credential" => "Key and client setup",
                "trust" => "Probe certificate setup",
                "dns" => "DNS lookup",
                "connect" => "TCP connect",
                "tls" => "TLS handshake",
                "info" => "Signed server check (new connection)",
                _ => "Total",
            };
            lines.push(format!("{label} {ms:.2} ms"));
        }
        lines.join("\n")
    }
}

// Dropping the socket while a proxy sends TLS 1.3 tickets can reset
// the connection on Windows. Send close_notify and allow the peer to
// finish. No application data is expected. Cleanup is best effort and
// must not turn a verified handshake into a failed diagnosis.
async fn finish_probe(
    mut probe: impl AsyncRead + AsyncWrite + Unpin,
    deadline: tokio::time::Instant,
) {
    let close = async {
        probe.shutdown().await?;
        probe.read(&mut [0]).await
    };
    let grace = tokio::time::Instant::now() + Duration::from_millis(250);
    let _ = timeout_at(deadline.min(grace), close).await;
}

fn tls_config(ca: Option<&Path>) -> Result<rustls::ClientConfig, ()> {
    let mut store = rustls::RootCertStore::empty();
    for cert in webpki_root_certs::TLS_SERVER_ROOT_CERTS {
        store.add(cert.clone()).map_err(|_| ())?;
    }
    if let Some(path) = ca {
        let pem = https::private_ca_pem(path).map_err(|_| ())?;
        for cert in CertificateDer::pem_slice_iter(&pem) {
            store.add(cert.map_err(|_| ())?).map_err(|_| ())?;
        }
    }
    Ok(rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|_| ())?
    .with_root_certificates(store)
    .with_no_client_auth())
}

// Never copy a gateway-provided message, URL or untrusted code to output.
fn info_error(error: AppError) -> &'static str {
    match error {
        AppError::RemoteReply { payload, .. } => match payload["error"]["code"].as_str() {
            Some("authentication")
                if payload["error"]["message"]
                    == "authentication failed: request is addressed to another server" =>
            {
                "identity"
            }
            Some("authentication" | "clock_window") => "authentication",
            _ => "info",
        },
        AppError::ClientUpgradeRequired(_)
        | AppError::ServerUpgradeRequired(_)
        | AppError::Remote {
            code: "remote_protocol",
            ..
        } => "protocol",
        AppError::Remote {
            code: "remote_redirect",
            ..
        } => "redirect",
        AppError::Remote {
            code: "remote_signature",
            ..
        } => "authentication",
        _ => "info",
    }
}

fn guidance(stage: &str) -> &'static str {
    match stage {
        "pending" => "Check permissions and names in the private pending directory. Preserve all recovery files.",
        "profile" => "Check the selected data root and client.toml. See tasks remote configure --help.",
        "credential" => "Check the installed signing key and its owner-only permissions. Preserve the original key.",
        "trust" => "Check the configured private CA file and HTTPS client configuration.",
        "dns" => "Check the configured hostname, DNS resolver and network connection.",
        "connect" => "Check the configured HTTPS port, network route and server availability.",
        "tls" => "Check hostname, certificate trust, expiry and UTC clock. Keep TLS verification enabled.",
        "authentication" => "Check the UTC clock and confirm this installation's registration with the operator.",
        "identity" => "Confirm the server UUID and HTTPS origin with the operator before sending any writes.",
        "readiness" => "The server is not ready. Check service health with the operator.",
        "protocol" => "Check the server response and compatible client and server protocol versions.",
        "redirect" => "Redirect refused. Confirm the final HTTPS origin with the operator.",
        _ => "Check the signed info route, gateway and server availability. No task operation was sent.",
    }
}

pub(super) fn run(root: &Path, format: OutputFormat) -> Result<(), AppError> {
    let start = Instant::now();
    let mut report = Report::default();
    let outcome = report.check(root);
    report.record("total", start);
    if let Err(stage) = outcome {
        let advice = guidance(stage);
        return Err(AppError::RemoteReply {
            message: format!(
                "Remote check failed at {stage}. {advice}\n{}",
                report.text()
            ),
            payload: json!({"schema_version":1,"data":report.data(false),
                "error":{"code":"remote_doctor","stage":stage,"message":advice}}),
            exit_code: 5,
        });
    }
    write_stdout(match format {
        OutputFormat::Json => format!("{}\n", json!({"schema_version":1,"data":report.data(true)})),
        OutputFormat::Text => format!(
            "Server identity and enrollment verified.\n{}\n",
            report.text()
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn probe_cleanup_does_not_wait_the_full_connect_timeout_for_a_silent_peer() {
        let (probe, _silent_peer) = tokio::io::duplex(1);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        tokio::time::timeout(Duration::from_secs(3), finish_probe(probe, deadline))
            .await
            .expect("a peer that never replies to shutdown must not stall doctor");
    }

    #[tokio::test]
    async fn empty_or_failed_lookup_reports_dns_without_querying_an_external_resolver() {
        let mut report = Report::default();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let empty: &[std::net::SocketAddr] = &[];
        assert_eq!(report.lookup(empty, deadline).await, Err("dns"));
        assert_eq!(report.lookup("missing-port", deadline).await, Err("dns"));
        assert_eq!(report.timings.len(), 2);
        assert!(report.timings.iter().all(|(name, _)| *name == "dns"));
    }
}
