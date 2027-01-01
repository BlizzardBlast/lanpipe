use std::collections::HashSet;
use std::fmt;
use std::io;
use std::net::IpAddr;
use std::sync::Arc;

use axum_server::tls_rustls::RustlsConfig;
use rcgen::{CertificateParams, DnType, ExtendedKeyUsagePurpose, KeyPair, KeyUsagePurpose};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use time::{Duration, OffsetDateTime};
use zeroize::Zeroizing;

use crate::cli::SessionConfig;

pub const EPHEMERAL_CERT_VALIDITY: Duration = Duration::hours(24);
pub const EPHEMERAL_CERT_CLOCK_SKEW: Duration = Duration::minutes(5);

pub struct GeneratedCertPem {
    pub cert_pem: Vec<u8>,
    pub key_pem: Zeroizing<Vec<u8>>,
    pub sans: Vec<String>,
    pub not_before: OffsetDateTime,
    pub not_after: OffsetDateTime,
}

impl fmt::Debug for GeneratedCertPem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GeneratedCertPem")
            .field("cert_pem_len", &self.cert_pem.len())
            .field("key_pem", &"<redacted>")
            .field("sans", &self.sans)
            .field("not_before", &self.not_before)
            .field("not_after", &self.not_after)
            .finish()
    }
}

/// Generates an ephemeral self-signed X.509 certificate covering all candidate LAN IPs,
/// loopback addresses, `localhost`, and any active `.local` mDNS hostname (`SEC-6`).
pub fn generate_ephemeral_self_signed_pem(
    candidate_ips: &[IpAddr],
    mdns_host: Option<&str>,
) -> io::Result<GeneratedCertPem> {
    let mut seen = HashSet::new();
    let mut sans = Vec::new();
    let mut push_san = |san: String| {
        let trimmed = san.trim_end_matches('.').to_owned();
        if !trimmed.is_empty() && seen.insert(trimmed.to_ascii_lowercase()) {
            sans.push(trimmed);
        }
    };

    for ip in candidate_ips {
        if !ip.is_unspecified() {
            push_san(ip.to_string());
        }
    }
    push_san("127.0.0.1".to_owned());
    push_san("::1".to_owned());
    push_san("localhost".to_owned());
    if let Some(host) = mdns_host {
        push_san(host.to_owned());
    }

    let mut params = CertificateParams::new(sans.clone())
        .map_err(|err| io::Error::other(format!("failed to build TLS SAN parameters: {err}")))?;
    params
        .distinguished_name
        .push(DnType::CommonName, "lanpipe ephemeral local");
    params.is_ca = rcgen::IsCa::ExplicitNoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];

    let now = OffsetDateTime::now_utc();
    let not_before = now - EPHEMERAL_CERT_CLOCK_SKEW;
    let not_after = now + EPHEMERAL_CERT_VALIDITY;
    params.not_before = not_before;
    params.not_after = not_after;

    let key_pair = KeyPair::generate()
        .map_err(|err| io::Error::other(format!("failed to generate TLS keypair: {err}")))?;
    let cert = params
        .self_signed(&key_pair)
        .map_err(|err| io::Error::other(format!("failed to sign ephemeral TLS cert: {err}")))?;

    Ok(GeneratedCertPem {
        cert_pem: cert.pem().into_bytes(),
        key_pem: Zeroizing::new(key_pair.serialize_pem().into_bytes()),
        sans,
        not_before,
        not_after,
    })
}

/// Builds the shared `RustlsConfig` for both the Workspace and Proxy servers when `--tls`
/// or `--tls-cert` / `--tls-key` is configured (`SEC-6`).
pub async fn build_tls_config(
    config: &SessionConfig,
    candidate_ips: &[IpAddr],
    mdns_host: Option<&str>,
) -> io::Result<Option<RustlsConfig>> {
    if !config.tls {
        return Ok(None);
    }

    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    match (&config.tls_cert, &config.tls_key) {
        (Some(cert_path), Some(key_path)) => {
            let rustls_config = RustlsConfig::from_pem_file(cert_path, key_path)
                .await
                .map_err(|err| {
                    io::Error::new(
                        err.kind(),
                        format!(
                            "failed to load TLS cert/key ({}, {}): {err}",
                            cert_path.display(),
                            key_path.display()
                        ),
                    )
                })?;
            return Ok(Some(rustls_config));
        }
        (Some(_), None) | (None, Some(_)) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "both tls_cert and tls_key must be provided together",
            ));
        }
        (None, None) => {}
    }

    let ips_owned = candidate_ips.to_vec();
    let mdns_owned = mdns_host.map(str::to_owned);
    let generated = tokio::task::spawn_blocking(move || {
        generate_ephemeral_self_signed_pem(&ips_owned, mdns_owned.as_deref())
    })
    .await
    .map_err(|err| io::Error::other(format!("TLS generation task failed: {err}")))??;

    // Parse key directly from `Zeroizing<Vec<u8>>` slice to avoid an un-zeroized heap copy.
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&generated.cert_pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| io::Error::other(format!("failed to parse generated TLS cert: {err}")))?;
    let key = PrivateKeyDer::from_pem_slice(generated.key_pem.as_slice())
        .map_err(|err| io::Error::other(format!("failed to parse generated TLS key: {err}")))?;

    let mut server_config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|err| io::Error::other(format!("failed to set TLS protocol versions: {err}")))?
    .with_no_client_auth()
    .with_single_cert(certs, key)
    .map_err(|err| io::Error::other(format!("failed to build TLS server config: {err}")))?;
    server_config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Some(RustlsConfig::from_config(Arc::new(server_config))))
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use clap::Parser;

    use super::*;
    use crate::cli::Cli;

    #[tokio::test]
    async fn returns_none_when_tls_disabled() {
        let cli = Cli::try_parse_from(["lanpipe"]).unwrap();
        let cfg = cli.resolve_config(true).unwrap();
        assert!(build_tls_config(&cfg, &[], None).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn generates_ephemeral_cert_with_lan_ip_localhost_and_mdns_sans() {
        let lan_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42));
        let generated =
            generate_ephemeral_self_signed_pem(&[lan_ip], Some("lanpipe-a4f2.local.")).unwrap();
        assert!(!format!("{generated:?}").contains("PRIVATE KEY"));
        assert!(generated.sans.contains(&"192.168.1.42".to_owned()));
        assert!(generated.sans.contains(&"127.0.0.1".to_owned()));
        assert!(generated.sans.contains(&"localhost".to_owned()));
        assert!(generated.sans.contains(&"lanpipe-a4f2.local".to_owned()));
        assert_eq!(EPHEMERAL_CERT_VALIDITY, Duration::hours(24));
        assert_eq!(
            generated.not_after - generated.not_before,
            EPHEMERAL_CERT_VALIDITY + EPHEMERAL_CERT_CLOCK_SKEW
        );

        let cli = Cli::try_parse_from(["lanpipe", "--tls"]).unwrap();
        let cfg = cli.resolve_config(true).unwrap();
        let loaded = build_tls_config(&cfg, &[lan_ip], Some("lanpipe-a4f2.local"))
            .await
            .unwrap();
        assert!(loaded.is_some());
    }

    #[tokio::test]
    async fn loads_custom_pem_files_and_rejects_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let cert_path = dir.path().join("cert.pem");
        let key_path = dir.path().join("key.pem");
        let generated = generate_ephemeral_self_signed_pem(&[], None).unwrap();
        std::fs::write(&cert_path, &generated.cert_pem).unwrap();
        std::fs::write(&key_path, generated.key_pem.as_slice()).unwrap();

        let cli = Cli::try_parse_from([
            "lanpipe",
            "--tls-cert",
            cert_path.to_str().unwrap(),
            "--tls-key",
            key_path.to_str().unwrap(),
        ])
        .unwrap();
        let cfg = cli.resolve_config(true).unwrap();
        assert!(build_tls_config(&cfg, &[], None).await.unwrap().is_some());

        let missing_cert = dir.path().join("missing-cert.pem");
        let cli_bad = Cli::try_parse_from([
            "lanpipe",
            "--tls-cert",
            missing_cert.to_str().unwrap(),
            "--tls-key",
            key_path.to_str().unwrap(),
        ])
        .unwrap();
        let cfg_bad = cli_bad.resolve_config(true).unwrap();
        let err = build_tls_config(&cfg_bad, &[], None).await.unwrap_err();
        assert!(err.to_string().contains("failed to load TLS cert/key"));
    }
}
