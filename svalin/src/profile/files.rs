use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use svalin_pki::{ArgonParams, EncryptedCredential, EncryptionKey};
use uuid::Uuid;

use crate::store::client_store::ClientStore;
use crate::util::location::Location;

#[derive(Serialize, Deserialize)]
pub(super) struct ProfileFile {
    pub name: String,
    pub username: String,
    pub upstream_address: String,
    pub key_params: ArgonParams,
    pub device_credential: EncryptedCredential,
}

pub(super) fn data_dir() -> Result<Location> {
    Ok(Location::user_data_dir()?.push("client"))
}

fn profile_dir(folder: &Path, profile: Uuid) -> Location {
    Location::new(folder).push(profile.to_string())
}

pub(super) async fn open_db(
    folder: &Path,
    profile: Uuid,
    key: &EncryptionKey,
) -> Result<ClientStore> {
    let path = profile_dir(folder, profile)
        .push("client-store.sqlite")
        .ensure_parent_exists()
        .await?;
    ClientStore::open_encrypted(path, key).await
}

pub(super) async fn save_profile(folder: &Path, profile: Uuid, file: &ProfileFile) -> Result<()> {
    let path = profile_dir(folder, profile)
        .push("profile.json")
        .ensure_parent_exists()
        .await?;
    let json = serde_json::to_string_pretty(file)?;
    tokio::fs::write(path, json).await?;
    Ok(())
}

pub(super) async fn load_profile(folder: &Path, profile: Uuid) -> Result<Option<ProfileFile>> {
    let path = profile_dir(folder, profile).push("profile.json");
    match tokio::fs::read_to_string(path).await {
        Ok(json) => Ok(Some(serde_json::from_str(&json)?)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}
