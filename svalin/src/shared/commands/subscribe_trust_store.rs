use std::{borrow::Cow, sync::Arc};

use crate::store::trust_store_transaction_store::TrustStoreTransactionStore;
use anyhow::{Context, anyhow};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use svalin_pki::{
    secure_chain::{ChainDigest, CheckedBlock, UncheckedBlock},
    trust_store::{self, TrustStore, reader::TrustStoreReader},
};
use svalin_rpc::rpc::{
    command::{dispatcher::CommandDispatcher, handler::CommandHandler},
    session::Session,
};
use tokio::{
    select,
    sync::{broadcast, mpsc},
};
use tokio_util::sync::CancellationToken;

const CHECKPOINT_INTERVAL: u64 = 100;
const COMMAND_KEY: &str = "update-trust-store";

pub enum Update {
    Block(CheckedBlock<trust_store::Transaction>),
    Ready(ChainDigest),
}

#[derive(Serialize, Deserialize)]
pub enum TrustStoreUpdate<'a> {
    Transaction(Cow<'a, UncheckedBlock<trust_store::Transaction>>),
    UpToDate(ChainDigest),
    Close,
}

pub struct SubscribeTrustStore {
    trust_store: TrustStore,
    store: Arc<TrustStoreTransactionStore>,
    start_sequence: u64,
    updates: mpsc::Sender<Update>,
    cancel: CancellationToken,
}

impl SubscribeTrustStore {
    pub fn new(
        trust_store: TrustStore,
        store: Arc<TrustStoreTransactionStore>,
        updates: mpsc::Sender<Update>,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            start_sequence: trust_store.sequence(),
            trust_store,
            store,
            updates,
            cancel,
        }
    }

    async fn process_block(
        &mut self,
        unchecked_block: UncheckedBlock<trust_store::Transaction>,
        transactions_since_last_checkpoint: &mut u64,
    ) -> anyhow::Result<()> {
        tracing::trace!("received block from server {:?}", &unchecked_block);
        let block = self
            .trust_store
            .check(unchecked_block)
            .context("error checking block from server")?;
        self.store
            .add(&block)
            .await
            .context("error writing block to db")?;
        *transactions_since_last_checkpoint += 1;
        self.updates.send(Update::Block(block.clone())).await?;
        self.trust_store.apply(block);
        if *transactions_since_last_checkpoint >= CHECKPOINT_INTERVAL {
            let checkpoint = self.trust_store.export();
            self.store
                .store_checkpoint(&checkpoint)
                .await
                .context("error writing trust store checkpoint to db")?;
            *transactions_since_last_checkpoint = 0;
        }
        Ok(())
    }
}

impl CommandDispatcher for SubscribeTrustStore {
    type Output = ();

    type Error = anyhow::Error;

    type Request = u64;

    fn key() -> String {
        COMMAND_KEY.into()
    }

    fn get_request(&self) -> &Self::Request {
        &self.start_sequence
    }

    async fn dispatch(mut self, session: &mut Session) -> Result<Self::Output, Self::Error> {
        let mut transactions_since_last_checkpoint = self
            .store
            .transactions_since_last_checkpoint()
            .await
            .context("failed to load transactions since last checkpoint")?;

        // load all newer blocks from server
        loop {
            let Some(update) = self
                .cancel
                .run_until_cancelled(session.read_object::<TrustStoreUpdate>())
                .await
            else {
                return Ok(());
            };
            match update? {
                TrustStoreUpdate::Transaction(unchecked_block) => {
                    self.process_block(
                        unchecked_block.into_owned(),
                        &mut transactions_since_last_checkpoint,
                    )
                    .await
                    .context("error processing old block from server")?;
                }
                TrustStoreUpdate::UpToDate(server_digest) => {
                    if server_digest != self.trust_store.digest() {
                        return Err(anyhow!("server sent wrong digest"));
                    }
                    break;
                }
                TrustStoreUpdate::Close => {
                    return Err(anyhow!("server closed while receiving old blocks"));
                }
            }
        }

        let digest = self.trust_store.digest();
        self.updates.send(Update::Ready(digest)).await?;
        self.trust_store.enable_real_time_ratchet();
        tracing::debug!("trust store subscriber is up to date");

        loop {
            let Some(update) = self
                .cancel
                .run_until_cancelled(session.read_object::<TrustStoreUpdate>())
                .await
            else {
                session.write_object(&()).await?;
                return Ok(());
            };

            match update? {
                TrustStoreUpdate::Transaction(unchecked_block) => {
                    self.process_block(
                        unchecked_block.into_owned(),
                        &mut transactions_since_last_checkpoint,
                    )
                    .await
                    .context("error processing live block from server")?;
                }
                TrustStoreUpdate::UpToDate(_) => {
                    return Err(anyhow!("server already sent up to date info"));
                }
                TrustStoreUpdate::Close => {
                    return Err(anyhow!("server closed trust store subscription"));
                }
            }
        }
    }
}

pub struct SubscribeTrustStoreHandler {
    trust_store: TrustStoreReader,
    updates: broadcast::Sender<Arc<CheckedBlock<trust_store::Transaction>>>,
    store: Arc<TrustStoreTransactionStore>,
}

impl SubscribeTrustStoreHandler {
    pub fn new(
        trust_store: TrustStoreReader,
        updates: broadcast::Sender<Arc<CheckedBlock<trust_store::Transaction>>>,
        store: Arc<TrustStoreTransactionStore>,
    ) -> Self {
        Self {
            trust_store,
            updates,
            store,
        }
    }
}

#[async_trait]
impl CommandHandler for SubscribeTrustStoreHandler {
    type Request = u64;

    fn key() -> String {
        COMMAND_KEY.into()
    }

    async fn handle(
        &self,
        session: &mut Session,
        request: Self::Request,
        cancel: CancellationToken,
    ) -> anyhow::Result<()> {
        // Subscribe first so updates during catch-up stay queued.
        let mut update_receiver = self.updates.subscribe();
        let digest = self.trust_store.digest();
        let mut sequence = request;

        while sequence < digest.sequence() {
            let chunk = self
                .store
                .load_chunk_after(sequence, digest.sequence())
                .await?;
            anyhow::ensure!(!chunk.is_empty(), "missing transactions after {sequence}");
            sequence += chunk.len() as u64;

            for block in chunk {
                session
                    .write_object(&TrustStoreUpdate::Transaction(Cow::Owned(block)))
                    .await?;
            }
        }

        session
            .write_object(&TrustStoreUpdate::UpToDate(digest))
            .await?;

        loop {
            select! {
                _ = cancel.cancelled() => {
                    session.write_object(&TrustStoreUpdate::Close).await?;
                    break;
                }
                result = session.read_object::<()>() => {
                    result?;
                    break;
                },
                block = update_receiver.recv() => {
                    match block {
                        Ok(block) if block.sequence() <= sequence => continue,
                        Ok(block) => {
                            sequence = block.sequence();
                            session.write_object(&TrustStoreUpdate::Transaction(Cow::Borrowed(block.pack()))).await?;
                        }
                        Err(err) => {
                            session.write_object(&TrustStoreUpdate::Close).await?;
                            return Err(err.into());
                        }
                    }
                }
            }
        }

        Ok(())
    }
}
