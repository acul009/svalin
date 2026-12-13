use std::{fmt::Debug, sync::Arc};

use anyhow::Result;

use crate::{
    Certificate, CertificateParseError, EncryptError, KeyPair,
    certificate::{CertificateType, UnverifiedCertificate},
    encrypt::{EncryptedObject, EncryptionKey},
    get_certificate_timestamp,
    keypair::{DecodeKeypairError, ExportedPublicKey, SavedKeypair},
};
use serde::{Deserialize, Serialize};
use x509_cert::{
    SubjectPublicKeyInfo, TbsCertificate,
    builder::{self, Builder, CertificateBuilder, profile::BuilderProfile},
    der::{self, Decode, Encode, asn1::OctetString},
    ext::{
        Extension, ToExtension,
        pkix::{
            AuthorityKeyIdentifier, BasicConstraints, KeyUsage, KeyUsages, SubjectKeyIdentifier,
        },
    },
    name::Name,
    serial_number::SerialNumber,
    spki::SubjectPublicKeyInfoRef,
    time::{Time, Validity},
};

#[derive(Debug)]
struct CredentialData {
    keypair: KeyPair,
    certificate: Certificate,
}

#[derive(Clone)]
pub struct Credential {
    data: Arc<CredentialData>,
}

impl Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PermCredentials")
            .field("certificate", &self.data.certificate)
            .finish()
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct EncryptedCredential {
    encrypted_keypair: EncryptedObject<SavedKeypair>,
    certificate: UnverifiedCertificate,
}

impl EncryptedCredential {
    pub fn decrypt(
        self,
        encryption_key: &EncryptionKey,
    ) -> Result<Credential, DecodeCredentialsError> {
        // tracing::trace!("decrypting credentials with password");

        let decrypted_keypair = KeyPair::decrypt(self.encrypted_keypair, encryption_key)?;

        // tracing::trace!("credentials decrypted");

        Credential::new(decrypted_keypair, self.certificate)
            .map_err(DecodeCredentialsError::CreateCredentialsError)
    }

    pub fn certificate(&self) -> &UnverifiedCertificate {
        &self.certificate
    }

    pub fn take_certificate(self) -> UnverifiedCertificate {
        self.certificate
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CreateCredentialsError {
    #[error("error creating certificate: {0}")]
    CreateCertificateError(#[from] CreateCertificateError),
    #[error("the given certificates spki hash does not match the keypair")]
    KeyMismatch,
}

#[derive(Debug, thiserror::Error)]
pub enum CreateCertificateError {
    #[error("error signing certificate: {0}")]
    SignCertificateError(#[from] builder::Error),
    #[error("invalid public key: {0}")]
    InvalidKey(#[from] ed25519_dalek::SignatureError),
    #[error("certificate encoding failed: {0}")]
    Encoding(#[from] der::Error),
    #[error("error parsing certificate: {0}")]
    CertificateParseError(#[from] CertificateParseError),
}

#[derive(Debug, thiserror::Error)]
pub enum DecodeCredentialsError {
    #[error("error decoding credentials: {0}")]
    DecodeStructError(#[from] rmp_serde::decode::Error),
    #[error("error parsing certificate: {0}")]
    ParseCertificateError(#[from] CertificateParseError),
    #[error("error parsing keypair: {0}")]
    DecodeKeypairError(#[from] DecodeKeypairError),
    #[error("error creating credentials: {0}")]
    CreateCredentialsError(#[from] CreateCredentialsError),
}

impl Credential {
    pub(crate) fn new(
        keypair: KeyPair,
        certificate: UnverifiedCertificate,
    ) -> Result<Self, CreateCredentialsError> {
        let keypair_spki_hash = UnverifiedCertificate::compute_spki_hash(
            &keypair.export_public_key().subject_public_key_info()?,
        );

        if &keypair_spki_hash != certificate.spki_hash() {
            return Err(CreateCredentialsError::KeyMismatch);
        }

        Ok(Credential {
            data: Arc::new(CredentialData {
                keypair,
                certificate: certificate.mark_as_trusted(),
            }),
        })
    }

    /// Generates a new temporary certificate - these are only valid for 60 seconds
    pub fn generate_temporary() -> Result<Self, CreateCredentialsError> {
        let cert_type = CertificateType::Temporary;
        let keypair = KeyPair::generate();

        let certificate = self_signed(&keypair, cert_type)?;

        let temp = Self::new(keypair, certificate)?;

        Ok(temp)
    }

    /// Generates a new root certificate with 10 year lifetime and options tuned for svalin
    pub fn generate_root() -> Result<Self, CreateCredentialsError> {
        let keypair = KeyPair::generate();

        let certificate = self_signed(&keypair, CertificateType::Root)?;

        let root = Self::new(keypair, certificate)?;

        Ok(root)
    }

    pub(crate) fn issuer(&self) -> der::Result<Name> {
        let issuer = x509_cert::Certificate::from_der(self.data.certificate.as_der())?;
        Ok(issuer.tbs_certificate().subject().clone())
    }

    fn create_certificate_for_key(
        &self,
        public_key: &ExportedPublicKey,
        certificate_type: CertificateType,
    ) -> Result<UnverifiedCertificate, CreateCertificateError> {
        let leaf = issue_certificate(
            public_key,
            certificate_type,
            get_certificate_timestamp(),
            self.keypair(),
            Some(self.issuer()?),
        )?;

        Ok(leaf)
    }

    /// Creates a certificate with the given public key.
    /// Svalin uses these certificates as agent credentials.
    pub fn create_agent_certificate_for_key(
        &self,
        public_key: &ExportedPublicKey,
    ) -> Result<Certificate, CreateCertificateError> {
        Ok(self
            .create_certificate_for_key(public_key, CertificateType::Agent)?
            .mark_as_trusted())
    }

    pub fn create_server_certificate_for_key(
        &self,
        public_key: &ExportedPublicKey,
    ) -> Result<Certificate, CreateCertificateError> {
        Ok(self
            .create_certificate_for_key(public_key, CertificateType::Server)?
            .mark_as_trusted())
    }

    pub fn create_user_session_credential(&self) -> Result<Self, CreateCredentialsError> {
        let keypair = KeyPair::generate();

        let certificate = self.create_certificate_for_key(
            &keypair.export_public_key(),
            CertificateType::UserSession,
        )?;

        keypair.upgrade(certificate)
    }

    pub fn export(
        &self,
        encryption_key: &EncryptionKey,
    ) -> Result<EncryptedCredential, EncryptError> {
        let encrypted_keypair = self.data.keypair.encrypt(encryption_key)?;
        let on_disk = EncryptedCredential {
            encrypted_keypair,
            certificate: self.data.certificate.clone().to_unverified(),
        };

        Ok(on_disk)
    }

    pub fn certificate(&self) -> &Certificate {
        &self.data.certificate
    }

    pub fn keypair(&self) -> &KeyPair {
        &self.data.keypair
    }
}

struct SvalinProfile {
    certificate_type: CertificateType,
    subject: Name,
    issuer: Option<Name>,
}

impl BuilderProfile for SvalinProfile {
    fn get_subject(&self) -> Name {
        self.subject.clone()
    }

    fn get_issuer(&self, subject: &Name) -> Name {
        self.issuer.as_ref().unwrap_or(subject).clone()
    }

    fn build_extensions(
        &self,
        subject: SubjectPublicKeyInfoRef<'_>,
        issuer: SubjectPublicKeyInfoRef<'_>,
        tbs: &TbsCertificate,
    ) -> builder::Result<Vec<Extension>> {
        fn key_id(key: SubjectPublicKeyInfoRef<'_>) -> der::Result<OctetString> {
            use sha2::{Digest, Sha256};
            OctetString::new(Sha256::digest(key.to_der()?).to_vec())
        }

        let mut extensions = Vec::new();
        let name = tbs.subject();
        let mut usage = KeyUsages::DigitalSignature.into();
        if self.certificate_type.should_be_ca() {
            usage |= KeyUsages::KeyCertSign;
            extensions.push(
                BasicConstraints {
                    ca: true,
                    path_len_constraint: None,
                }
                .to_extension(name, &extensions)?,
            );
            extensions
                .push(SubjectKeyIdentifier(key_id(subject)?).to_extension(name, &extensions)?);
        }
        // Keep temporary TLS certificates at v3 too. Without extensions the
        // builder would emit a v1 certificate.
        extensions.push(KeyUsage(usage).to_extension(name, &extensions)?);
        if self.issuer.is_some() {
            extensions.push(
                AuthorityKeyIdentifier {
                    key_identifier: Some(key_id(issuer)?),
                    ..Default::default()
                }
                .to_extension(name, &extensions)?,
            );
        }
        Ok(extensions)
    }
}

fn self_signed(
    keypair: &KeyPair,
    cert_type: CertificateType,
) -> Result<UnverifiedCertificate, CreateCertificateError> {
    issue_certificate(
        &keypair.export_public_key(),
        cert_type,
        get_certificate_timestamp(),
        keypair,
        None,
    )
}

pub(crate) fn issue_certificate(
    public_key: &ExportedPublicKey,
    certificate_type: CertificateType,
    start: time::OffsetDateTime,
    signer: &KeyPair,
    issuer: Option<Name>,
) -> Result<UnverifiedCertificate, CreateCertificateError> {
    let spki_der = public_key.subject_public_key_info()?;
    let spki_hash = UnverifiedCertificate::compute_spki_hash(&spki_der);
    let spki = SubjectPublicKeyInfo::from_der(&spki_der)?;
    let profile = SvalinProfile {
        certificate_type,
        subject: format!("CN={spki_hash},OU={certificate_type}").parse()?,
        issuer,
    };
    let validity = Validity::new(
        Time::try_from(std::time::SystemTime::from(start))?,
        Time::try_from(std::time::SystemTime::from(
            start + certificate_type.validity_duration(),
        ))?,
    );
    let serial = SerialNumber::generate(&mut rand::rng());
    let cert = CertificateBuilder::new(profile, serial, validity, spki)?
        .build::<_, ed25519_dalek::Signature>(signer.certificate_keypair())?;
    Ok(UnverifiedCertificate::from_der(cert.to_der()?)?)
}
