use std::sync::{Arc, RwLock};

use crate::{
    Certificate, CertificateChain, CertificateChainBuilder, Credential, RootCertificate, SpkiHash,
    UnverifiedCertificateChain,
    secure_chain::{ChainDigest, CheckedBlock},
};

use super::{
    CompleteCertChainError, CreateBlockError, Exported, LoadCertChainError, Transaction, TrustStore,
};

#[derive(Clone, Debug)]
pub struct TrustStoreReader {
    pub(super) inner: Arc<RwLock<TrustStore>>,
}

impl TrustStoreReader {
    pub fn create_add_block(
        &self,
        certificate: Certificate,
        credential: &Credential,
    ) -> Result<CheckedBlock<Transaction>, CreateBlockError> {
        self.inner.read().unwrap().add(certificate, credential)
    }

    /// Exports and re-imports the store, restoring the time ratchet as a fixed timestamp.
    /// Panics if the chain is empty or importing the exported state fails.
    pub fn snapshot(&self) -> TrustStore {
        let exported = self.export();
        TrustStore::import(exported).expect("exported trust store should be valid")
    }

    pub fn export(&self) -> Exported {
        self.inner.read().unwrap().export()
    }

    pub fn get(&self, spki_hash: &SpkiHash) -> Option<Certificate> {
        self.inner.read().unwrap().get(spki_hash).cloned()
    }

    pub fn root(&self) -> RootCertificate {
        self.inner.read().unwrap().root().clone()
    }

    pub fn child_devices(&self, parent: &SpkiHash) -> impl Iterator<Item = Certificate> {
        self.inner
            .read()
            .unwrap()
            .child_devices(parent)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
    }

    pub fn complete_certificate_chain(
        &self,
        cert_chain: CertificateChainBuilder,
    ) -> Result<UnverifiedCertificateChain, CompleteCertChainError> {
        self.inner
            .read()
            .unwrap()
            .complete_certificate_chain(cert_chain)
    }

    pub fn get_certificate_chain(
        &self,
        spki_hash: &SpkiHash,
    ) -> Result<CertificateChain, LoadCertChainError> {
        self.inner.read().unwrap().get_certificate_chain(spki_hash)
    }

    pub fn sequence(&self) -> u64 {
        self.inner.read().unwrap().sequence()
    }

    pub fn digest(&self) -> ChainDigest {
        self.inner.read().unwrap().digest()
    }
}
