mod files;
pub mod first_connect;
pub mod persistent;
pub mod warnings;

pub use first_connect::first_connect;
#[cfg(feature = "testing")]
pub use first_connect::first_connect_in_folder;

pub enum Message {
    TrustStore(SubscriptionUpdate),
    Persistent(persistent::Update),
    ConnectionClosed,
    PhaseChanged(ConnectionPhase),
}

pub enum ConnectionMessage {
    Upstream(DirectConnection),
    Forward(Message),
    Error(anyhow::Error),
}

use std::path::Path;

use anyhow::{Context, Result};
use secrecy::SecretSlice;
use svalin_pki::trust_store::TrustStore;
use svalin_pki::trust_store::reader::TrustStoreReader;
use svalin_pki::trust_store::writer::TrustStoreWriter;
use svalin_pki::{
    ArgonParams, CertificateType, Credential, EncryptionKey, Limit, TrustStoreVerifier, Verifier,
};
use svalin_rpc::rpc::client::RpcClient;
use svalin_rpc::rpc::connection::{Connection, direct_connection::DirectConnection};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::shared::commands::get_user_credentials::GetUserCredential;
use crate::shared::commands::subscribe_trust_store::{
    SubscribeTrustStore, Update as SubscriptionUpdate,
};
use crate::store::client_store::ClientStore;

pub enum ProfileHealth {
    Healthy,
    TrustStoreMismatch,
}

pub struct ProfileState {
    id: Uuid,
    health: ProfileHealth,
    connection_info: ConnectionInfo,
    connection_state: ConnectionState,
    client_store: ClientStore,
    trust_store: TrustStoreWriter,
    persistent: persistent::State,
    warnings: warnings::State,
}

impl ProfileState {
    #[cfg(feature = "testing")]
    pub fn id(&self) -> Uuid {
        self.id
    }

    #[cfg(feature = "testing")]
    pub async fn close(self) {
        if let ConnectionState::Active { cancel, .. } = &self.connection_state {
            cancel.cancel();
        }
        self.client_store.close_handle().close().await;
    }

    pub fn connect(&mut self) -> Result<mpsc::Receiver<Message>> {
        if matches!(self.health, ProfileHealth::TrustStoreMismatch) {
            anyhow::bail!("trust store mismatch, unlock the profile again");
        }
        if !matches!(self.connection_state, ConnectionState::Disconnected) {
            anyhow::bail!("already connecting");
        }

        let cancel = CancellationToken::new();
        self.connection_state = ConnectionState::Active {
            cancel: cancel.clone(),
            phase: ConnectionPhase::Connecting,
        };

        let (conn_send, conn_recv) = mpsc::channel::<ConnectionMessage>(20);
        let (super_send, super_recv) = mpsc::channel::<Message>(20);

        tokio::spawn(connection_closer(conn_recv, super_send, cancel.clone()));
        tokio::spawn(connect_internal(
            conn_send,
            self.connection_info.clone(),
            cancel,
            self.trust_store.reader(),
            self.client_store.clone(),
        ));

        Ok(super_recv)
    }

    pub fn update(&mut self, update: Message) -> Result<()> {
        if !matches!(self.health, ProfileHealth::Healthy) {
            return Ok(());
        }

        match update {
            Message::TrustStore(SubscriptionUpdate::Block(block)) => {
                self.trust_store.apply(block);
                let devices = self.persistent.update_from_trust_store(
                    self.trust_store.as_reader(),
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
            Message::TrustStore(SubscriptionUpdate::Ready(digest)) => {
                // Only the dispatcher enables real-time checks so reconnects can replay older blocks.
                let local_digest = self.trust_store.as_reader().digest();
                if local_digest != digest {
                    self.health = ProfileHealth::TrustStoreMismatch;
                    tracing::error!(
                        ?local_digest,
                        subscription_digest = ?digest,
                        "trust store digest mismatch after initial sync"
                    );
                    if let ConnectionState::Active { cancel, .. } = &self.connection_state {
                        cancel.cancel();
                    }
                    self.connection_state = ConnectionState::Disconnected;
                }
            }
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
            }
        }
        Ok(())
    }
}

async fn connection_closer(
    mut connection_recv: mpsc::Receiver<ConnectionMessage>,
    super_send: mpsc::Sender<Message>,
    cancel: CancellationToken,
) {
    let mut upstream = None;
    loop {
        tokio::select! {
            _ = super_send.closed() => {
                cancel.cancel();
                break;
            }
            _ = cancel.cancelled() => break,
            message = connection_recv.recv() => match message {
                Some(ConnectionMessage::Upstream(connection)) => upstream = Some(connection),
                Some(ConnectionMessage::Forward(message)) => {
                    if let Err(err) = super_send.send(message).await {
                        tracing::error!(%err, "failed to forward connection message");
                    }
                }
                Some(ConnectionMessage::Error(err)) => {
                    tracing::error!(?err, "connection failed");
                    cancel.cancel();
                    break;
                }
                None => break,
            },
        }
    }

    let drain = async {
        if let Err(err) = super_send
            .send(Message::PhaseChanged(ConnectionPhase::Disconnecting))
            .await
        {
            tracing::error!(%err, "failed to send Disconnecting");
        }

        while let Some(message) = connection_recv.recv().await {
            match message {
                ConnectionMessage::Upstream(connection) => upstream = Some(connection),
                ConnectionMessage::Forward(message) => {
                    if let Err(err) = super_send.send(message).await {
                        tracing::error!(%err, "failed to forward connection message");
                    }
                }
                ConnectionMessage::Error(err) => {
                    tracing::error!(?err, "connection failed during shutdown");
                }
            }
        }
    };

    if tokio::time::timeout(std::time::Duration::from_secs(5), drain).await.is_err() {
        tracing::error!("timed out draining connection messages");
    }

    if let Some(connection) = upstream {
        connection.close(0u32.into(), b"graceful shutdown, goodbye");
    }

    if let Err(err) = super_send.send(Message::ConnectionClosed).await {
        tracing::error!(%err, "failed to send ConnectionClosed");
    }
}

async fn connect_internal(
    send: mpsc::Sender<ConnectionMessage>,
    connection_info: ConnectionInfo,
    cancel: CancellationToken,
    trust_store: TrustStoreReader,
    client_store: ClientStore,
) {
    async fn start_connection(
        send: mpsc::Sender<ConnectionMessage>,
        connection_info: ConnectionInfo,
        cancel: CancellationToken,
        trust_store: TrustStoreReader,
        client_store: ClientStore,
    ) -> Result<()> {
        let rpc = RpcClient::connect(
            &connection_info.upstream_address,
            Some(&connection_info.device_credential),
            TrustStoreVerifier::new(trust_store.clone())
                .server_only()
                .to_tls_verifier(),
            cancel.clone(),
        )
        .await?;

        send.send(ConnectionMessage::Upstream(rpc.upstream_connection()))
            .await
            .map_err(|_| anyhow::anyhow!("connection closer stopped during connect"))?;

        send.send(ConnectionMessage::Forward(Message::PhaseChanged(
            ConnectionPhase::SynchronizingTrustStore,
        )))
        .await
        .map_err(|_| anyhow::anyhow!("connection closer stopped before trust store sync"))?;

        let trust_store_snapshot = trust_store.snapshot();
        let (subscription_send, mut subscription_recv) = mpsc::channel::<SubscriptionUpdate>(16);
        let subscription = SubscribeTrustStore::new(
            trust_store_snapshot,
            client_store.transaction_store().clone(),
            subscription_send,
            cancel.clone(),
        );
        let upstream = rpc.upstream_connection();
        let error_send = send.clone();
        tokio::spawn(async move {
            if let Err(err) = upstream.dispatch(subscription).await {
                if let Err(err) = error_send.send(ConnectionMessage::Error(err.into())).await {
                    tracing::error!(?err, "failed to report trust store subscription failure");
                }
            }
        });

        let (ready_send, ready_recv) = oneshot::channel();
        let forward_send = send.clone();
        tokio::spawn(async move {
            let mut ready_send = Some(ready_send);
            while let Some(update) = subscription_recv.recv().await {
                let ready = matches!(update, SubscriptionUpdate::Ready(_));
                let message = ConnectionMessage::Forward(Message::TrustStore(update));
                if let Err(err) = forward_send.send(message).await {
                    tracing::error!(%err, "failed to forward trust store update");
                    break;
                }
                if ready {
                    if let Some(sender) = ready_send.take() {
                        let _ = sender.send(());
                    }
                }
            }
        });

        ready_recv
            .await
            .context("trust store subscription ended before initial sync completed")?;

        send.send(ConnectionMessage::Forward(Message::PhaseChanged(
            ConnectionPhase::LoadingUserCredential,
        )))
        .await
        .map_err(|_| anyhow::anyhow!("connection closer stopped before loading user credential"))?;

        let response = rpc.upstream_connection().dispatch(GetUserCredential).await?;
        let key = response
            .params
            .derive_encryption_key(connection_info.password)
            .await?;
        let user_credential = response.credential.decrypt(&key)?;

        send.send(ConnectionMessage::Forward(Message::PhaseChanged(
            ConnectionPhase::StartingBackgroundJobs,
        )))
        .await
        .map_err(|_| anyhow::anyhow!("connection closer stopped before starting background jobs"))?;

        // TODO: Initialize and spawn the remaining background jobs.

        send.send(ConnectionMessage::Forward(Message::PhaseChanged(
            ConnectionPhase::Connected {
                client: rpc,
                credential: user_credential,
            },
        )))
        .await
        .map_err(|_| anyhow::anyhow!("connection closer stopped before reporting Connected"))?;

        Ok(())
    }

    let result = start_connection(
        send.clone(),
        connection_info,
        cancel.clone(),
        trust_store,
        client_store,
    )
    .await;
    if let Err(err) = result {
        cancel.cancel();
        if let Err(err) = send.send(ConnectionMessage::Error(err)).await {
            tracing::error!(?err, "failed to report connection startup failure");
        }
    }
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
    Connected {
        client: RpcClient,
        credential: Credential,
    },
    Disconnecting,
}

#[derive(Clone)]
pub struct ConnectionInfo {
    device_credential: Credential,
    upstream_address: String,
    password: SecretSlice<u8>,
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
        health: ProfileHealth::Healthy,
        connection_info,
        connection_state: ConnectionState::Disconnected,
        client_store,
        trust_store,
        persistent,
        warnings,
    })
}
