use std::time::Duration;

use anyhow::{Context, Result};
use svalin_pki::{
    Certificate, Credential, ExportedPublicKey,
    secure_chain::{BlockDigest, UncheckedBlock},
    trust_store::{Transaction, reader::TrustStoreReader},
};
use svalin_rpc::rpc::{
    command::dispatcher::CommandDispatcher,
    connection::{Connection, direct_connection::DirectConnection},
    session::Session,
};
use tokio::{sync::broadcast, time::timeout};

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

    pub async fn add_agent(&self, public_key: &ExportedPublicKey) -> Result<Certificate> {
        let certificate = self
            .credential
            .create_agent_certificate_for_key(public_key)?;
        self.add_certificate(certificate.clone()).await?;
        Ok(certificate)
    }

    async fn add_certificate(&self, certificate: Certificate) -> Result<()> {
        let block = self
            .trust_store
            .create_add_block(certificate, &self.credential)?
            .to_unchecked();
        let expected = block.digest();
        let mut updates = self.updates.resubscribe();
        self.connection
            .dispatch(SubmitTrustStoreBlock(block))
            .await?;

        timeout(Duration::from_secs(30), async {
            loop {
                if updates.recv().await? == expected {
                    return Ok(());
                }
            }
        })
        .await
        .context("timed out waiting for trust store confirmation")?
    }
}

struct SubmitTrustStoreBlock(UncheckedBlock<Transaction>);

impl CommandDispatcher for SubmitTrustStoreBlock {
    type Request = UncheckedBlock<Transaction>;
    type Output = ();
    type Error = anyhow::Error;

    fn key() -> String {
        "submit-trust-store-block".into()
    }

    fn get_request(&self) -> &Self::Request {
        &self.0
    }

    async fn dispatch(self, session: &mut Session) -> Result<()> {
        session
            .read_object::<Result<(), String>>()
            .await?
            .map_err(anyhow::Error::msg)
    }
}
