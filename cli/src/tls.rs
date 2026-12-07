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
}
