use std::time::Duration;

use svalin_pki::{
    Certificate, CreateCertificateError, Credential, ExportedPublicKey,
    secure_chain::BlockDigest,
    trust_store::{CreateBlockError, reader::TrustStoreReader},
};
use svalin_rpc::rpc::{
    connection::{Connection, ConnectionDispatchError, direct_connection::DirectConnection},
    peer::WrongPeerTypeError,
    session::SessionReadError,
};
use tokio::{sync::broadcast, time::timeout};

use crate::shared::commands::submit_trust_store_block::SubmitTrustStoreBlock;

#[derive(Debug, thiserror::Error)]
pub enum TrustStoreClientError {
    #[error("failed to create agent certificate: {0}")]
    CreateCertificate(#[from] CreateCertificateError),
    #[error("failed to create trust store block: {0}")]
    CreateBlock(#[from] CreateBlockError),
    #[error("failed to submit trust store block: {0}")]
    Submit(#[from] ConnectionDispatchError<SessionReadError>),
    #[error("server rejected trust store block: {0}")]
    Rejected(String),
    #[error("failed to receive trust store confirmation: {0}")]
    Confirmation(#[from] broadcast::error::RecvError),
    #[error("timed out waiting for trust store confirmation")]
    ConfirmationTimeout(#[from] tokio::time::error::Elapsed),
}

pub struct TrustStoreClient {
    connection: DirectConnection,
    trust_store: TrustStoreReader,
    credential: Credential,
    updates: broadcast::Receiver<BlockDigest>,
}

impl TrustStoreClient {
    pub fn new(
        connection: DirectConnection,
        trust_store: TrustStoreReader,
        credential: Credential,
        updates: broadcast::Receiver<BlockDigest>,
    ) -> Self {
        Self {
            connection,
            trust_store,
            credential,
            updates,
        }
    }

    pub(crate) fn trust_store(&self) -> &TrustStoreReader {
        &self.trust_store
    }

    pub(crate) fn upstream_certificate(&self) -> Result<&Certificate, WrongPeerTypeError> {
        self.connection.peer().certificate()
    }

    pub async fn add_agent(
        &self,
        public_key: &ExportedPublicKey,
    ) -> Result<Certificate, TrustStoreClientError> {
        let certificate = self
            .credential
            .create_agent_certificate_for_key(public_key)?;
        self.add_certificate(certificate.clone()).await?;
        Ok(certificate)
    }

    async fn add_certificate(&self, certificate: Certificate) -> Result<(), TrustStoreClientError> {
        let block = self
            .trust_store
            .create_add_block(certificate, &self.credential)?
            .to_unchecked();
        let expected = block.digest();
        let mut updates = self.updates.resubscribe();
        self.connection
            .dispatch(SubmitTrustStoreBlock(block))
            .await?
            .map_err(TrustStoreClientError::Rejected)?;

        timeout(Duration::from_secs(30), async {
            loop {
                if updates.recv().await? == expected {
                    return Ok(());
                }
            }
        })
        .await?
    }
}
