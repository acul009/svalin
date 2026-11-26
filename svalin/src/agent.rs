use std::{sync::Arc, time::Duration};

use crate::shared::commands::subscribe_trust_store::{
    SubscribeTrustStore, Update as TrustStoreUpdate,
};
use crate::store::agent_store::AgentStore;
use anyhow::{Context, Result, anyhow};
use openmls_sqlx_storage::SqliteStorageProvider;
use serde::{Deserialize, Serialize};
use svalin_pki::trust_store::writer::TrustStoreWriter;
use svalin_pki::{
    EncryptedCredential, ExactVerififier, TrustStoreVerifier, UnverifiedCertificate, Verifier,
    get_current_timestamp, mls::provider::MessagePackCodec,
};
use svalin_rpc::{
    commands::{deauthenticate::DeauthenticateHandler, e2e::E2EHandler, ping::PingHandler},
    rpc::{
        client::RpcClient,
        command::handler::HandlerCollection,
        connection::{Connection, ServeableConnectionBase},
    },
};
use tokio::sync::{mpsc, oneshot};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::instrument;

mod init;
mod mls;

pub use init::init;
pub use mls::MlsAction;

use crate::shared::commands::{
    recreate_device_group::RecreateDeviceGroupHandler, terminal::RemoteTerminalHandler,
    update_agent::UpdateAgentHandler,
};
use crate::shared::join_agent::AgentInitPayload;
use crate::util::key_storage::KeySource;
use crate::util::location::{Location, LocationError};
use crate::{
    client::tunnel_manager::tcp::TcpForwardHandler,
    message_streaming::agent::AgentMessageDispatcher,
};
use crate::{
    installer,
    shared::commands::{
        realtime_status::RealtimeStatusHandler, request_system_report::RequestSystemReportHandler,
    },
};
use crate::{
    message_streaming::agent::AgentMessageReceiver,
    permissions::default_permission_handler::DefaultPermissionHandler,
};
use crate::{mls::MlsAgent, remote_key_retriever::RemoteKeyRetriever};

#[instrument]
pub async fn run(cancel: CancellationToken, profile: &str) -> Result<()> {
    cleanup_on_start().await.context("error cleaning up")?;

    tracing::trace!("opening agent configuration");

    let config = get_config(profile)
        .await
        .context("error loading config")?
        .ok_or_else(|| anyhow!("agent is not yet initialized"))?;

    // tracing::trace!("decrypting agent credentials");

    let credentials = config
        .key_source
        .decrypt_credentials(config.encrypted_credentials)
        .await
        .context("error decrypting credentials")?;

    // tracing::trace!("building upstream verifier");
    let root_certificate = config
        .root_certificate
        .use_as_root()
        .context("error establishing root")?;

    let upstream_certificate = config
        .upstream_certificate
        .verify_signature(&root_certificate, get_current_timestamp())
        .context("error verifying upstream certificate")?;

    let verifier = ExactVerififier::new(upstream_certificate).to_tls_verifier();

    tracing::trace!("trying to connect to server");

    let rpc = RpcClient::connect(
        &config.upstream_address,
        Some(&credentials),
        verifier,
        cancel.clone(),
    )
    .await
    .context("error connecting rpc")?;

    tracing::info!("connected to server");

    let tasks = TaskTracker::new();

    let agent_store = open_agent_store(profile).await?;
    let trust_store = agent_store.transaction_store().read_trust_store().await?;
    let trust_store_reader = trust_store.reader();
    update_trust_store(
        trust_store,
        agent_store.transaction_store().clone(),
        rpc.upstream_connection(),
        cancel.clone(),
        &tasks,
    )
    .await
    .context("error updating trust store")?;
    let trust_store = trust_store_reader;

    let storage_provider = open_mls_store(profile)
        .await
        .context("error opening mls store")?;

    let key_retriever = RemoteKeyRetriever::new(rpc.upstream_connection(), trust_store.clone());

    let verifier = TrustStoreVerifier::new(trust_store);

    let mls = Arc::new(
        MlsAgent::new(
            credentials.clone(),
            storage_provider,
            key_retriever,
            verifier.clone(),
        )
        .await
        .context("error creating mls agent")?,
    );

    let permission_handler = DefaultPermissionHandler::new(root_certificate.clone());

    let e2e_commands = HandlerCollection::new(permission_handler.clone());

    let (mls_actions, mls_action_receiver) = mpsc::channel(16);
    let (messager_handle, message_dispatcher) = AgentMessageDispatcher::new();

    e2e_commands
        .chain()
        .await
        .add(PingHandler)
        .add(RealtimeStatusHandler)
        .add(RemoteTerminalHandler)
        .add(TcpForwardHandler)
        .add(UpdateAgentHandler::new())
        .add(RecreateDeviceGroupHandler {
            actions: mls_actions.clone(),
        })
        .add(RequestSystemReportHandler {
            actions: mls_actions,
        });

    let public_commands = HandlerCollection::new(permission_handler.clone());

    public_commands.chain().await.add(E2EHandler::new(
        credentials.clone(),
        e2e_commands,
        verifier.to_tls_verifier(),
    ));

    let server_commands = HandlerCollection::new(permission_handler);

    server_commands
        .chain()
        .await
        .add(DeauthenticateHandler::new(public_commands));

    tracing::trace!("Starting agent background tasks");

    let connection = rpc.upstream_connection();
    tasks.spawn(async move {
        if let Err(err) = connection.dispatch(message_dispatcher).await {
            tracing::error!("Failed to dispatch messages: {err}");
        }
    });

    let receiver = AgentMessageReceiver {
        cancel: cancel.clone(),
        mls: mls.clone(),
        sender: messager_handle.clone(),
    };

    let connection = rpc.upstream_connection();
    tasks.spawn(async move {
        if let Err(err) = connection.dispatch(receiver).await {
            tracing::error!("Failed to receive messages: {err}");
        }
    });

    let connection = rpc.upstream_connection();
    let cancel2 = cancel.clone();
    tasks.spawn(async move {
        tracing::trace!("Agent will now start serving requests");
        if let Err(err) = rpc.serve(server_commands).await {
            tracing::error!("Failed to serve requests: {err}");
            cancel2.cancel();
        }
    });

    mls::ensure_group_exists(&mls, &messager_handle).await?;

    tasks.spawn(mls::run_mls_worker(
        mls,
        messager_handle,
        cancel.clone(),
        mls_action_receiver,
    ));

    cancel.cancelled().await;
    tasks.close();
    // TODO: add timeout with error message
    tokio::time::timeout(Duration::from_secs(3), tasks.wait()).await?;

    ServeableConnectionBase::close(&connection).await;

    Ok(())
}

/// This function uses the given connection to download updates for the Trust Store.
/// It will return once all current updates have been downloaded and applied,
/// but it will continue to download and apply updates in a background task.
pub async fn update_trust_store(
    trust_store: TrustStoreWriter,
    store: Arc<crate::store::trust_store_transaction_store::TrustStoreTransactionStore>,
    connection: impl Connection + 'static,
    cancel: CancellationToken,
    task_tracker: &TaskTracker,
) -> anyhow::Result<()> {
    let (ready_send, ready_recv) = oneshot::channel();
    let (updates_send, mut updates_recv) = mpsc::channel(16);
    let snapshot = trust_store.as_reader().snapshot();
    let subscriber = SubscribeTrustStore::new(snapshot, store, updates_send, cancel);

    task_tracker.spawn(async move {
        if let Err(err) = connection.dispatch(subscriber).await {
            tracing::error!("Error updating trust store: {:#}\n{:?}", err, err);
        }
    });

    task_tracker.spawn(async move {
        let mut trust_store = trust_store;
        let mut ready_send = Some(ready_send);
        while let Some(update) = updates_recv.recv().await {
            match update {
                TrustStoreUpdate::Block(block) => trust_store.apply(block),
                TrustStoreUpdate::Ready(digest) => {
                    if digest != trust_store.as_reader().digest() {
                        tracing::error!(
                            "Trust store digest mismatch after initial synchronization"
                        );
                        break;
                    }
                    trust_store.enable_real_time_ratchet();
                    if let Some(ready_send) = ready_send.take() {
                        let _ = ready_send.send(());
                    }
                }
            }
        }
    });

    ready_recv.await?;

    Ok(())
}

async fn cleanup_on_start() -> anyhow::Result<()> {
    tracing::trace!("deleting temp files");
    let temp_dir = temp_dir()?;
    if tokio::fs::try_exists(&temp_dir).await.unwrap_or(false) {
        tokio::fs::remove_dir_all(&temp_dir).await?;
    }

    if let Err(err) = installer::cleanup_old_installations().await {
        tracing::error!("unable to cleanup old installations:\n{err:#}");
    }

    Ok(())
}

pub async fn init_with(data: AgentInitPayload, profile: &str) -> Result<()> {
    let key_source = KeySource::generate_builtin()?;

    let config = AgentConfig {
        root_certificate: data.root.to_unverified(),
        upstream_certificate: data.upstream.to_unverified(),
        encrypted_credentials: key_source.encrypt_credential(&data.credentials).await?,
        upstream_address: data.address,
        key_source,
    };

    if get_config(profile).await?.is_some() {
        return Err(anyhow!("Agent configuration already exists"));
    }

    let store = open_agent_store(profile).await?;
    store
        .transaction_store()
        .store_checkpoint(&data.trust_store)
        .await?;

    save_config(&config, profile).await?;

    Ok(())
}

pub fn data_dir(profile: &str) -> Result<Location, LocationError> {
    Ok(Location::system_data_dir()?.push("agent").push(profile))
}

pub fn temp_dir() -> Result<Location, LocationError> {
    Ok(Location::system_temp_dir()?.push("svalin-agent"))
}

fn config_path(profile: &str) -> Result<Location, LocationError> {
    Ok(data_dir(profile)?.push("config.json"))
}

async fn get_config(profile: &str) -> Result<Option<AgentConfig>> {
    let location = config_path(profile)?;
    if tokio::fs::try_exists(&location).await? {
        let config = tokio::fs::read(&location).await?;
        Ok(Some(serde_json::from_slice(&config)?))
    } else {
        Ok(None)
    }
}

async fn open_agent_store(profile: &str) -> Result<AgentStore> {
    let location = data_dir(profile)?
        .push("agent-store.sqlite")
        .ensure_parent_exists()
        .await?;
    Ok(AgentStore::open(location).await?)
}

fn mls_db_path(profile: &str) -> Result<Location, LocationError> {
    Ok(data_dir(profile)?.push("mls-store.sqlite"))
}

async fn open_mls_store(
    profile: &str,
) -> Result<SqliteStorageProvider<MessagePackCodec>, OpenMlsStoreError> {
    let location = mls_db_path(profile)?;

    let path = location
        .as_path()
        .to_str()
        .ok_or_else(|| OpenMlsStoreError::LocationBroken)?;

    Ok(SqliteStorageProvider::open(path).await?)
}

async fn save_config(config: &AgentConfig, profile: &str) -> Result<()> {
    let location = config_path(profile)?.ensure_parent_exists().await?;
    let config = serde_json::to_vec_pretty(config)?;
    tokio::fs::write(&location, config).await?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct AgentConfig {
    upstream_address: String,
    upstream_certificate: UnverifiedCertificate,
    root_certificate: UnverifiedCertificate,
    encrypted_credentials: EncryptedCredential,
    key_source: KeySource,
}

#[derive(Debug, thiserror::Error)]
pub enum CreateMlsStoreError {
    #[error("found an existing mls data store")]
    AlreadyExists,
    #[error("error getting store location: {0}")]
    LocationError(#[from] LocationError),
    #[error("io error: {0}")]
    IoError(#[from] std::io::Error),
    #[error("location did not give valid UTF-8 string")]
    LocationBroken,
}

#[derive(Debug, thiserror::Error)]
pub enum OpenMlsStoreError {
    #[error("error getting store location: {0}")]
    LocationError(#[from] LocationError),
    #[error("io error: {0}")]
    IoError(#[from] std::io::Error),
    #[error("location did not give valid UTF-8 string")]
    LocationBroken,
    #[error("sqlx error: {0}")]
    StoreError(#[from] openmls_sqlx_storage::Error),
}
