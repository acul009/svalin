pub mod accept_handler;
mod code;
pub mod request_handler;

pub use code::{JoinCode, SessionCode};

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use svalin_pki::{Certificate, Credential, RootCertificate, trust_store};
use svalin_rpc::rpc::command::handler::PermissionPrecursor;

use self::{accept_handler::JoinAcceptHandler, request_handler::JoinRequestHandler};
use crate::permissions::Permission;

#[derive(Debug)]
pub struct AgentInitPayload {
    pub address: String,
    pub credentials: Credential,
    pub root: RootCertificate,
    pub upstream: Certificate,
    pub trust_store: trust_store::Exported,
}

pub fn handlers() -> (JoinRequestHandler, JoinAcceptHandler) {
    let pending = Arc::new(Mutex::new(HashMap::new()));
    (
        JoinRequestHandler {
            pending: pending.clone(),
        },
        JoinAcceptHandler { pending },
    )
}

impl From<&PermissionPrecursor<JoinRequestHandler>> for Permission {
    fn from(_: &PermissionPrecursor<JoinRequestHandler>) -> Self {
        Permission::AnonymousOnly
    }
}

impl From<&PermissionPrecursor<JoinAcceptHandler>> for Permission {
    fn from(_: &PermissionPrecursor<JoinAcceptHandler>) -> Self {
        Permission::RootOnlyPlaceholder
    }
}
