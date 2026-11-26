pub mod persistent;
pub mod warnings;

pub enum Update {
    TrustStore(CheckedBlock<svalin_pki::trust_store::Transaction>),
    TrustStoreReady(ChainDigest),
    Persistent(persistent::Update),
    ConnectionState(ConnectionState),
}

use anyhow::{Context, Result};
use secrecy::SecretSlice;
use svalin_pki::secure_chain::{ChainDigest, CheckedBlock};
use svalin_pki::trust_store::reader::TrustStoreReader;
use svalin_pki::trust_store::writer::TrustStoreWriter;
use svalin_pki::{Credential, TrustStoreVerifier, Verifier};
use svalin_rpc::rpc::client::RpcClient;
use svalin_rpc::rpc::connection::Connection;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::client::Profile;
use crate::shared::commands::get_user_credentials::GetUserCredential;
use crate::shared::commands::subscribe_trust_store::{
    SubscribeTrustStore, Update as SubscriptionUpdate,
};
use crate::store::client_store::ClientStore;
use crate::util::location::{Location, LocationError};

pub struct ProfileState {
    connection_info: ConnectionInfo,
    connection_state: ConnectionState,
    client_store: ClientStore,
    trust_store: TrustStoreWriter,
    persistent: persistent::State,
    warnings: warnings::State,
}

impl ProfileState {
    pub fn connect(&mut self, send: mpsc::Sender<Update>) -> Result<()> {
        if !matches!(self.connection_state, ConnectionState::Disconnected) {
            anyhow::bail!("already connecting");
        }
        let cancel = CancellationToken::new();
        self.connection_state = ConnectionState::Connecting(cancel.clone());

        let connection_info = self.connection_info.clone();
        let trust_store = self.trust_store.reader();
        let client_store = self.client_store.clone();
        tokio::spawn(async move {
            let result = connect_internal_1(
                send.clone(),
                connection_info,
                cancel,
                trust_store,
                client_store,
            )
            .await;
            if let Err(err) = result {
                tracing::error!("connection failed: {err:?}");
                let _ = send
                    .send(Update::ConnectionState(ConnectionState::Disconnected))
                    .await;
            }
        });

        todo!()
    }

    pub fn update(&mut self, update: Update) -> Result<()> {
        match update {
            Update::TrustStore(block) => {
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
            Update::Persistent(update) => {
                let device = self.persistent.update(update);
                self.warnings
                    .update_device_warnings(&self.persistent, &device);
            }
            Update::ConnectionState(state) => {
                self.connection_state = state;
            }
            Update::TrustStoreReady(_digest) => {
                todo!()
            }
        }
        Ok(())
    }
}

async fn connect_internal_1(
    send: mpsc::Sender<Update>,
    connection_info: ConnectionInfo,
    cancel: CancellationToken,
    trust_store: TrustStoreReader,
    client_store: ClientStore,
) -> Result<()> {
    let connection_info = connection_info;
    let trust_store_snapshot = trust_store.snapshot();
    let rpc = RpcClient::connect(
        &connection_info.upstream_address,
        Some(&connection_info.device_credential),
        TrustStoreVerifier::new(trust_store).to_tls_verifier(),
        cancel.clone(),
    )
    .await?;

    let (subscription_send, mut subscription_recv) = mpsc::channel(16);
    tokio::spawn(async move {
        while let Some(update) = subscription_recv.recv().await {
            let update = match update {
                SubscriptionUpdate::Block(block) => Update::TrustStore(block),
                SubscriptionUpdate::Ready(digest) => Update::TrustStoreReady(digest),
            };
            if send.send(update).await.is_err() {
                break;
            }
        }
    });

    // This function already runs in its own Tokio task, so we can await the subscription here.
    rpc.upstream_connection()
        .dispatch(SubscribeTrustStore::new(
            trust_store_snapshot,
            client_store.transaction_store().clone(),
            subscription_send,
            cancel,
        ))
        .await?;
    Ok(())
}

pub enum ConnectionState {
    Connecting(CancellationToken),
    UpdatingTrustStore(CancellationToken),
    Disconnected,
}

#[derive(Clone)]
pub struct ConnectionInfo {
    device_credential: Credential,
    upstream_address: String,
    password: SecretSlice<u8>,
}

pub async fn unlock(profile_name: &str, password: SecretSlice<u8>) -> Result<ProfileState> {
    let profile = get_profile(profile_name)
        .await?
        .context("Profile not found")?;

    let key = profile
        .local_credential_params
        .derive_encryption_key(password.clone())
        .await?;
    let device_credential = profile.device_credential.decrypt(&key)?;

    let connection_info = ConnectionInfo {
        device_credential,
        upstream_address: profile.upstream_address,
        password,
    };

    let profile_dir = profile_dir(profile_name).await?;
    let client_db_path = profile_dir.clone().push("client-store.sqlite");
    let client_store = ClientStore::open(client_db_path).await?;

    let trust_store = client_store.transaction_store().read_trust_store().await?;

    let mut persistent = persistent::State::default();
    let devices = persistent.update_from_trust_store(
        trust_store.as_reader(),
        connection_info.device_credential.certificate().issuer(),
    );

    let mut warnings = warnings::State::new();
    for device in devices {
        warnings.update_device_warnings(&persistent, &device);
    }

    Ok(ProfileState {
        connection_info,
        connection_state: ConnectionState::Disconnected,
        client_store,
        trust_store,
        persistent,
        warnings,
    })
}

async fn data_dir() -> Result<Location, LocationError> {
    Location::user_data_dir()?
        .push("client")
        .ensure_parent_exists()
        .await
}

async fn profile_dir(profile_name: &str) -> Result<Location> {
    Ok(data_dir().await?.push(profile_name.replace(":", "+")))
}

async fn get_profile(profile_name: &str) -> Result<Option<Profile>> {
    let location = profile_dir(profile_name).await?.push("profile.json");

    if tokio::fs::try_exists(&location).await? {
        let json = tokio::fs::read_to_string(location).await?;
        let profile = serde_json::from_str(&json)?;

        Ok(Some(profile))
    } else {
        Ok(None)
    }
}
