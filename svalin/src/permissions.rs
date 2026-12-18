use svalin_rpc::{
    commands::{
        deauthenticate::DeauthenticateHandler, e2e::E2EHandler, forward::ForwardHandler,
        ping::PingHandler,
    },
    permissions::PermissionHandler,
    rpc::command::handler::PermissionPrecursor,
    rustls::server::danger::ClientCertVerifier,
};

use crate::{
    message_streaming::{with_agent, with_client},
    shared::commands::{
        get_key_packages::GetKeyPackagesHandler, get_user_credentials::GetUserCredentialHandler,
        list_user_sessions::ListUserSessionsHandler,
        public_server_status::PublicStatusHandler,
        recreate_device_group::RecreateDeviceGroupHandler,
        submit_trust_store_block::SubmitTrustStoreBlockHandler,
        request_system_report::RequestSystemReportHandler, update_agent::UpdateAgentHandler,
        update_mls::UpdateMlsHandler, subscribe_trust_store::SubscribeTrustStoreHandler,
    },
};

pub mod default_permission_handler;

#[derive(Clone)]
pub enum Permission {
    RootOnlyPlaceholder,
    AgentOnlyPlaceholder,
    UserOrSession,
    ViewPublicInformation,
    AuthenticatedOnly,
    AnonymousOnly,
    SessionOnly,
}

impl From<&PermissionPrecursor<ListUserSessionsHandler>> for Permission {
    fn from(_value: &PermissionPrecursor<ListUserSessionsHandler>) -> Self {
        Permission::SessionOnly
    }
}

impl From<&PermissionPrecursor<PingHandler>> for Permission {
    fn from(_value: &PermissionPrecursor<PingHandler>) -> Self {
        Permission::ViewPublicInformation
    }
}

impl From<&PermissionPrecursor<PublicStatusHandler>> for Permission {
    fn from(_value: &PermissionPrecursor<PublicStatusHandler>) -> Self {
        Permission::ViewPublicInformation
    }
}

impl From<&PermissionPrecursor<ForwardHandler>> for Permission {
    fn from(_value: &PermissionPrecursor<ForwardHandler>) -> Self {
        Permission::RootOnlyPlaceholder
    }
}

impl<Nested, Verifier> From<&PermissionPrecursor<E2EHandler<Nested, Verifier>>> for Permission
where
    Nested: PermissionHandler,
    Verifier: ClientCertVerifier + 'static,
{
    fn from(_value: &PermissionPrecursor<E2EHandler<Nested, Verifier>>) -> Self {
        Permission::AnonymousOnly
    }
}

impl<Nested: PermissionHandler> From<&PermissionPrecursor<DeauthenticateHandler<Nested>>>
    for Permission
{
    fn from(_value: &PermissionPrecursor<DeauthenticateHandler<Nested>>) -> Self {
        Permission::AuthenticatedOnly
    }
}

impl From<&PermissionPrecursor<GetKeyPackagesHandler>> for Permission {
    fn from(_value: &PermissionPrecursor<GetKeyPackagesHandler>) -> Self {
        Permission::AuthenticatedOnly
    }
}

impl From<&PermissionPrecursor<UpdateMlsHandler>> for Permission {
    fn from(_value: &PermissionPrecursor<UpdateMlsHandler>) -> Self {
        Permission::UserOrSession
    }
}

impl From<&PermissionPrecursor<with_agent::MessageHandler>> for Permission {
    fn from(_value: &PermissionPrecursor<with_agent::MessageHandler>) -> Self {
        Permission::AgentOnlyPlaceholder
    }
}

impl From<&PermissionPrecursor<with_agent::MessageSender>> for Permission {
    fn from(_value: &PermissionPrecursor<with_agent::MessageSender>) -> Self {
        Permission::AgentOnlyPlaceholder
    }
}

impl From<&PermissionPrecursor<with_client::MessageHandler>> for Permission {
    fn from(_value: &PermissionPrecursor<with_client::MessageHandler>) -> Self {
        Permission::UserOrSession
    }
}

impl From<&PermissionPrecursor<with_client::MessageSender>> for Permission {
    fn from(_value: &PermissionPrecursor<with_client::MessageSender>) -> Self {
        Permission::UserOrSession
    }
}

impl From<&PermissionPrecursor<GetUserCredentialHandler>> for Permission {
    fn from(_value: &PermissionPrecursor<GetUserCredentialHandler>) -> Self {
        Permission::SessionOnly
    }
}

impl From<&PermissionPrecursor<RequestSystemReportHandler>> for Permission {
    fn from(_value: &PermissionPrecursor<RequestSystemReportHandler>) -> Self {
        Permission::SessionOnly
    }
}

impl From<&PermissionPrecursor<UpdateAgentHandler>> for Permission {
    fn from(_value: &PermissionPrecursor<UpdateAgentHandler>) -> Self {
        Permission::RootOnlyPlaceholder
    }
}

impl From<&PermissionPrecursor<RecreateDeviceGroupHandler>> for Permission {
    fn from(_value: &PermissionPrecursor<RecreateDeviceGroupHandler>) -> Self {
        Permission::SessionOnly
    }
}

impl From<&PermissionPrecursor<SubmitTrustStoreBlockHandler>> for Permission {
    fn from(_value: &PermissionPrecursor<SubmitTrustStoreBlockHandler>) -> Self {
        Permission::SessionOnly
    }
}

impl From<&PermissionPrecursor<SubscribeTrustStoreHandler>> for Permission {
    fn from(_value: &PermissionPrecursor<SubscribeTrustStoreHandler>) -> Self {
        Permission::AuthenticatedOnly
    }
}
