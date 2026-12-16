use anyhow::Result;
use svalin_rpc::rpc::{client::RpcClient, connection::Connection};
use svalin_rpc::verifiers::skip_verify::SkipServerVerification;
use tokio_util::sync::CancellationToken;

use crate::shared::commands::public_server_status::{GetPutblicStatus, PublicStatus};

pub async fn first_connect(address: String, profile_name: String) -> Result<FirstConnect> {
    let client = RpcClient::connect(
        &address,
        None,
        SkipServerVerification::new(),
        CancellationToken::new(),
    )
    .await?;

    let status = client
        .upstream_connection()
        .dispatch(GetPutblicStatus)
        .await?;
    Ok(match status {
        PublicStatus::WaitingForInit => FirstConnect::Init(Init {
            client,
            address,
            profile_name,
        }),
        PublicStatus::Ready => FirstConnect::Login(Login {
            client,
            address,
            profile_name,
        }),
    })
}

pub enum FirstConnect {
    Init(Init),
    Login(Login),
}

pub struct Init {
    client: RpcClient,
    address: String,
    profile_name: String,
}

pub struct Login {
    client: RpcClient,
    address: String,
    profile_name: String,
}
