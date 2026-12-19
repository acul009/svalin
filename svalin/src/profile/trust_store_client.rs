use std::time::Duration;

use svalin_pki::{
    Certificate, CreateCertificateError, Credential, ExportedPublicKey,
    secure_chain::{BlockDigest, CheckedBlock},
    trust_store::{CreateBlockError, Transaction, reader::TrustStoreReader},
};
use svalin_rpc::rpc::{
    connection::{Connection, ConnectionDispatchError, direct_connection::DirectConnection},
    peer::WrongPeerTypeError,
    session::SessionReadError,
};
use tokio::{sync::broadcast, time::timeout};

use crate::shared::commands::submit_trust_store_block::{
    SubmitTrustStoreBlock, SubmitTrustStoreBlockError,
};
use crate::util::exponential_backoff;

#[derive(Debug, thiserror::Error)]
pub enum TrustStoreClientError {
    #[error("failed to create agent certificate: {0}")]
    CreateCertificate(#[from] CreateCertificateError),
    #[error("failed to create trust store block: {0}")]
    CreateBlock(#[from] CreateBlockError),
    #[error("failed to submit trust store block: {0}")]
    Submit(#[from] ConnectionDispatchError<SessionReadError>),
    #[error("server rejected trust store block: {0}")]
    Rejected(#[source] SubmitTrustStoreBlockError),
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
        self.submit(|| {
            self.trust_store
                .create_add_block(certificate.clone(), &self.credential)
        })
        .await?;
        Ok(certificate)
    }

    async fn submit(
        &self,
        create_block: impl Fn() -> Result<CheckedBlock<Transaction>, CreateBlockError>,
    ) -> Result<(), TrustStoreClientError> {
        const MAX_RETRIES: u32 = 5;

        let mut retries = 0;
        let mut confirmation = None;
        while retries <= MAX_RETRIES {
            exponential_backoff(Duration::from_millis(100), retries).await;

            let block = create_block()?.to_unchecked();
            let digest = block.digest();
            let updates = self.updates.resubscribe();

            match self
                .connection
                .dispatch(SubmitTrustStoreBlock(block))
                .await?
            {
                Ok(()) => {
                    confirmation = Some((digest, updates));
                    break;
                }
                Err(SubmitTrustStoreBlockError::BlockSequence) => retries += 1,
                Err(err) => return Err(TrustStoreClientError::Rejected(err)),
            }
        }

        let Some((digest, mut updates)) = confirmation else {
            return Err(TrustStoreClientError::Rejected(
                SubmitTrustStoreBlockError::BlockSequence,
            ));
        };

        timeout(Duration::from_secs(30), async {
            while updates.recv().await? != digest {}
            Ok(())
        })
        .await?
    }
}
