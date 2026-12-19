use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use crate::profile::trust_store_client::{TrustStoreClient, TrustStoreClientError};
use async_trait::async_trait;
use svalin_pki::{Certificate, ExportedPublicKey};
use svalin_rpc::{
    rpc::{
        command::{
            dispatcher::{DispatcherError, TakeableCommandDispatcher},
            handler::CommandHandler,
        },
        peer::{Peer, WrongPeerTypeError},
        session::{Session, SessionReadError, SessionWriteError},
    },
    transport::aucpace_transport::{AucPaceClientError, AucPaceTransport},
};
use tokio::io::{DuplexStream, copy_bidirectional};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{JoinCode, SessionCode};

pub struct JoinAcceptHandler {
    pub(super) pending: Arc<Mutex<HashMap<SessionCode, (Uuid, DuplexStream)>>>,
}

#[async_trait]
impl CommandHandler for JoinAcceptHandler {
    type Request = ();

    fn key() -> String {
        "accept_join".to_string()
    }

    async fn handle(
        &self,
        session: &mut Session,
        _: Self::Request,
        cancel: CancellationToken,
    ) -> anyhow::Result<()> {
        let session_code: SessionCode = session.read_object().await?;
        tracing::trace!("looking for session with session_code: {session_code:?}");

        let pending = self.pending.lock().unwrap().remove(&session_code);
        let Some((_cleanup_uuid, mut client_pipe)) = pending else {
            session.write_object(&Err::<(), ()>(())).await?;
            return Ok(());
        };

        let forward = async {
            session.write_object(&Ok::<(), ()>(())).await?;
            copy_bidirectional(session.borrow_transport(), &mut client_pipe).await?;
            Ok(())
        };
        let result = tokio::select! {
            _ = cancel.cancelled() => Ok(()),
            result = forward => result,
        };

        result
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AcceptJoinError {
    #[error("agent not found")]
    AgentNotFound,
    #[error("confirmation code did not match")]
    ConfirmCodeMismatch,
    #[error("failed to establish encrypted tunnel: {0}")]
    AucPace(#[source] AucPaceClientError),
    #[error("failed to read enrollment message: {0}")]
    SessionRead(#[from] SessionReadError),
    #[error("failed to write enrollment message: {0}")]
    SessionWrite(#[from] SessionWriteError),
    #[error("missing upstream certificate: {0}")]
    UpstreamCertificate(#[from] WrongPeerTypeError),
    #[error("failed to register agent: {0}")]
    Registration(#[from] TrustStoreClientError),
}

pub struct AcceptJoin {
    pub join_code: JoinCode,
    pub client: TrustStoreClient,
}

impl TakeableCommandDispatcher for AcceptJoin {
    type Output = Certificate;
    type InnerError = AcceptJoinError;
    type Request = ();

    fn key() -> String {
        JoinAcceptHandler::key()
    }

    fn get_request(&self) -> &Self::Request {
        &()
    }

    async fn dispatch(
        self,
        session: &mut Option<Session>,
    ) -> Result<Certificate, DispatcherError<Self::InnerError>> {
        let session = session.take().ok_or(DispatcherError::NoneSession)?;
        self.enroll(session).await.map_err(DispatcherError::Other)
    }
}

impl AcceptJoin {
    async fn enroll(self, mut session: Session) -> Result<Certificate, AcceptJoinError> {
        session.write_object(self.join_code.session()).await?;
        let found: Result<(), ()> = session.read_object().await?;
        found.map_err(|()| AcceptJoinError::AgentNotFound)?;

        let (transport, _) = session.destructure();
        let transport = AucPaceTransport::client(transport, self.join_code.into_password())
            .await
            .map_err(|err| match err {
                AucPaceClientError::WrongPassword => AcceptJoinError::ConfirmCodeMismatch,
                other => AcceptJoinError::AucPace(other),
            })?;
        let mut agent = Session::new(Box::new(transport), Peer::Anonymous);

        let public_key: ExportedPublicKey = agent.read_object().await?;
        let upstream = self.client.upstream_certificate()?;
        let certificate = self.client.add_agent(&public_key).await?;
        let trust_store = self.client.trust_store();

        agent.write_object(certificate.as_unverified()).await?;
        agent
            .write_object(trust_store.root().as_unverified())
            .await?;
        agent.write_object(upstream.as_unverified()).await?;
        agent.write_object(&trust_store.export()).await?;
        agent.write_object(&Ok::<(), ()>(())).await?;
        Ok(certificate)
    }
}
