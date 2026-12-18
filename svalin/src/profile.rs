mod connection;
mod device;
mod files;
pub mod first_connect;
pub mod persistent;
mod server;
pub mod trust_store_client;
pub mod warnings;

pub use first_connect::first_connect;
#[cfg(feature = "testing")]
pub use first_connect::first_connect_in_folder;
pub use server::Server;

pub enum Message {
    TrustStoreLoaded(TrustStoreReader),
    TrustStoreReady,
    TrustStoreUpdated,
    Persistent(persistent::Update),
    ConnectionClosed,
    PhaseChanged(ConnectionPhase),
}

use std::path::Path;

use anyhow::{Context, Result};
use secrecy::SecretSlice;
use svalin_pki::secure_chain::BlockDigest;
use svalin_pki::trust_store::TrustStore;
use svalin_pki::trust_store::reader::TrustStoreReader;
use svalin_pki::trust_store::writer::TrustStoreWriter;
use svalin_pki::{
    ArgonParams, CertificateType, Credential, EncryptionKey, SpkiHash, TrustStoreVerifier, Verifier,
};
use svalin_rpc::rpc::client::RpcClient;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use trust_store_client::TrustStoreClient;
use uuid::Uuid;

use crate::store::client_store::ClientStore;

pub struct ProfileState {
    id: Uuid,
    connection_info: ConnectionInfo,
    connection_state: ConnectionState,
    client_store: ClientStore,
    trust_store: TrustStoreReader,
    persistent: persistent::State,
    warnings: warnings::State,
}

pub struct Device<'a>(&'a ProfileState, SpkiHash);

#[derive(Clone)]
pub struct ConnectionInfo {
    device_credential: Credential,
    upstream_address: String,
    password: SecretSlice<u8>,
}

pub enum ConnectionState {
    Disconnected,
    Active {
        cancel: CancellationToken,
        phase: ConnectionPhase,
    },
}

pub enum ConnectionPhase {
    Connecting,
    SynchronizingTrustStore,
    LoadingUserCredential,
    StartingBackgroundJobs,
    Connected(Connected),
    Disconnecting,
}

pub struct Connected {
    client: RpcClient,
    credential: Credential,
    trust_store_updates: broadcast::Sender<BlockDigest>,
}

impl Connected {
    fn trust_store_client(&self, reader: TrustStoreReader) -> TrustStoreClient {
        TrustStoreClient::new(
            self.client.upstream_connection(),
            reader,
            self.credential.clone(),
            self.trust_store_updates.subscribe(),
        )
    }
}

impl ProfileState {
    pub fn server(&self) -> Server<'_> {
        Server(self)
    }

    pub fn device(&self, hash: SpkiHash) -> Device<'_> {
        Device(self, hash)
    }

    #[cfg(feature = "testing")]
    pub fn id(&self) -> Uuid {
        self.id
    }

    pub async fn close(self) {
        if let ConnectionState::Active { cancel, .. } = &self.connection_state {
            cancel.cancel();
        }
        self.client_store.close_handle().close().await;
    }

    fn connected(&self) -> Option<&Connected> {
        match &self.connection_state {
            ConnectionState::Active {
                phase: ConnectionPhase::Connected(connected),
                ..
            } => Some(connected),
            _ => None,
        }
    }

    pub fn trust_store_client(&self) -> Option<TrustStoreClient> {
        Some(
            self.connected()?
                .trust_store_client(self.trust_store.clone()),
        )
    }

    pub fn connect(&mut self) -> Result<mpsc::Receiver<Message>> {
        if !matches!(self.connection_state, ConnectionState::Disconnected) {
            anyhow::bail!("already connecting");
        }

        let cancel = CancellationToken::new();
        self.connection_state = ConnectionState::Active {
            cancel: cancel.clone(),
            phase: ConnectionPhase::Connecting,
        };

        Ok(connection::start(
            self.connection_info.clone(),
            self.client_store.clone(),
            cancel,
        ))
    }

    pub fn update(&mut self, update: Message) -> Result<()> {
        match update {
            Message::TrustStoreLoaded(reader) => self.trust_store = reader,
            Message::TrustStoreReady | Message::TrustStoreUpdated => self.refresh_devices(),
            Message::Persistent(update) => {
                let device = self.persistent.update(update);
                self.warnings
                    .update_device_warnings(&self.persistent, &device);
            }
            Message::PhaseChanged(next) => {
                if let ConnectionState::Active { phase, .. } = &mut self.connection_state {
                    *phase = next;
                }
            }
            Message::ConnectionClosed => {
                self.connection_state = ConnectionState::Disconnected;
                // Sync may have applied blocks before it failed.
                self.refresh_devices();
            }
        }
        Ok(())
    }

    fn refresh_devices(&mut self) {
        let devices = self.persistent.update_from_trust_store(
            &self.trust_store,
            self.connection_info
                .device_credential
                .certificate()
                .issuer(),
        );
        for device in devices {
            self.warnings
                .update_device_warnings(&self.persistent, &device);
        }
    }
}

async fn add(
    name: String,
    username: String,
    upstream_address: String,
    password: SecretSlice<u8>,
    device_credential: Credential,
    trust_store: TrustStore,
) -> Result<ProfileState> {
    add_internal(
        files::data_dir()?.as_path(),
        name,
        username,
        upstream_address,
        password,
        device_credential,
        trust_store,
    )
    .await
}

#[cfg(feature = "testing")]
pub async fn add_in_folder(
    folder: &Path,
    name: String,
    username: String,
    upstream_address: String,
    password: SecretSlice<u8>,
    device_credential: Credential,
    trust_store: TrustStore,
) -> Result<ProfileState> {
    add_internal(
        folder,
        name,
        username,
        upstream_address,
        password,
        device_credential,
        trust_store,
    )
    .await
}

async fn add_internal(
    folder: &Path,
    name: String,
    username: String,
    upstream_address: String,
    password: SecretSlice<u8>,
    device_credential: Credential,
    trust_store: TrustStore,
) -> Result<ProfileState> {
    let key_params = ArgonParams::strong();
    let (credential_key, database_key) = derive_profile_keys(&key_params, password.clone()).await?;
    let encrypted_device_credential = device_credential.export(&credential_key)?;

    let profile = Uuid::new_v4();
    let client_store = files::open_db(folder, profile, &database_key).await?;
    client_store
        .transaction_store()
        .store_checkpoint(&trust_store.export())
        .await?;

    let connection_info = ConnectionInfo {
        device_credential,
        upstream_address: upstream_address.clone(),
        password,
    };
    let trust_store = TrustStoreWriter::from_trust_store(trust_store);
    let state = initialize(profile, connection_info, client_store, trust_store).await?;

    let file = files::ProfileFile {
        name,
        username,
        upstream_address,
        key_params,
        device_credential: encrypted_device_credential,
    };
    files::save_profile(folder, profile, &file).await?;
    Ok(state)
}

async fn derive_profile_keys(
    params: &ArgonParams,
    password: SecretSlice<u8>,
) -> Result<(EncryptionKey, EncryptionKey)> {
    let master = params.derive_encryption_key(password).await?;
    let credential_key = master.hkdf(b"credential")?;
    let database_key = master.hkdf(b"database")?;
    Ok((credential_key, database_key))
}

pub async fn unlock(profile: Uuid, password: SecretSlice<u8>) -> Result<ProfileState> {
    unlock_internal(files::data_dir()?.as_path(), profile, password).await
}

#[cfg(feature = "testing")]
pub async fn unlock_in_folder(
    folder: &Path,
    profile: Uuid,
    password: SecretSlice<u8>,
) -> Result<ProfileState> {
    unlock_internal(folder, profile, password).await
}

async fn unlock_internal(
    folder: &Path,
    profile: Uuid,
    password: SecretSlice<u8>,
) -> Result<ProfileState> {
    let file = files::load_profile(folder, profile)
        .await?
        .context("Profile not found")?;

    let (credential_key, database_key) =
        derive_profile_keys(&file.key_params, password.clone()).await?;
    let device_credential = file.device_credential.decrypt(&credential_key)?;
    let client_store = files::open_db(folder, profile, &database_key).await?;

    let connection_info = ConnectionInfo {
        device_credential,
        upstream_address: file.upstream_address,
        password,
    };

    let trust_store = client_store.transaction_store().read_trust_store().await?;

    initialize(profile, connection_info, client_store, trust_store).await
}

async fn initialize(
    id: Uuid,
    connection_info: ConnectionInfo,
    client_store: ClientStore,
    trust_store: TrustStoreWriter,
) -> Result<ProfileState> {
    let certificate = connection_info.device_credential.certificate();
    anyhow::ensure!(
        certificate.certificate_type() == CertificateType::UserSession,
        "expected a user session certificate"
    );
    TrustStoreVerifier::new(trust_store.reader())
        .verify_known_certificate(
            certificate.as_unverified(),
            svalin_pki::get_current_timestamp(),
        )
        .await?;

    let mut persistent = client_store.load_persistent().await?;
    let devices = persistent.update_from_trust_store(trust_store.as_reader(), certificate.issuer());

    let mut warnings = warnings::State::new();
    for device in devices {
        warnings.update_device_warnings(&persistent, &device);
    }

    Ok(ProfileState {
        id,
        connection_info,
        connection_state: ConnectionState::Disconnected,
        client_store,
        trust_store: trust_store.reader(),
        persistent,
        warnings,
    })
}
