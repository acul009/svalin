use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::Result;
use async_trait::async_trait;
use svalin_pki::{
    CreateCredentialsError, DeriveKeyError, KeyPair, SignatureVerificationError,
    UnverifiedCertificate, UseAsRootError, get_current_timestamp,
    mls::processor::CreateKeyPackageError,
    trust_store::{self, TrustStore},
};
use svalin_rpc::{
    rpc::{
        command::{
            dispatcher::{DispatcherError, TakeableCommandDispatcher},
            handler::CommandHandler,
        },
        peer::Peer,
        session::{Session, SessionReadError, SessionWriteError},
    },
    transport::{
        aucpace_transport::{AucPaceServerError, AucPaceTransport},
        tls_transport::{TlsClientError, TlsServerError},
    },
};
use tokio::{
    io::{DuplexStream, copy_bidirectional},
    sync::oneshot,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::agent::CreateMlsStoreError;

use super::{AgentInitPayload, JoinCode, SessionCode};

pub struct JoinRequestHandler {
    pub(super) pending: Arc<Mutex<HashMap<SessionCode, (Uuid, DuplexStream)>>>,
}

#[async_trait]
impl CommandHandler for JoinRequestHandler {
    type Request = ();

    fn key() -> String {
        "join_request".into()
    }

    async fn handle(
        &self,
        session: &mut Session,
        _: Self::Request,
        cancel: CancellationToken,
    ) -> Result<()> {
        let (mut agent_pipe, client_pipe) = tokio::io::duplex(4096);
        let reservation_id = Uuid::new_v4();
        let code = {
            let mut pending = self.pending.lock().unwrap();
            anyhow::ensure!(pending.len() < 10_000, "all session codes are occupied");

            let mut code = SessionCode::generate();
            while pending.contains_key(&code) {
                code.increment();
            }
            pending.insert(code.clone(), (reservation_id, client_pipe));
            code
        };

        let forward = async {
            session.write_object(&code).await?;
            copy_bidirectional(session.borrow_transport(), &mut agent_pipe).await?;
            Ok(())
        };
        let result = tokio::select! {
            _ = cancel.cancelled() => Ok(()),
            _ = tokio::time::sleep(Duration::from_secs(5 * 60)) => {
                Err(anyhow::anyhow!("agent enrollment timed out"))
            }
            result = forward => result,
        };

        {
            let mut pending = self.pending.lock().unwrap();
            // After acceptance, another agent may have reserved the same code.
            if let Some((id, _)) = pending.get(&code) {
                if *id == reservation_id {
                    pending.remove(&code);
                }
            }
        }

        result
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RequestJoinError {
    #[error("error reading join code: {0}")]
    JoinCodeReadError(#[source] SessionReadError),
    #[error("error sending join code through channel")]
    ChannelSendError,
    #[error("error reading join code from client: {0}")]
    SecondJoinCodeReadError(#[source] SessionReadError),
    #[error("error sending confirm status: {0}")]
    SendConfirmStatusError(#[source] SessionWriteError),
    #[error("confirm code did not match")]
    ConfirmError,
    #[error("error creating TLS client: {0}")]
    TlsCreateClientError(#[source] TlsClientError),
    #[error("error creating temp credentials: {0}")]
    CreateCredentialsError(#[source] CreateCredentialsError),
    #[error("error creating TLS server: {0}")]
    TlsCreateServerError(#[source] TlsServerError),
    #[error("error reading params: {0}")]
    ReadParamsError(#[source] SessionReadError),
    #[error("error deriving confirm key: {0}")]
    DeriveKeyError(#[source] DeriveKeyError),
    #[error("error sending request: {0}")]
    SendRequestError(#[source] SessionWriteError),
    #[error("error reading certificate: {0}")]
    ReadCertificateError(#[source] SessionReadError),
    #[error("error upgrading credentials: {0}")]
    UpgradeError(#[source] CreateCredentialsError),
    #[error("error reading upstream cert: {0}")]
    ReadUpstreamCertError(#[source] SessionReadError),
    #[error("error reading root cert: {0}")]
    ReadRootCertError(#[source] SessionReadError),
    #[error("error verifying root cert")]
    VerifyRootCertError,
    #[error("error using root cert: {0}")]
    UseRootError(#[source] UseAsRootError),
    #[error("error verifying upstream cert: {0}")]
    VerifyUpstreamCertError(#[source] SignatureVerificationError),
    #[error("error creating mls store: {0}")]
    MlsStoreError(#[from] CreateMlsStoreError),
    #[error("error creating key package: {0}")]
    CreateKeyPackageError(#[from] CreateKeyPackageError),
    #[error("session write error: {0}")]
    SessionWriteError(#[source] SessionWriteError),
    #[error("session read error: {0}")]
    SessionReadError(#[source] SessionReadError),
    #[error("error in AucPace transport: {0}")]
    AucPaceError(#[source] AucPaceServerError),
    #[error("initializing client reported error when adding the agent to the server")]
    UploadToServerError,
    #[error("error reading trust_store: {0}")]
    ReadTrustStoreError(#[source] SessionReadError),
    #[error("error importing trust_store: {0}")]
    ImportTrustStoreError(#[source] trust_store::ImportError),
}

pub struct RequestJoin {
    pub address: String,
    pub join_code_channel: oneshot::Sender<JoinCode>,
}

impl TakeableCommandDispatcher for RequestJoin {
    type Output = AgentInitPayload;

    type InnerError = RequestJoinError;

    type Request = ();

    fn key() -> String {
        JoinRequestHandler::key()
    }

    fn get_request(&self) -> &Self::Request {
        &()
    }

    async fn dispatch(
        self,
        session: &mut Option<Session>,
    ) -> Result<Self::Output, DispatcherError<RequestJoinError>> {
        if let Some(mut session) = session.take() {
            let session_code: SessionCode = session
                .read_object()
                .await
                .map_err(RequestJoinError::JoinCodeReadError)?;

            let join_code = JoinCode::generate(session_code);
            self.join_code_channel
                .send(join_code.clone())
                .map_err(|_| RequestJoinError::ChannelSendError)?;

            let (transport, _) = session.destructure();
            let transport = AucPaceTransport::server(transport, join_code.into_password())
                .await
                .map_err(RequestJoinError::AucPaceError)?;
            let mut session = Session::new(Box::new(transport), Peer::Anonymous);

            let keypair = KeyPair::generate();
            let public_key = keypair.export_public_key();
            // tracing::trace!("sending request: {:?}", public_key);
            session
                .write_object(&public_key)
                .await
                .map_err(RequestJoinError::SendRequestError)?;

            let my_cert: UnverifiedCertificate = session
                .read_object()
                .await
                .map_err(RequestJoinError::ReadCertificateError)?;
            let my_credentials = keypair
                .upgrade(my_cert)
                .map_err(RequestJoinError::UpgradeError)?;

            let root: UnverifiedCertificate = session
                .read_object()
                .await
                .map_err(RequestJoinError::ReadRootCertError)?;
            let root = root.use_as_root().map_err(RequestJoinError::UseRootError)?;
            let upstream: UnverifiedCertificate = session
                .read_object()
                .await
                .map_err(RequestJoinError::ReadUpstreamCertError)?;
            let upstream = upstream
                .verify_signature(&root, get_current_timestamp())
                .map_err(RequestJoinError::VerifyUpstreamCertError)?;
            let trust_store: trust_store::Exported = session
                .read_object()
                .await
                .map_err(RequestJoinError::ReadTrustStoreError)?;

            let _import_test = TrustStore::import(trust_store.clone())
                .map_err(RequestJoinError::ImportTrustStoreError)?;

            // tracing::trace!("received all neccessary data to initialize agent, creating key package");

            // let storage_provider = Agent::create_new_mls_store()
            //     .await
            //     .map_err(RequestJoinError::MlsStoreError)?;
            // let key_package = MlsAgent::<(), ()>::create_key_package_static(
            //     my_credentials.clone(),
            //     storage_provider,
            // )
            // .await
            // .map_err(RequestJoinError::CreateKeyPackageError)?
            // .to_unverified();

            // tracing::trace!("sending key package");
            // session
            //     .write_object(&key_package)
            //     .await
            //     .map_err(RequestJoinError::SessionWriteError)?;

            let upload_to_server_result: Result<(), ()> = session
                .read_object()
                .await
                .map_err(RequestJoinError::SessionReadError)?;

            upload_to_server_result.map_err(|_| RequestJoinError::UploadToServerError)?;

            tracing::trace!("confirmation received, initializing agent");

            Ok(AgentInitPayload {
                credentials: my_credentials,
                address: self.address,
                root,
                upstream,
                trust_store,
            })
        } else {
            Err(DispatcherError::NoneSession)
        }
    }
}
