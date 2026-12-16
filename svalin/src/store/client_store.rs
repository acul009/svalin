use futures::TryStreamExt;
use sqlx::{ConnectOptions, SqlitePool};
use std::{fmt::Debug, path::Path, sync::Arc};
use svalin_pki::{EncryptionKey, SpkiHash};

use crate::client::state::persistent;
use crate::profile::persistent::State as PersistentState;

use super::{close_handle::CloseHandle, trust_store_transaction_store::TrustStoreTransactionStore};

#[derive(Clone)]
pub struct ClientStore {
    pool: SqlitePool,
    transaction_store: Arc<TrustStoreTransactionStore>,
}

impl ClientStore {
    pub(crate) async fn open_encrypted(
        filename: impl AsRef<Path>,
        key: &EncryptionKey,
    ) -> anyhow::Result<Self> {
        // SQLCipher requires a quoted hex blob for a raw key.
        let raw_key = format!("\"x'{}'\"", hex::encode(key.expose_secret()));
        let options = super::database_options(filename)
            .disable_statement_logging()
            .pragma("key", raw_key);
        let pool = SqlitePool::connect_with(options).await?;

        // Plain SQLite silently ignores the key pragma.
        sqlx::query_scalar::<_, String>("PRAGMA cipher_version")
            .fetch_one(&pool)
            .await?;
        sqlx::migrate!().run(&pool).await?;
        Ok(Self::from_pool(pool).await?)
    }

    async fn from_pool(pool: SqlitePool) -> Result<Self, Error> {
        Ok(Self {
            transaction_store: Arc::new(TrustStoreTransactionStore::open(pool.clone()).await?),
            pool,
        })
    }

    pub async fn update(&self, message: &persistent::Update) -> Result<(), Error> {
        match &message {
            persistent::Update::SystemReport(spki_hash, system_report) => {
                let report = rmp_serde::to_vec_named(system_report)?;
                let spki_hash = spki_hash.as_slice();
                let generated_at = system_report.system_report.generated_at as i64;

                sqlx::query!("INSERT INTO system_reports (spki_hash, report, generated_at) VALUES (?, ?, ?) ON CONFLICT(spki_hash) DO UPDATE SET report = ?, generated_at = ? where generated_at < ?", spki_hash, report, generated_at, report, generated_at, generated_at)
                    .execute(&self.pool)
                    .await?;
            }
            persistent::Update::MetaInfo(spki_hash, meta_info) => {
                let info = rmp_serde::to_vec_named(meta_info)?;
                let spki_hash = spki_hash.as_slice();
                let updated_at = meta_info.updated_at as i64;

                sqlx::query!("INSERT INTO meta_info (spki_hash, data, updated_at) VALUES (?, ?, ?) ON CONFLICT(spki_hash) DO UPDATE SET data = ?, updated_at = ? where updated_at < ?", spki_hash, info, updated_at, info, updated_at, updated_at)
                    .execute(&self.pool)
                    .await?;
            }
        }

        Ok(())
    }

    pub async fn load_persistent(&self) -> anyhow::Result<PersistentState> {
        let mut state = PersistentState::default();

        let mut reports =
            sqlx::query!(r#"SELECT spki_hash as "spki_hash!", report FROM system_reports"#)
                .fetch(&self.pool);
        while let Some(row) = reports.try_next().await? {
            let device = SpkiHash::from_slice(&row.spki_hash)
                .map_err(|_| anyhow::anyhow!("invalid device hash in system_reports"))?;
            match rmp_serde::from_slice(&row.report) {
                Ok(report) => {
                    state.reports.insert(device, report);
                }
                Err(err) => tracing::error!(%err, "failed to load system report"),
            }
        }

        let mut meta_info =
            sqlx::query!(r#"SELECT spki_hash as "spki_hash!", data FROM meta_info"#)
                .fetch(&self.pool);
        while let Some(row) = meta_info.try_next().await? {
            let device = SpkiHash::from_slice(&row.spki_hash)
                .map_err(|_| anyhow::anyhow!("invalid device hash in meta_info"))?;
            match rmp_serde::from_slice(&row.data) {
                Ok(info) => {
                    state.meta_info.insert(device, info);
                }
                Err(err) => tracing::error!(%err, "failed to load device metadata"),
            }
        }

        Ok(state)
    }

    pub fn transaction_store(&self) -> &Arc<TrustStoreTransactionStore> {
        &self.transaction_store
    }

    pub fn close_handle(&self) -> CloseHandle {
        CloseHandle(self.pool.clone())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("MessagePack encode error: {0}")]
    MessagePackEncode(#[from] rmp_serde::encode::Error),
    #[error("MessagePack decode error: {0}")]
    MessagePackDecode(#[from] rmp_serde::decode::Error),
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
}
