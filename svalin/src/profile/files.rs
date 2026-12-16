use anyhow::Result;
use serde::{Deserialize, Serialize};
use svalin_pki::{ArgonParams, EncryptedCredential, EncryptionKey};
use uuid::Uuid;

use crate::store::client_store::ClientStore;
use crate::util::location::{Location, LocationError};

#[derive(Serialize, Deserialize)]
pub(super) struct ProfileFile {
    pub name: String,
    pub username: String,
    pub upstream_address: String,
    pub key_params: ArgonParams,
    pub device_credential: EncryptedCredential,
}

async fn data_dir() -> Result<Location, LocationError> {
    Location::user_data_dir()?
        .push("client")
        .ensure_parent_exists()
        .await
}

async fn profile_dir(profile: Uuid) -> Result<Location> {
    Ok(data_dir().await?.push(profile.to_string()))
}

async fn profile_json(profile: Uuid) -> Result<Location> {
    Ok(profile_dir(profile).await?.push("profile.json"))
}

async fn client_db(profile: Uuid) -> Result<Location> {
    Ok(profile_dir(profile).await?.push("client-store.sqlite"))
}

pub(super) async fn open_db(profile: Uuid, key: &EncryptionKey) -> Result<ClientStore> {
    let path = client_db(profile).await?.ensure_parent_exists().await?;
    ClientStore::open_encrypted(path, key).await
}

pub(super) async fn save_profile(profile: Uuid, file: &ProfileFile) -> Result<()> {
    let path = profile_json(profile).await?.ensure_parent_exists().await?;
    let json = serde_json::to_string_pretty(file)?;
    tokio::fs::write(path, json).await?;
    Ok(())
}

pub(super) async fn load_profile(profile: Uuid) -> Result<Option<ProfileFile>> {
    let path = profile_json(profile).await?;
    match tokio::fs::read_to_string(path).await {
        Ok(json) => Ok(Some(serde_json::from_str(&json)?)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}
