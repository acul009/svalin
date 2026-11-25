use std::{fmt::Debug, sync::Arc};

use anyhow::{Result, anyhow};
use aucpace::StrongDatabase;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use svalin_pki::{ArgonCost, argon2::password_hash::phc::ParamsString};
use svalin_pki::curve25519_dalek::{self, RistrettoPoint, Scalar};
use svalin_pki::mls::provider::ExportedMlsStore;
use svalin_pki::secure_chain::ChainDigest;
use svalin_pki::{
    ArgonParams, CertificateType, EncryptedCredential, EncryptedObject, SpkiHash,
    UnverifiedCertificate, serde_paramsstring, trust_store,
};
use totp_rs::Totp;

use crate::client::state::persistent;

#[derive(Serialize, Deserialize)]
pub struct StoredUser {
    pub encrypted_credential: EncryptedCredential,
    // The parameters used to derive the credential key from the password
    pub credential_key_params: ArgonParams,
    pub totp_secret: Totp,
    /// The username of whoever is registering
    pub username: Vec<u8>,

    /// The salt used when computing the verifier
    pub secret_exponent: Scalar,

    /// The password hasher's parameters used when computing the verifier
    #[serde(with = "serde_paramsstring")]
    pub params: ParamsString,

    /// The verifier computer from the user's password
    pub verifier: RistrettoPoint,

    pub mls_store: ExportedMlsStore,
    pub persistent_data: EncryptedObject<persistent::State>,
    pub trust_store: trust_store::Exported,
    pub trust_store_digest: EncryptedObject<ChainDigest>,
}

#[derive(Debug)]
pub struct UserStore {
    pool: sqlx::SqlitePool,
}

impl UserStore {
    pub async fn add_root_user(
        &self,
        username: Vec<u8>,
        encrypted_credential: EncryptedCredential,
        credential_key_params: ArgonParams,
        totp_secret: Totp,
        secret_exponent: Scalar,
        params: ParamsString,
        verifier: RistrettoPoint,
        mls_store: ExportedMlsStore,
        persistent_data: EncryptedObject<persistent::State>,
        trust_store: trust_store::Exported,
        trust_store_digest: EncryptedObject<ChainDigest>,
    ) -> Result<()> {
        let count: u64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(&self.pool)
            .await?;

        if count > 0 {
            return Err(anyhow!("Root user already exists"));
        }

        if encrypted_credential.certificate().certificate_type() != CertificateType::Root {
            return Err(anyhow!("Wrong certificate type for root"));
        }

        let user = StoredUser {
            username,
            encrypted_credential,
            credential_key_params,
            totp_secret,
            secret_exponent,
            params,
            verifier,
            mls_store,
            persistent_data,
            trust_store,
            trust_store_digest,
        };

        let cert = user.encrypted_credential.certificate();
        let spki_hash = cert.spki_hash().as_slice();
        let username = &user.username;

        let data = rmp_serde::to_vec_named(&user)?;

        sqlx::query!(
            "INSERT INTO users (spki_hash, username, data) VALUES (?, ?, ?)",
            spki_hash,
            username,
            data
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    pub fn open(pool: SqlitePool) -> Arc<Self> {
        Arc::new(Self { pool })
    }

    pub async fn get_user(&self, spki_hash: &SpkiHash) -> anyhow::Result<Option<StoredUser>> {
        let spki_hash = spki_hash.as_slice();
        let user_data = sqlx::query!("SELECT data FROM users WHERE spki_hash = ?", spki_hash)
            .fetch_optional(&self.pool)
            .await?;
        match user_data {
            None => Ok(None),
            Some(user_data) => Ok(Some(rmp_serde::from_slice(&user_data.data)?)),
        }
    }

    pub async fn get_user_by_username(
        &self,
        username: &[u8],
    ) -> anyhow::Result<Option<StoredUser>> {
        let user_data = sqlx::query!("SELECT data FROM users WHERE username = ?", username)
            .fetch_optional(&self.pool)
            .await?;
        match user_data {
            None => Ok(None),
            Some(user_data) => Ok(Some(rmp_serde::from_slice(&user_data.data)?)),
        }
    }

    pub async fn get_cert_by_spki_hash(
        &self,
        spki_hash: &SpkiHash,
    ) -> anyhow::Result<Option<UnverifiedCertificate>, GetBySpkiHashError> {
        let spki_hash = spki_hash.as_slice();
        let user_data =
            sqlx::query_scalar!("SELECT data FROM users WHERE spki_hash = ?", spki_hash)
                .fetch_optional(&self.pool)
                .await?;
        match user_data {
            None => Ok(None),
            Some(user_data) => {
                let user: StoredUser = rmp_serde::from_slice(&user_data)?;
                Ok(Some(user.encrypted_credential.take_certificate()))
            }
        }
    }

    pub async fn update_mls_data(
        &self,
        spki_hash: &SpkiHash,
        mls_store: ExportedMlsStore,
        persistent_data: EncryptedObject<persistent::State>,
    ) -> anyhow::Result<(), UpdateMlsDataError> {
        let mut tx = self.pool.begin().await?;

        let spki = spki_hash.as_slice();
        let user_data = sqlx::query!("SELECT data FROM users WHERE spki_hash = ?", spki)
            .fetch_optional(&mut *tx)
            .await?;

        let mut user: StoredUser = match user_data {
            None => return Err(UpdateMlsDataError::UnknownUser(spki_hash.clone())),
            Some(user_data) => rmp_serde::from_slice(&user_data.data)?,
        };

        user.mls_store = mls_store;
        user.persistent_data = persistent_data;

        let data = rmp_serde::to_vec_named(&user)?;
        sqlx::query!("UPDATE users SET data = ? WHERE spki_hash = ?", data, spki)
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;

        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum UpdateMlsDataError {
    #[error("sqlx error: {0}")]
    SqlxError(#[from] sqlx::Error),
    #[error("user with spki hash {0} not found")]
    UnknownUser(SpkiHash),
    #[error("MessagePack encode error: {0}")]
    MessagePackEncode(#[from] rmp_serde::encode::Error),
    #[error("MessagePack decode error: {0}")]
    MessagePackDecode(#[from] rmp_serde::decode::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum GetBySpkiHashError {
    #[error("sqlx error: {0}")]
    SqlxError(#[from] sqlx::Error),
    #[error("MessagePack encode error: {0}")]
    MessagePackEncode(#[from] rmp_serde::encode::Error),
    #[error("MessagePack decode error: {0}")]
    MessagePackDecode(#[from] rmp_serde::decode::Error),
}

impl StrongDatabase for UserStore {
    type PasswordVerifier = curve25519_dalek::RistrettoPoint;

    type Exponent = curve25519_dalek::Scalar;

    type Params = ParamsString;

    fn default_params(&self) -> Self::Params {
        ArgonCost::strong()
            .get_params()
            .try_into()
            .expect("strong Argon2 parameters fit in a PHC parameter string")
    }

    fn lookup_verifier_strong(
        &self,
        username: &[u8],
    ) -> Option<(Self::PasswordVerifier, Self::Exponent, Self::Params)> {
        let user = tokio::runtime::Handle::current()
            .block_on(self.get_user_by_username(username))
            .map_err(|err| tracing::error!("{}", err))
            .ok()??;

        Some((user.verifier, user.secret_exponent, user.params))
    }

    fn store_verifier_strong(
        &mut self,
        _username: &[u8],
        _uad: Option<&[u8]>,
        _verifier: Self::PasswordVerifier,
        _secret_exponent: Self::Exponent,
        _params: Self::Params,
    ) {
        unimplemented!();
    }
}
