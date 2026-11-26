use std::num::NonZeroU64;

use anyhow::Context;
use futures::TryStreamExt;
use svalin_pki::{
    secure_chain::{CheckedBlock, UncheckedBlock},
    trust_store::{self, writer::TrustStoreWriter},
};
use tokio::sync::Mutex;

#[derive(Debug)]
pub struct TrustStoreTransactionStore {
    pool: sqlx::SqlitePool,
    current_sequence: tokio::sync::Mutex<Option<NonZeroU64>>,
}

#[derive(Debug, thiserror::Error)]
pub enum TransactionStoreError {
    #[error("SQLx error: {0}")]
    SqlxError(#[from] sqlx::Error),
    #[error("Sequence mismatch")]
    SequenceMismatch,
    #[error("Checkpoint sequence {sequence} is not newer than latest checkpoint {latest}")]
    CheckpointNotNewer { sequence: u64, latest: u64 },
    #[error("MessagePack encode error: {0}")]
    MessagePackEncode(#[from] rmp_serde::encode::Error),
    #[error("MessagePack decode error: {0}")]
    MessagePackDecode(#[from] rmp_serde::decode::Error),
}

impl TrustStoreTransactionStore {
    pub async fn open(pool: sqlx::SqlitePool) -> Result<Self, sqlx::Error> {
        let current_sequence = sqlx::query_scalar!(
            r#"
            SELECT MAX(sequence) FROM trust_store_transactions
            "#
        )
        .fetch_one(&pool)
        .await?
        .map(|s| {
            NonZeroU64::new(s as u64).expect("the database should have data which makes sense")
        });

        Ok(Self {
            pool,
            current_sequence: Mutex::new(current_sequence),
        })
    }

    /// Returns the sequence distance from the latest checkpoint to the latest stored block.
    /// Missing sequences default to zero; a checkpoint ahead of stored blocks returns zero.
    pub async fn transactions_since_last_checkpoint(&self) -> Result<u64, sqlx::Error> {
        let difference: i64 = sqlx::query_scalar(
            "SELECT MAX(0,
                COALESCE((SELECT MAX(sequence) FROM trust_store_transactions), 0)
                - COALESCE((SELECT MAX(sequence) FROM trust_store_checkpoints), 0)
            )",
        )
        .fetch_one(&self.pool)
        .await?;

        Ok(difference as u64)
    }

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

    pub async fn read_trust_store(&self) -> anyhow::Result<TrustStoreWriter> {
        let checkpoint: Vec<u8> = sqlx::query_scalar(
            "SELECT data FROM trust_store_checkpoints ORDER BY sequence DESC LIMIT 1",
        )
        .fetch_one(&self.pool)
        .await
        .context("failed to load trust store checkpoint")?;

        let checkpoint = rmp_serde::from_slice(&checkpoint)
            .context("failed to decode trust store checkpoint")?;
        let mut trust_store = trust_store::TrustStore::import(checkpoint)
            .context("failed to import trust store checkpoint")?;

        let mut transactions = sqlx::query_scalar::<_, Vec<u8>>(
            "SELECT data FROM trust_store_transactions WHERE sequence > ? ORDER BY sequence ASC",
        )
        .bind(trust_store.sequence() as i64)
        .fetch(&self.pool);

        while let Some(data) = transactions
            .try_next()
            .await
            .context("failed to load trust store transaction")?
        {
            let block =
                rmp_serde::from_slice(&data).context("failed to decode trust store transaction")?;
            let block = trust_store
                .check(block)
                .context("failed to check trust store transaction")?;
            trust_store.apply(block);
        }

        Ok(TrustStoreWriter::from_trust_store(trust_store))
    }

    pub async fn add(
        &self,
        transaction: &CheckedBlock<trust_store::Transaction>,
    ) -> Result<(), TransactionStoreError> {
        let mut current_sequence = self.current_sequence.lock().await;
        if let Some(sequence) = current_sequence.as_ref() {
            if transaction.sequence() > sequence.get() + 1 {
                return Err(TransactionStoreError::SequenceMismatch);
            }
            if transaction.sequence() <= sequence.get() {
                let data: Vec<u8> = sqlx::query_scalar!(
                    "SELECT data FROM trust_store_transactions WHERE sequence = ?",
                    transaction.sequence() as i64
                )
                .fetch_one(&self.pool)
                .await?;
                let block: UncheckedBlock<trust_store::Transaction> = rmp_serde::from_slice(&data)?;
                if &block == transaction.as_unchecked() {
                    return Ok(());
                }
            }
        }

        let data = rmp_serde::to_vec_named(&transaction.as_unchecked())?;
        sqlx::query!(
            "INSERT INTO trust_store_transactions (sequence, data) VALUES (?, ?)",
            transaction.sequence() as i64,
            &data
        )
        .execute(&self.pool)
        .await?;
        *current_sequence = Some(
            NonZeroU64::new(transaction.sequence()).expect("transaction sequence cannot be 0"),
        );
        Ok(())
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
