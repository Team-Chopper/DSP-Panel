//! Server connect: a local port that forwards each connection to the DSP
//! Panel server, over TLS when it uses HTTPS. The window loads the panel from
//! http://127.0.0.1 (a secure context, so the RTA microphone works), and the
//! bytes pass unchanged, so the server's same-origin check sees the same
//! Origin and Host.

use std::sync::Arc;
use std::time::Duration;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;

/// Preferred local port: the panel keeps its settings (theme, …) per origin.
const BRIDGE_PORT: u16 = 18445;

#[derive(Debug, PartialEq)]
pub struct Target {
    pub tls: bool,
    pub host: String,
    pub port: u16,
}

impl Target {
    /// `https://host:port`, `http://host:port` or `host:port` (HTTPS).
    pub fn parse(input: &str) -> Result<Target, String> {
        let input = input.trim();
        let wrong = || format!("Not a server address: {input}");
        let (tls, rest) = match input.split_once("://") {
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("https") => (true, rest),
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("http") => (false, rest),
            Some(_) => return Err(wrong()),
            None => (true, input),
        };
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) if !port.contains(']') => (host, port.parse().map_err(|_| wrong())?),
            _ => (authority, if tls { 443 } else { 80 }),
        };
        let host = host.trim_start_matches('[').trim_end_matches(']');
        if host.is_empty() {
            return Err(wrong());
        }
        Ok(Target { tls, host: host.to_string(), port })
    }
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// Listen locally and forward to `target`; returns the local port. One
/// connection is made first, so a wrong address is reported right away.
pub async fn start(target: Target) -> Result<u16, String> {
    let tls = target.tls.then(connector);
    drop(open(&target, tls.as_ref()).await?);
    let listener = match TcpListener::bind(("127.0.0.1", BRIDGE_PORT)).await {
        Ok(listener) => listener,
        // Another window of the app uses it.
        Err(_) => TcpListener::bind(("127.0.0.1", 0)).await.map_err(|e| e.to_string())?,
    };
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let target = Arc::new(target);
    tokio::spawn(async move {
        while let Ok((mut local, _)) = listener.accept().await {
            let (target, tls) = (target.clone(), tls.clone());
            tokio::spawn(async move {
                let _ = local.set_nodelay(true);
                if let Ok(mut remote) = open(&target, tls.as_ref()).await {
                    let _ = tokio::io::copy_bidirectional(&mut local, &mut remote).await;
                }
            });
        }
    });
    Ok(port)
}

async fn open(target: &Target, tls: Option<&TlsConnector>) -> Result<Box<dyn Stream>, String> {
    let address = format!("{}:{}", target.host, target.port);
    let tcp = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect((target.host.as_str(), target.port)))
        .await
        .map_err(|_| format!("{address} does not answer"))?
        .map_err(|e| format!("{address}: {e}"))?;
    let _ = tcp.set_nodelay(true);
    let Some(tls) = tls else { return Ok(Box::new(tcp)) };
    let name = ServerName::try_from(target.host.clone()).map_err(|e| format!("{address}: {e}"))?;
    let stream = tokio::time::timeout(Duration::from_secs(5), tls.connect(name, tcp))
        .await
        .map_err(|_| format!("{address}: no HTTPS answer (use http:// for a server without HTTPS)"))?
        .map_err(|e| format!("{address}: {e} (use http:// for a server without HTTPS)"))?;
    Ok(Box::new(stream))
}

fn connector() -> TlsConnector {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .expect("ring supports the default TLS versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyCertificate(provider)))
        .with_no_client_auth();
    TlsConnector::from(Arc::new(config))
}

/// Accepts the server's self-signed certificate like a browser after "accept
/// the risk"; the signatures of the handshake are still checked.
/// shortcut: no pinning of the certificate (anyone on the LAN controls the panel anyway, there is no login);
/// pin the first certificate per server if the panel ever gets a login again.
#[derive(Debug)]
struct AnyCertificate(Arc<CryptoProvider>);

impl ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(tls: bool, host: &str, port: u16) -> Result<Target, String> {
        Ok(Target { tls, host: host.into(), port })
    }

    #[test]
    fn parses_addresses() {
        assert_eq!(Target::parse("https://10.0.0.5:8444/"), target(true, "10.0.0.5", 8444));
        assert_eq!(Target::parse(" 10.0.0.5:8444 "), target(true, "10.0.0.5", 8444));
        assert_eq!(Target::parse("HTTP://localhost:8090/#x"), target(false, "localhost", 8090));
        assert_eq!(Target::parse("https://panel.local"), target(true, "panel.local", 443));
        assert_eq!(Target::parse("http://[::1]:8090"), target(false, "::1", 8090));
        assert_eq!(Target::parse("[fe80::1]"), target(true, "fe80::1", 443));
        assert!(Target::parse("ftp://x").is_err());
        assert!(Target::parse("host:port").is_err());
        assert!(Target::parse("").is_err());
    }
}
