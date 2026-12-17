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
use tokio::{io::copy_bidirectional, select};
use tokio_util::sync::CancellationToken;

use super::ServerJoinManager;

pub struct JoinAcceptHandler {
    manager: ServerJoinManager,
}

impl JoinAcceptHandler {
    pub(super) fn new(manager: ServerJoinManager) -> Self {
        Self { manager }
    }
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
        let join_code: String = session.read_object().await?;
        tracing::trace!("looking for session with join_code: {join_code:?}");

        let agent_session = self.manager.get_session(&join_code);

        match agent_session {
            Some(mut agent_session) => {
                let answer: Result<(), ()> = Ok(());
                session.write_object(&answer).await?;

                // tracing::trace!("forwarding session to agent");

                let transport1 = session.borrow_transport();
                let transport2 = agent_session.borrow_transport();

                select! {
                        _ = cancel.cancelled() => {}
                        result = copy_bidirectional(transport1,transport2) => {result?;}
                }

                // tracing::trace!("finished forwarding join accept session");

                Ok(())
            }
            None => {
                let answer: Result<(), ()> = Err(());
                session.write_object(&answer).await?;

                Ok(())
            }
        }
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
    pub join_code: String,
    pub confirm_code: String,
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
        session.write_object(&self.join_code).await?;
        let found: Result<(), ()> = session.read_object().await?;
        found.map_err(|()| AcceptJoinError::AgentNotFound)?;

        let (transport, _) = session.destructure();
        let transport = AucPaceTransport::client(transport, self.confirm_code.into_bytes())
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
