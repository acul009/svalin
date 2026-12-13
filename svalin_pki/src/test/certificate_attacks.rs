#[test]
fn malformed_issuer_is_rejected_without_panicking() {
    use crate::{Credential, KeyPair, UnverifiedCertificate};
    let root = Credential::generate_root().unwrap();
    let cert = root
        .create_agent_certificate_for_key(&KeyPair::generate().export_public_key())
        .unwrap();
    let mut der = cert.as_der().to_vec();
    let issuer = root.certificate().spki_hash().to_string();
    let offset = der
        .windows(issuer.len())
        .position(|w| w == issuer.as_bytes())
        .unwrap();
    der[offset..offset + 4].copy_from_slice("a€".as_bytes());
    let result = std::panic::catch_unwind(|| UnverifiedCertificate::from_der(der));
    assert!(result.is_ok(), "untrusted certificate input must not panic");
    assert!(
        matches!(
            result.unwrap(),
            Err(crate::CertificateParseError::InvalidIssuer(_))
        ),
        "malformed issuer must be rejected"
    );
}

#[test]
fn rejects_trailing_data_and_tampered_signature() {
    use crate::{Credential, KeyPair, UnverifiedCertificate, get_current_timestamp};
    let root = Credential::generate_root().unwrap();
    let cert = root
        .create_agent_certificate_for_key(&KeyPair::generate().export_public_key())
        .unwrap();
    let mut der = cert.as_der().to_vec();
    der.push(0);
    assert!(UnverifiedCertificate::from_der(der.clone()).is_err());
    der.pop();
    *der.last_mut().unwrap() ^= 1;
    let tampered = UnverifiedCertificate::from_der(der).unwrap();
    assert!(matches!(
        tampered.verify_signature(root.certificate(), get_current_timestamp()),
        Err(crate::SignatureVerificationError::InvalidSignature)
    ));
}

#[test]
fn rustls_accepts_temporary_and_issued_credentials() {
    let root = crate::Credential::generate_root().unwrap();
    let key = crate::KeyPair::generate();
    let cert = root
        .create_server_certificate_for_key(&key.export_public_key())
        .unwrap();
    let server = key.upgrade(cert.to_unverified()).unwrap();
    for credential in [crate::Credential::generate_temporary().unwrap(), server] {
        rustls::sign::CertifiedKey::from_der(
            vec![credential.certificate().as_der().to_vec().into()],
            credential.keypair().rustls_private_key(),
            &rustls::crypto::aws_lc_rs::default_provider(),
        )
        .unwrap()
        .keys_match()
        .unwrap();
    }
}
