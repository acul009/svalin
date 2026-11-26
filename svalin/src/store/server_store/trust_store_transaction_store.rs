use std::{
    ops::Deref,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use svalin_pki::{
    secure_chain::{CheckedBlock, UncheckedBlock},
    trust_store,
};
use tokio::sync::broadcast;

#[derive(Debug)]
// TODO: Probably unify persistence with the client transaction store, keeping server broadcasting separate.
pub struct TrustStoreTransactionStore {
    pool: sqlx::SqlitePool,
    current_sequence: AtomicU64,
    broadcast: broadcast::Sender<(u64, Arc<UncheckedBlock<trust_store::Transaction>>)>,
}

#[derive(Debug, thiserror::Error)]
pub enum TransactionStoreError {
    #[error("SQLx error: {0}")]
    SqlxError(#[from] sqlx::Error),
    #[error("Sequence mismatch: expected {expected}, got {actual}")]
    SequenceMismatch { expected: u64, actual: u64 },
    #[error("Checkpoint sequence {sequence} is not newer than latest checkpoint {latest}")]
    CheckpointNotNewer { sequence: u64, latest: u64 },
    #[error("MessagePack encode error: {0}")]
    MessagePackEncode(#[from] rmp_serde::encode::Error),
    #[error("MessagePack decode error: {0}")]
    MessagePackDecode(#[from] rmp_serde::decode::Error),
    #[error("Broadcast error")]
    BroadcastError,
}

impl TrustStoreTransactionStore {
    pub async fn store_checkpoint(
        &self,
        checkpoint: &trust_store::Exported,
    ) -> Result<(), TransactionStoreError> {
        let sequence = checkpoint.sequence();
        let data = rmp_serde::to_vec_named(checkpoint)?;

        let mut transaction = self.pool.begin().await?;

        let latest: Option<i64> =
            sqlx::query_scalar("SELECT MAX(sequence) FROM trust_store_checkpoints")
                .fetch_one(&mut *transaction)
                .await?;

        if let Some(latest) = latest {
            let latest = latest as u64;
            if sequence <= latest {
                return Err(TransactionStoreError::CheckpointNotNewer { sequence, latest });
            }
        }

        sqlx::query("INSERT INTO trust_store_checkpoints (sequence, data) VALUES (?, ?)")
            .bind(sequence as i64)
            .bind(data)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        Ok(())
    }

    pub async fn load_latest_checkpoint(
        &self,
    ) -> Result<trust_store::Exported, LoadTransactionError> {
        let data: Vec<u8> = sqlx::query_scalar(
            "SELECT data FROM trust_store_checkpoints ORDER BY sequence DESC LIMIT 1",
        )
        .fetch_one(&self.pool)
        .await?;

        let checkpoint = rmp_serde::from_slice(&data)?;
        Ok(checkpoint)
    }

    pub async fn open(pool: sqlx::SqlitePool) -> Result<Arc<Self>, sqlx::Error> {
        let current_sequence = sqlx::query_scalar!(
            r#"
            SELECT MAX(sequence) FROM trust_store_transactions
            "#
        )
        .fetch_one(&pool)
        .await?
        .unwrap_or(1);

        Ok(Arc::new(Self {
            pool,
            current_sequence: AtomicU64::new(current_sequence as u64),
            broadcast: broadcast::channel(100).0,
        }))
    }

    pub async fn add_and_broadcast(
        &self,
        transaction: CheckedBlock<trust_store::Transaction>,
    ) -> Result<(), TransactionStoreError> {
        if transaction.sequence() != self.current_sequence.load(Ordering::Relaxed) + 1 {
            return Err(TransactionStoreError::SequenceMismatch {
                expected: self.current_sequence.load(Ordering::Relaxed) + 1,
                actual: transaction.sequence(),
            });
        }
        let data = rmp_serde::to_vec_named(&transaction.as_unchecked())?;
        sqlx::query!(
            "INSERT INTO trust_store_transactions (sequence, data) VALUES (?, ?)",
            transaction.sequence() as i64,
            &data
        )
        .execute(&self.pool)
        .await?;
        self.current_sequence
            .store(transaction.sequence(), Ordering::Relaxed);
        self.broadcast
            .send((transaction.sequence(), Arc::new(transaction.to_unchecked())))
            .map_err(|_| TransactionStoreError::BroadcastError)?;
        Ok(())
    }

    pub async fn load_all_after(
        &self,
        after: u64,
    ) -> Result<
        (
            Vec<UncheckedBlock<trust_store::Transaction>>,
            broadcast::Receiver<(u64, Arc<UncheckedBlock<trust_store::Transaction>>)>,
        ),
        LoadTransactionError,
    > {
        let mut receiver = self.broadcast.subscribe();
        let transactions = sqlx::query!(
            "SELECT sequence, data FROM trust_store_transactions WHERE sequence > ? ORDER BY sequence ASC",
            after as i64
        )
        .fetch_all(&self.pool)
        .await?;

        let mut last = after;
        let mut transactions = transactions
            .into_iter()
            .map(|record| {
                let block: UncheckedBlock<trust_store::Transaction> =
                    rmp_serde::from_slice(&record.data)?;
                last = record.sequence as u64;
                Ok(block)
            })
            .collect::<Result<Vec<_>, rmp_serde::decode::Error>>()?;

        while let Ok((sequence, block)) = receiver.try_recv() {
            if sequence > last {
                transactions.push(block.deref().clone());
                break;
            }
        }

        Ok((transactions, receiver))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LoadTransactionError {
    #[error("sqlx error: {0}")]
    Sqlx(#[from] sqlx::Error),
    #[error("MessagePack encode error: {0}")]
    MessagePackEncode(#[from] rmp_serde::encode::Error),
    #[error("MessagePack decode error: {0}")]
    MessagePackDecode(#[from] rmp_serde::decode::Error),
}
