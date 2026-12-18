use std::sync::Arc;

use crate::store::server_store::ServerStore;
use svalin_pki::{TrustStoreVerifier, trust_store::writer::TrustStoreWriter};
use svalin_rpc::{
    commands::{forward::ForwardHandler, ping::PingHandler},
    rpc::{
        command::handler::HandlerCollection,
        server::{RpcServer, config_builder::RpcCommandBuilder},
    },
};

use tokio::sync::broadcast;

use crate::{
    message_streaming::{
        server::MlsMessageHandler,
        with_agent::{self},
        with_client,
    },
    permissions::default_permission_handler::DefaultPermissionHandler,
    server::MlsServer,
    shared::commands::{
        get_key_packages::GetKeyPackagesHandler,
        get_user_credentials::GetUserCredentialHandler,
        list_user_sessions::ListUserSessionsHandler,
        login::LoginHandler,
        public_server_status::{PublicStatus, PublicStatusHandler},
        submit_trust_store_block::SubmitTrustStoreBlockHandler,
        subscribe_trust_store::SubscribeTrustStoreHandler,
        update_mls::UpdateMlsHandler,
    },
};

pub struct SvalinCommandBuilder {
    pub server_cert: svalin_pki::Certificate,
    pub store: ServerStore,
    pub mls: Arc<MlsServer>,
    pub trust_store: TrustStoreWriter,
}

impl RpcCommandBuilder for SvalinCommandBuilder {
    type PH = DefaultPermissionHandler;

    async fn build(self, server: &Arc<RpcServer>) -> anyhow::Result<HandlerCollection<Self::PH>> {
        let permission_handler = DefaultPermissionHandler::new(self.trust_store.as_reader().root());

        let commands = HandlerCollection::new(permission_handler);
        let (trust_store_updates, _) = broadcast::channel(100);

        let join_manager = crate::shared::join_agent::ServerJoinManager::new();

        let agent_sender = with_agent::MessageSender::new(self.store.messages.clone());
        let client_sender =
            with_client::MessageSender::new(server.clone(), self.store.messages.clone());

        let mls_handler = Arc::new(MlsMessageHandler {
            key_package_store: self.store.key_packages.clone(),
            message_store: self.store.messages.clone(),
            mls_server: self.mls.clone(),
            verifier: TrustStoreVerifier::new(self.trust_store.reader()),
        });

        let agent_message_handler = with_agent::MessageHandler {
            mls_handler: mls_handler.clone(),
        };
        let client_message_handler = with_client::MessageHandler::new(mls_handler);

        commands
            .chain()
            .await
            .add(PingHandler)
            .add(PublicStatusHandler::new(PublicStatus::Ready))
            .add(LoginHandler::new(
                self.trust_store.reader(),
                self.store.users.clone(),
                self.store.sessions.clone(),
                self.server_cert.clone(),
            ))
            .add(GetUserCredentialHandler {
                store: self.store.users.clone(),
            })
            .add(ListUserSessionsHandler {
                session_store: self.store.sessions.clone(),
            })
            .add(join_manager.create_request_handler())
            .add(join_manager.create_accept_handler())
            .add(ForwardHandler::new(server.clone()))
            .add(GetKeyPackagesHandler {
                key_package_store: self.store.key_packages.clone(),
            })
            .add(UpdateMlsHandler::new(
                self.store.users.clone(),
                self.store.messages.clone(),
                self.store.key_packages.clone(),
                self.mls.clone(),
            ))
            .add(GetKeyPackagesHandler {
                key_package_store: self.store.key_packages.clone(),
            })
            .add(agent_message_handler)
            .add(client_message_handler)
            .add(agent_sender)
            .add(client_sender)
            .add(SubscribeTrustStoreHandler::new(
                self.trust_store.reader(),
                trust_store_updates.clone(),
                self.store.trust_store_transactions.clone(),
            ))
            .add(
                SubmitTrustStoreBlockHandler::new(
                    self.trust_store,
                    self.store.trust_store_transactions.clone(),
                    trust_store_updates,
                )
                .await?,
            );

        Ok(commands)
    }
}
