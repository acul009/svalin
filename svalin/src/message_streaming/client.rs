// use std::sync::Arc;

use crate::client::state::persistent;
// use crate::store::client_store::ClientStore;
use svalin_rpc::rpc::command::{dispatcher::CommandDispatcher, handler::CommandHandler};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::{
    client::state::{ClientState, Update},
    message_streaming::{
        MessageFromClient, MessageToClient,
        with_client::{MessageHandler, MessageSender},
    },
};

#[derive(Clone)]
pub struct ClientMessageDispatcherHandle(
    mpsc::Sender<(MessageFromClient, Option<oneshot::Sender<Result<(), ()>>>)>,
);

impl ClientMessageDispatcherHandle {
    pub async fn send(&self, message: MessageFromClient) {
        let _ = self.0.send((message, None)).await;
    }

    pub fn try_send(&self, message: MessageFromClient) {
        let _ = self.0.try_send((message, None));
    }

    pub async fn send_with_feedback(&self, message: MessageFromClient) -> Result<(), ()> {
        let (send, recv) = oneshot::channel();
        self.0.send((message, Some(send))).await.map_err(|_| ())?;
        recv.await.map_err(|_| ())?
    }
}

pub struct ClientMessageDispatcher(
    mpsc::Receiver<(MessageFromClient, Option<oneshot::Sender<Result<(), ()>>>)>,
);

impl ClientMessageDispatcher {
    pub fn new() -> (ClientMessageDispatcherHandle, Self) {
        let (send, recv) = mpsc::channel(100);
        (ClientMessageDispatcherHandle(send), Self(recv))
    }
}

impl CommandDispatcher for ClientMessageDispatcher {
    type Output = ();

    type Error = anyhow::Error;

    type Request = ();

    fn key() -> String {
        MessageHandler::key()
    }

    fn get_request(&self) -> &Self::Request {
        &()
    }

    async fn dispatch(
        mut self,
        session: &mut svalin_rpc::rpc::session::Session,
    ) -> Result<Self::Output, Self::Error> {
        tracing::trace!("Message Dispatcher connected!");
        while let Some((message, feedback)) = self.0.recv().await {
            if let MessageFromClient::Goodbye = &message {
                // The client is stored in a lot of arcs and closing all senders is unfeasable,
                // so we just listen for the goodbye message
                break;
            }

            session.write_object(&message).await?;

            let result = session.read_object::<Result<(), ()>>().await?;
            if let Some(feedback) = feedback {
                let _ = feedback.send(result);
            }
        }
        tracing::trace!("shutting down client message dispatcher");

        session.write_object(&MessageFromClient::Goodbye).await?;
        let _result = session.read_object::<Result<(), ()>>().await?;

        Ok(())
    }
}

pub struct ClientMessageReceiver {
    _to_server: ClientMessageDispatcherHandle,
    // mls: Arc<MlsClient>,
    cancel: CancellationToken,
    update_sender: mpsc::Sender<ClientStateRequest>,
}

/* Legacy client initialization
impl ClientMessageReceiver {
    pub async fn initialize(
        sender: ClientMessageDispatcherHandle,
        // mls: Arc<MlsClient>,
        cancel: CancellationToken,
        store: Arc<ClientStore>,
    ) -> Result<(Self, ClientStateHandle), anyhow::Error> {
        let state_handle = ClientStateHandle::initialize(store).await?;

        let me = Self {
            _to_server: sender,
            // mls,
            cancel,
            update_sender: state_handle.channel.clone(),
        };

        Ok((me, state_handle))
    }
}
*/

impl CommandDispatcher for ClientMessageReceiver {
    type Output = ();

    type Error = anyhow::Error;

    type Request = ();

    fn key() -> String {
        MessageSender::key()
    }

    fn get_request(&self) -> &Self::Request {
        &()
    }

    async fn dispatch(
        self,
        session: &mut svalin_rpc::rpc::session::Session,
    ) -> Result<Self::Output, Self::Error> {
        tracing::trace!("client message receiver connected!");
        while let Some(message_result) = self
            .cancel
            .run_until_cancelled(session.read_object::<MessageToClient>())
            .await
        {
            let message = message_result?;

            let handle_result = self.handle(message).await;
            let shutdown = handle_result.as_ref().cloned().unwrap_or(false);
            let response = handle_result.as_ref().map(|_| ()).map_err(|_| ());
            session.write_object(&response).await?;

            if shutdown {
                break;
            }

            if let Err(err) = handle_result {
                tracing::error!("Failed to handle message: {err}");
            }
        }

        tracing::trace!("shutting down client message receiver");

        Ok(())
    }
}

impl ClientMessageReceiver {
    async fn handle(&self, message: MessageToClient) -> Result<bool, anyhow::Error> {
        match message {
            MessageToClient::Mls(_message) => {
                // Session MLS logic is currently disabled

                // tracing::trace!("client received message: {:?}", message);
                // let message = self
                //     .mls
                //     .handle_message(&message)
                //     .await
                //     .map_err(|err| anyhow!("{}", err))
                //     .context("error handling mls message")?;

                // match message.content {
                //     MessageDataContent::Internal => {}
                //     MessageDataContent::Report(spki_hash, report) => {
                //         self.update_client_state(ClientStateUpdate::Persistent(
                //             persistent::Update::UpdateSystemReport(spki_hash, report),
                //         ))
                //         .await;
                //     }
                //     MessageDataContent::MetaInfo(spki_hash, meta_info) => {
                //         self.update_client_state(ClientStateUpdate::Persistent(
                //             persistent::Update::UpdateMetaInfo(spki_hash, meta_info),
                //         ))
                //         .await;
                //     }
                // }
            }
            MessageToClient::AgentOnlineStatus(spki_hash, online) => {
                self.update_client_state(Update::AgentOnline(spki_hash, online))
                    .await;
            }
            MessageToClient::Goodbye => return Ok(true),
        }

        Ok(false)
    }

    async fn update_client_state(&self, update: Update) {
        let _ = self
            .update_sender
            .send(ClientStateRequest::Update(update))
            .await;
    }
}

#[derive(Clone)]
pub struct ClientStateHandle {
    channel: mpsc::Sender<ClientStateRequest>,
}

enum ClientStateRequest {
    Update(Update),
    Subscribe(oneshot::Sender<(ClientState, broadcast::Receiver<Update>)>),
}

impl ClientStateHandle {
    /*
    async fn initialize(store: Arc<ClientStore>) -> Result<Self, anyhow::Error> {
        let (send, mut recv) = mpsc::channel::<ClientStateRequest>(100);

        let persistent = store.load_persistent().await?;
        let mut state = ClientState::new(persistent);

        tokio::spawn(async move {
            let (update_broadcast, _) = broadcast::channel::<Update>(100);

            while let Some(request) = recv.recv().await {
                match request {
                    ClientStateRequest::Subscribe(sender) => {
                        let state = state.clone();
                        let receiver = update_broadcast.subscribe();
                        let _ = sender.send((state, receiver));
                    }
                    ClientStateRequest::Update(message) => {
                        if update_broadcast.receiver_count() > 0 {
                            let _ = update_broadcast.send(message.clone());
                        }
                        if let Update::Persistent(message) = &message {
                            if let Err(err) = store.update(message).await {
                                tracing::error!("Failed to update persistent state: {}", err);
                            }
                        }
                        state.update(message);
                    }
                }
            }
        });

        Ok(Self { channel: send })
    }
    */

    pub async fn subscribe(
        &self,
    ) -> Result<(ClientState, broadcast::Receiver<Update>), SendUpdateError> {
        let (sender, receiver) = oneshot::channel();
        self.channel
            .send(ClientStateRequest::Subscribe(sender))
            .await?;
        Ok(receiver.await?)
    }

    pub async fn update(&self, update: Update) -> Result<(), SendUpdateError> {
        self.channel
            .send(ClientStateRequest::Update(update))
            .await?;

        Ok(())
    }

    pub async fn persistent_update(
        &self,
        update: persistent::Update,
    ) -> Result<(), SendUpdateError> {
        self.update(Update::Persistent(update)).await
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SendUpdateError {
    #[error("Failed to send update through channel")]
    SendError,
    #[error("Failed to receive feedback")]
    RecvError,
}

impl<T> From<mpsc::error::SendError<T>> for SendUpdateError {
    fn from(_: mpsc::error::SendError<T>) -> Self {
        Self::SendError
    }
}

impl From<oneshot::error::RecvError> for SendUpdateError {
    fn from(_: oneshot::error::RecvError) -> Self {
        Self::RecvError
    }
}
