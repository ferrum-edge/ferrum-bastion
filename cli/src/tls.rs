//! Generated TLS material (admin API, CP/DP gRPC): a private CA plus one server certificate.
//! The key material goes only into a Kubernetes Secret; it is never written to `rendered/`.

use crate::error::{BastionError, Result};
use crate::redact::SecretValue;
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair, KeyUsagePurpose,
};

/// PEM-encoded CA certificate, server certificate and server private key.
#[derive(Debug, Clone)]
pub struct GeneratedTls {
    pub ca_pem: String,
    pub cert_pem: String,
    pub key_pem: SecretValue,
}

fn err(e: impl std::fmt::Display) -> BastionError {
    BastionError::failure("BST-6201", format!("TLS generation failed: {e}"))
}

/// DNS names of an in-cluster Service plus loopback (render contract 3.4).
pub fn service_sans(service: &str, namespace: &str) -> Vec<String> {
    vec![
        service.to_string(),
        format!("{service}.{namespace}"),
        format!("{service}.{namespace}.svc"),
        format!("{service}.{namespace}.svc.cluster.local"),
        "localhost".to_string(),
        "127.0.0.1".to_string(),
    ]
}

/// Generate a CA ("<common name> CA") and a server certificate for `sans`, valid until
/// 2036 (Bastion re-issues on demand; rotation is a documented manual step).
pub fn generate(common_name: &str, sans: &[String]) -> Result<GeneratedTls> {
    let ca_key = KeyPair::generate().map_err(err)?;
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).map_err(err)?;
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    ca_params
        .distinguished_name
        .push(DnType::CommonName, format!("{common_name} CA"));
    ca_params
        .distinguished_name
        .push(DnType::OrganizationName, "Ferrum Bastion");
    ca_params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    ca_params.not_before = rcgen::date_time_ymd(2025, 1, 1);
    ca_params.not_after = rcgen::date_time_ymd(2036, 1, 1);
    let issuer = CertifiedIssuer::self_signed(ca_params, ca_key).map_err(err)?;

    let key = KeyPair::generate().map_err(err)?;
    let mut params = CertificateParams::new(sans.to_vec()).map_err(err)?;
    params
        .distinguished_name
        .push(DnType::CommonName, common_name);
    params.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyEncipherment,
    ];
    params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    params.not_before = rcgen::date_time_ymd(2025, 1, 1);
    params.not_after = rcgen::date_time_ymd(2036, 1, 1);
    // RFC 5280 4.2.1.1: the leaf names its issuer's key. OpenSSL's X509_V_FLAG_X509_STRICT, which
    // Python 3.13+ enables in `ssl.create_default_context()`, rejects a leaf without it (error 85).
    params.use_authority_key_identifier_extension = true;
    let cert = params.signed_by(&key, &issuer).map_err(err)?;
    Ok(GeneratedTls {
        ca_pem: issuer.pem(),
        cert_pem: cert.pem(),
        key_pem: SecretValue::new(key.serialize_pem()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_ca_and_server_cert_with_sans() {
        let sans = service_sans("ferrum-edge-ferrum-gateway-admin", "ferrum");
        assert_eq!(sans.len(), 6);
        assert!(
            sans.contains(&"ferrum-edge-ferrum-gateway-admin.ferrum.svc.cluster.local".to_string())
        );
        let t = generate("ferrum-edge-admin", &sans).unwrap();
        assert!(t.ca_pem.starts_with("-----BEGIN CERTIFICATE-----"));
        assert!(t.cert_pem.starts_with("-----BEGIN CERTIFICATE-----"));
        assert!(t.key_pem.expose().contains("PRIVATE KEY"));
        assert_ne!(t.ca_pem, t.cert_pem);
        assert_eq!(format!("{:?}", t.key_pem), crate::redact::REDACTED);
    }

    fn der(pem: &str) -> Vec<u8> {
        use base64::Engine as _;
        let body: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
        base64::engine::general_purpose::STANDARD
            .decode(body)
            .unwrap()
    }

    /// Value bytes of the DER element starting at `d[0]` (short or long definite length).
    fn value(d: &[u8]) -> &[u8] {
        let (len, hdr) = if d[1] < 0x80 {
            (usize::from(d[1]), 2)
        } else {
            let n = usize::from(d[1] & 0x7f);
            let len = d[2..2 + n]
                .iter()
                .fold(0usize, |a, b| (a << 8) | usize::from(*b));
            (len, 2 + n)
        };
        &d[hdr..hdr + len]
    }

    /// `extnValue` of the extension with the given id-ce arc (2.5.29.<arc>), with its
    /// `critical` flag, found by its OID encoding.
    fn extension(cert: &[u8], arc: u8) -> Option<(bool, Vec<u8>)> {
        let oid = [0x06, 0x03, 0x55, 0x1d, arc];
        let at = cert.windows(oid.len()).position(|w| w == oid)? + oid.len();
        let (critical, rest) = if cert[at] == 0x01 {
            (value(&cert[at..]) == [0xff], &cert[at + 3..])
        } else {
            (false, &cert[at..])
        };
        assert_eq!(rest[0], 0x04, "extnValue is an OCTET STRING");
        Some((critical, value(rest).to_vec()))
    }

    /// Regression for issue #14: the extensions OpenSSL's strict mode (Python 3.13+ default
    /// contexts) requires. The CA has a critical basicConstraints and a subject key identifier;
    /// the leaf has a non-critical authority key identifier naming that key.
    #[test]
    fn certificates_satisfy_x509_strict() {
        let t = generate("strict", &service_sans("gateway-admin", "demo")).unwrap();
        let (ca, leaf) = (der(&t.ca_pem), der(&t.cert_pem));
        let (bc_critical, _) = extension(&ca, 0x13).unwrap();
        assert!(bc_critical, "CA basicConstraints must be critical");
        let (_, ski) = extension(&ca, 0x0e).unwrap();
        assert_eq!(ski[0], 0x04);
        let ca_key_id = value(&ski).to_vec();
        let (aki_critical, aki) =
            extension(&leaf, 0x23).expect("leaf carries an authority key identifier");
        assert!(!aki_critical, "AKI must not be critical (RFC 5280 4.2.1.1)");
        // AuthorityKeyIdentifier ::= SEQUENCE { keyIdentifier [0] IMPLICIT KeyIdentifier, ... }
        assert_eq!(aki[0], 0x30);
        let seq = value(&aki);
        assert_eq!(seq[0], 0x80);
        assert_eq!(value(seq), ca_key_id.as_slice());
    }

    /// The same check through OpenSSL itself (`-x509_strict` is the flag Python 3.13+ sets).
    /// Skipped unless `openssl` is OpenSSL 3 or later: LibreSSL (macOS `/usr/bin/openssl`) lacks
    /// `-verify_hostname`, and neither it nor OpenSSL 1.1 checks the AKI in strict mode.
    #[test]
    fn openssl_strict_verify_accepts_generated_pair() {
        let Ok(v) = std::process::Command::new("openssl")
            .arg("version")
            .output()
        else {
            eprintln!("skip: openssl not installed");
            return;
        };
        let version = String::from_utf8_lossy(&v.stdout);
        let major = version
            .strip_prefix("OpenSSL ")
            .and_then(|r| r.split('.').next())
            .and_then(|m| m.parse::<u32>().ok());
        if !v.status.success() || major.is_none_or(|m| m < 3) {
            eprintln!("skip: needs OpenSSL 3 or later, found {}", version.trim());
            return;
        }
        let t = generate("strict", &service_sans("gateway-admin", "demo")).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let ca = dir.path().join("ca.crt");
        let leaf = dir.path().join("server.crt");
        std::fs::write(&ca, &t.ca_pem).unwrap();
        std::fs::write(&leaf, &t.cert_pem).unwrap();
        for strict in [false, true] {
            let mut cmd = std::process::Command::new("openssl");
            cmd.arg("verify").arg("-CAfile").arg(&ca);
            if strict {
                cmd.arg("-x509_strict");
            }
            cmd.args([
                "-purpose",
                "sslserver",
                "-verify_hostname",
                "gateway-admin.demo.svc",
            ]);
            let out = cmd.arg(&leaf).output().unwrap();
            assert!(
                out.status.success(),
                "openssl verify (strict={strict}) rejected the pair: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}
