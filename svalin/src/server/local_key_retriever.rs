use std::sync::Arc;

use crate::store::server_store::KeyPackageStore;
use svalin_pki::{
    mls::{SvalinGroupId, key_retriever::KeyRetriever},
    trust_store::{LoadCertChainError, reader::TrustStoreReader},
};

#[derive(Debug, thiserror::Error)]
pub enum LocalKeyRetrieverError {
    #[error("failed to load certificate chain: {0}")]
    LoadCertificateChain(#[from] LoadCertChainError),
    #[error("failed to retrieve key packages: {0:#}")]
    GetKeyPackages(anyhow::Error),
}

pub struct LocalKeyRetriever {
    trust_store: TrustStoreReader,
    key_package_store: Arc<KeyPackageStore>,
}

impl LocalKeyRetriever {
    pub fn new(trust_store: TrustStoreReader, key_package_store: Arc<KeyPackageStore>) -> Self {
        Self {
            trust_store,
            key_package_store,
        }
    }
}

impl KeyRetriever for LocalKeyRetriever {
    type Error = LocalKeyRetrieverError;

    async fn get_required_group_members(
        &self,
        id: &SvalinGroupId,
    ) -> Result<Vec<svalin_pki::SpkiHash>, Self::Error> {
        match id {
            SvalinGroupId::DeviceGroup(spki_hash) => {
                let chain = self.trust_store.get_certificate_chain(spki_hash)?;
                Ok(chain.iter().map(|cert| cert.spki_hash().clone()).collect())
            }
            SvalinGroupId::DeviceMetaGroup(spki_hash) => {
                let chain = self.trust_store.get_certificate_chain(spki_hash)?;
                let required_members = chain
                    .iter()
                    // Skip the device itself
                    .take(chain.iter().len() - 1)
                    .map(|cert| {
                        tracing::trace!(
                            "server required meta member: {:?}",
                            cert.certificate_type()
                        );
                        cert
                    })
                    .map(|cert| cert.spki_hash().clone())
                    .collect();

                Ok(required_members)
            }
        }
    }

    async fn get_key_packages(
        &self,
        entities: &[svalin_pki::SpkiHash],
    ) -> Result<Vec<svalin_pki::mls::key_package::UnverifiedKeyPackage>, Self::Error> {
        let key_packages = self
            .key_package_store
            .get_key_packages(entities.iter())
            .await
            .map_err(LocalKeyRetrieverError::GetKeyPackages)?;

        Ok(key_packages)
    }
}
