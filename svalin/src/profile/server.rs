use anyhow::{Context, Result};
use svalin_pki::Certificate;
use svalin_rpc::rpc::connection::Connection;

use super::ProfileState;
use crate::shared::join_agent::accept_handler::AcceptJoin;

pub struct Server<'a>(pub(super) &'a ProfileState);

impl Server<'_> {
    pub fn add_agent_with_code(
        &self,
        join_code: String,
        confirm_code: String,
    ) -> impl Future<Output = Result<Certificate>> + Send + 'static {
        let session = self.0.connected().map(|connected| {
            let connection = connected.client.upstream_connection();
            let client = connected.trust_store_client(self.0.trust_store.clone());
            (connection, client)
        });

        async move {
            let (connection, client) = session.context("profile is not connected")?;
            let certificate = connection
                .dispatch(AcceptJoin {
                    join_code,
                    confirm_code,
                    client,
                })
                .await?;
            Ok(certificate)
        }
    }
}
