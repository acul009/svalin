use crate::{Certificate, CertificateType, UnverifiedCertificate, Verifier, VerifyError};

#[derive(Debug)]
pub struct TypeLimitedVerifier<V: Verifier> {
    inner: V,
    check: fn(CertificateType) -> bool,
}

pub trait Limit: Verifier + Sized {
    fn server_only(self) -> TypeLimitedVerifier<Self>;
    fn session_or_agent(self) -> TypeLimitedVerifier<Self>;
}

impl<V: Verifier> Limit for V {
    fn server_only(self) -> TypeLimitedVerifier<Self> {
        TypeLimitedVerifier {
            inner: self,
            check: |ty| matches!(ty, CertificateType::Server),
        }
    }

    fn session_or_agent(self) -> TypeLimitedVerifier<Self> {
        TypeLimitedVerifier {
            inner: self,
            check: |ty| matches!(ty, CertificateType::UserSession | CertificateType::Agent),
        }
    }
}

impl<V: Verifier> TypeLimitedVerifier<V> {
    fn check_type(&self, cert: Certificate) -> Result<Certificate, VerifyError> {
        if (self.check)(cert.certificate_type()) {
            Ok(cert)
        } else {
            Err(VerifyError::IncorrectCertificateType)
        }
    }
}

impl<V: Verifier> Verifier for TypeLimitedVerifier<V> {
    async fn verify_spki_hash(
        &self,
        spki_hash: &crate::SpkiHash,
        time: u64,
    ) -> Result<Certificate, VerifyError> {
        let cert = self.inner.verify_spki_hash(spki_hash, time).await?;
        self.check_type(cert)
    }

    async fn verify_known_certificate(
        &self,
        cert: &UnverifiedCertificate,
        time: u64,
    ) -> Result<Certificate, VerifyError> {
        let cert = self.inner.verify_known_certificate(cert, time).await?;
        self.check_type(cert)
    }
}
