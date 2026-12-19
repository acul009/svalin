use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use svalin_pki::{
    secure_chain::{CheckedBlock, UncheckedBlock},
    trust_store::{CheckBlockError, Transaction, writer::TrustStoreWriter},
};
use svalin_rpc::rpc::{
    command::{dispatcher::CommandDispatcher, handler::CommandHandler},
    session::{Session, SessionReadError},
};
use tokio::sync::{Mutex, broadcast};
use tokio_util::sync::CancellationToken;

use super::subscribe_trust_store::CHECKPOINT_INTERVAL;
use crate::store::trust_store_transaction_store::{
    TransactionStoreError, TrustStoreTransactionStore,
};

#[derive(Debug, thiserror::Error, Serialize, Deserialize)]
pub enum SubmitTrustStoreBlockError {
    #[error("block sequence is too low")]
    BlockSequence,
    #[error("{0}")]
    Generic(String),
}

#[derive(Debug, thiserror::Error)]
enum SubmissionError {
    #[error(transparent)]
    Validation(#[from] CheckBlockError),
    #[error(transparent)]
    Storage(#[from] TransactionStoreError),
}

pub struct SubmitTrustStoreBlockHandler {
    updater: Mutex<Inner>,
}

struct Inner {
    trust_store: TrustStoreWriter,
    // Shared with SubscribeTrustStoreHandler so subscribers can catch up on historical blocks.
    transaction_store: Arc<TrustStoreTransactionStore>,
    transactions_since_last_checkpoint: u64,
    updates: broadcast::Sender<Arc<CheckedBlock<Transaction>>>,
}

impl SubmitTrustStoreBlockHandler {
    pub async fn new(
        trust_store: TrustStoreWriter,
        transaction_store: Arc<TrustStoreTransactionStore>,
        updates: broadcast::Sender<Arc<CheckedBlock<Transaction>>>,
    ) -> Result<Self, sqlx::Error> {
        let transactions_since_last_checkpoint = transaction_store
            .transactions_since_last_checkpoint()
            .await?;
        Ok(Self {
            updater: Mutex::new(Inner {
                trust_store,
                transaction_store,
                transactions_since_last_checkpoint,
                updates,
            }),
        })
    }
}

#[async_trait]
impl CommandHandler for SubmitTrustStoreBlockHandler {
    type Request = UncheckedBlock<Transaction>;

    fn key() -> String {
        SubmitTrustStoreBlock::key()
    }

    async fn handle(
        &self,
        session: &mut Session,
        request: Self::Request,
        _cancel: CancellationToken,
    ) -> anyhow::Result<()> {
        let result: Result<(), SubmissionError> = async {
            let mut inner = self.updater.lock().await;
            let block = inner.trust_store.check(request)?;
            inner.transaction_store.add(&block).await?;
            inner.trust_store.apply(block.clone());
            let _ = inner.updates.send(Arc::new(block));

            inner.transactions_since_last_checkpoint += 1;
            if inner.transactions_since_last_checkpoint >= CHECKPOINT_INTERVAL {
                let checkpoint = inner.trust_store.as_reader().export();
                match inner.transaction_store.store_checkpoint(&checkpoint).await {
                    Ok(()) => inner.transactions_since_last_checkpoint = 0,
                    Err(err) => {
                        // The block is already committed. Retry checkpointing on the next block.
                        tracing::error!(%err, "failed to store trust store checkpoint");
                    }
                }
            }
            Ok(())
        }
        .await;

        let response = result.map_err(|err| match err {
            SubmissionError::Validation(CheckBlockError::SequenceTooLow) => {
                SubmitTrustStoreBlockError::BlockSequence
            }
            other => SubmitTrustStoreBlockError::Generic(other.to_string()),
        });
        session.write_object(&response).await?;
        Ok(())
    }
}

pub(crate) struct SubmitTrustStoreBlock(pub(crate) UncheckedBlock<Transaction>);

impl CommandDispatcher for SubmitTrustStoreBlock {
    type Request = UncheckedBlock<Transaction>;
    type Output = Result<(), SubmitTrustStoreBlockError>;
    type Error = SessionReadError;

    fn key() -> String {
        "submit-trust-store-block".into()
    }

    fn get_request(&self) -> &Self::Request {
        &self.0
    }

    async fn dispatch(self, session: &mut Session) -> Result<Self::Output, Self::Error> {
        session.read_object().await
    }
}
