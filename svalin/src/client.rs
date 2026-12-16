use std::fmt::Debug;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{Result, anyhow};

// pub mod add_agent;
pub mod device;
// mod first_connect;
// mod profile;
pub mod state;
pub mod tunnel_manager;

use crate::client::tunnel_manager::TunnelManager;
use crate::store::client_store::ClientStore;
// pub use first_connect::*;
// pub use profile::ProfileInfo;
// pub(crate) use profile::Profile;
use svalin_pki::trust_store::TrustStore;
use svalin_pki::{
    Certificate, Credential, RootCertificate, SpkiHash, TrustStoreVerifier, UnverifiedCertificate,
};
use svalin_rpc::commands::ping::Ping;
use svalin_rpc::rpc::client::RpcClient;
use svalin_rpc::rpc::connection::Connection;
use tokio::sync::{broadcast, mpsc};
use tokio::time::error::Elapsed;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::client::device::DeviceHandle;
use crate::client::state::{ClientState, Update};
use crate::message_streaming::MessageFromClient;
use crate::message_streaming::client::{ClientMessageDispatcherHandle, ClientStateHandle};
use crate::shared::commands::list_user_sessions::ListUserSessions;
use crate::shared::commands::update_mls::MlsUpdate;

pub struct Client {
    rpc: RpcClient,
    _upstream_address: String,
    upstream_certificate: Certificate,
    root_certificate: RootCertificate,
    user_credential: Credential,
    device_credential: Credential,
    trust_store: Arc<RwLock<TrustStore>>,
    store: Arc<ClientStore>,
    tunnel_manager: TunnelManager,
    message_sender: ClientMessageDispatcherHandle,
    state_handle: ClientStateHandle,
    background_tasks: TaskTracker,
    cancel: CancellationToken,
    verifier: TrustStoreVerifier,
    mls_update_sender: mpsc::Sender<MlsUpdate>,
}

impl Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client").finish()
    }
}

impl Client {
    pub(crate) fn user_credential(&self) -> &Credential {
        &self.user_credential
    }

    pub(crate) fn root_certificate(&self) -> &RootCertificate {
        &self.root_certificate
    }

    pub(crate) fn upstream_certificate(&self) -> &Certificate {
        &self.upstream_certificate
    }

    pub(crate) fn trust_store(&self) -> &Arc<RwLock<TrustStore>> {
        &self.trust_store
    }

    pub async fn subscribe_state(
        &self,
    ) -> Result<(ClientState, broadcast::Receiver<Update>), anyhow::Error> {
        Ok(self.state_handle.subscribe().await?)
    }

    pub async fn ping_upstream(&self) -> anyhow::Result<Duration> {
        self.rpc
            .upstream_connection()
            .dispatch(Ping)
            .await
            .map_err(|err| anyhow!(err))
    }

    pub async fn list_user_sessions(&self) -> anyhow::Result<Vec<UnverifiedCertificate>> {
        self.rpc
            .upstream_connection()
            .dispatch(ListUserSessions)
            .await
            .map_err(|err| anyhow!(err))
    }

    /// Public-key fingerprint of the session used by this client.
    pub fn session_spki_hash(&self) -> &SpkiHash {
        self.device_credential.certificate().spki_hash()
    }

    pub fn device(&self, spki_hash: SpkiHash) -> DeviceHandle<'_> {
        DeviceHandle::new(self, spki_hash)
    }

    pub async fn close(&self, timeout_duration: Duration) -> Result<(), Elapsed> {
        self.cancel.cancel();
        self.background_tasks.close();
        self.message_sender.try_send(MessageFromClient::Goodbye);
        tracing::trace!("waiting for client background tasks to shut down...");

        let result = timeout(timeout_duration, self.background_tasks.wait()).await;
        tracing::trace!("waiting for client rpc to shut down...");

        let result2 = self.rpc.close(timeout_duration).await;

        tracing::trace!("finished controlled client shutdown!");

        match result {
            Err(e) => Err(e),
            Ok(()) => result2,
        }
    }
}

#[derive(Clone, Debug)]
pub enum RemoteData<T> {
    Unavailable,
    Pending,
    Ready(T),
}
