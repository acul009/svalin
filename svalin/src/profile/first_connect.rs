#[cfg(feature = "testing")]
use std::path::PathBuf;
use std::{path::Path, time::Duration};

use anyhow::{Context, Result};
use secrecy::SecretSlice;
use svalin_pki::secure_chain::ChainDigest;
use svalin_pki::trust_store::writer::TrustStoreWriter;
use svalin_pki::{Limit, TrustStoreVerifier, Verifier};
use svalin_rpc::rpc::{client::RpcClient, connection::Connection};
use svalin_rpc::verifiers::skip_verify::SkipServerVerification;
use tokio_util::sync::CancellationToken;

use super::ProfileState;
use crate::shared::commands::public_server_status::{GetPutblicStatus, PublicStatus};
use crate::shared::commands::{init, login};

pub async fn first_connect(address: String, profile_name: String) -> Result<FirstConnect> {
    first_connect_internal(None, address, profile_name).await
}

#[cfg(feature = "testing")]
pub async fn first_connect_in_folder(
    folder: &Path,
    address: String,
    profile_name: String,
) -> Result<FirstConnect> {
    first_connect_internal(Some(folder), address, profile_name).await
}

async fn first_connect_internal(
    _folder: Option<&Path>,
    address: String,
    profile_name: String,
) -> Result<FirstConnect> {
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
            #[cfg(feature = "testing")]
            folder: _folder.map(Path::to_owned),
        }),
        PublicStatus::Ready => FirstConnect::Login(Login {
            client,
            address,
            profile_name,
            #[cfg(feature = "testing")]
            folder: _folder.map(Path::to_owned),
            expected_digest: None,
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
    #[cfg(feature = "testing")]
    folder: Option<PathBuf>,
}

impl Init {
    pub async fn init(
        self,
        username: String,
        password: SecretSlice<u8>,
        totp_secret: totp_rs::Totp,
    ) -> Result<ProfileState> {
        let command = init::Init::new(
            totp_secret.clone(),
            username.as_bytes().to_vec(),
            password.clone(),
        )?;
        let init_data = self
            .client
            .upstream_connection()
            .dispatch(command)
            .await
            .context("failed to initialize server")?;

        self.client.close(Duration::from_secs(1)).await?;
        tokio::time::sleep(Duration::from_secs(3)).await;

        let trust_store = TrustStoreWriter::from_trust_store(init_data.trust_store);
        let client = RpcClient::connect(
            &self.address,
            None,
            TrustStoreVerifier::new(trust_store.reader())
                .server_only()
                .to_tls_verifier(),
            CancellationToken::new(),
        )
        .await
        .context("failed to reconnect after server initialization")?;

        let login = Login {
            client,
            address: self.address,
            profile_name: self.profile_name,
            #[cfg(feature = "testing")]
            folder: self.folder,
            expected_digest: Some(trust_store.as_reader().digest()),
        };
        let totp = totp_secret.generate_current().to_string();
        login.login(username, password, totp).await
    }
}

pub struct Login {
    client: RpcClient,
    address: String,
    profile_name: String,
    #[cfg(feature = "testing")]
    folder: Option<PathBuf>,
    expected_digest: Option<ChainDigest>,
}

impl Login {
    pub async fn login(
        self,
        username: String,
        password: SecretSlice<u8>,
        totp: String,
    ) -> Result<ProfileState> {
        let command = login::Login {
            username: username.as_bytes().to_vec(),
            password: password.clone(),
            totp,
        };
        let result = self.client.upstream_connection().dispatch(command).await;
        let closed = self.client.close(Duration::from_secs(1)).await;
        let data = result.context("failed to log in")?;
        closed?;

        if let Some(expected) = self.expected_digest {
            anyhow::ensure!(
                data.trust_store.digest() == expected,
                "login trust store differs from the one created during initialization"
            );
        }

        #[cfg(feature = "testing")]
        if let Some(folder) = self.folder {
            return super::add_in_folder(
                folder.as_path(),
                self.profile_name,
                username,
                self.address,
                password,
                data.device_credential,
                data.trust_store,
            )
            .await;
        }

        super::add(
            self.profile_name,
            username,
            self.address,
            password,
            data.device_credential,
            data.trust_store,
        )
        .await
    }
}
