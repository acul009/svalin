#[path = "integration/fixture.rs"]
mod fixture;

use anyhow::{Context, Result, bail};
use fixture::{TIMEOUT, TestServer, USERNAME, fixture, password};
use secrecy::SecretSlice;
use svalin::profile::{
    ConnectionPhase, Message,
    first_connect::{FirstConnect, Login},
    first_connect_in_folder,
};
use svalin::shared::commands::login::LoginDispatcherError;
use svalin_rpc::rpc::{
    command::dispatcher::DispatcherError, connection::ConnectionDispatchError,
    session::SessionDispatchError,
};
use tokio::time::timeout;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn init() -> Result<()> {
    let fixture = fixture().await?;
    assert_eq!(fixture.profile.metadata["username"], USERNAME);
    assert_eq!(fixture.profile.metadata["name"], "initial");
    Ok(())
}

async fn start_login(server: &TestServer) -> Result<Login> {
    let client = server.client_dir();
    assert!(!client.exists());
    let FirstConnect::Login(login) =
        first_connect_in_folder(&client, server.address.clone(), "second".into()).await?
    else {
        bail!("restored server requested initialization");
    };
    Ok(login)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login() -> Result<()> {
    let fixture = fixture().await?;
    timeout(TIMEOUT, async {
        let server = fixture.server.run_test_server().await?;
        let client = server.client_dir();
        let login = start_login(&server).await?;
        let code = fixture.totp.generate_current().to_string();
        let profile = login.login(USERNAME.into(), password(), code).await?;
        assert_ne!(profile.id(), fixture.profile.id);
        assert!(
            client
                .join(profile.id().to_string())
                .join("profile.json")
                .is_file()
        );
        profile.close().await;
        server.close().await
    })
    .await
    .context("login timed out")?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_wrong_password() -> Result<()> {
    assert_login_rejected(USERNAME, b"wrong password".to_vec().into()).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_wrong_username() -> Result<()> {
    assert_login_rejected("wrong username", password()).await
}

async fn assert_login_rejected(username: &str, password: SecretSlice<u8>) -> Result<()> {
    let fixture = fixture().await?;
    timeout(TIMEOUT, async {
        let server = fixture.server.run_test_server().await?;
        let login = start_login(&server).await?;
        let code = fixture.totp.generate_current().to_string();
        let err = login
            .login(username.into(), password, code)
            .await
            .err()
            .context("login accepted invalid credentials")?;
        // Unknown users and incorrect passwords must give the same response.
        assert!(
            matches!(
                err.downcast_ref::<ConnectionDispatchError<LoginDispatcherError>>(),
                Some(ConnectionDispatchError::DispatchError(
                    SessionDispatchError::DispatcherError(DispatcherError::Other(
                        LoginDispatcherError::WrongPassword
                    ))
                ))
            ),
            "unexpected login error: {err:#}"
        );
        assert!(!server.client_dir().exists());
        server.close().await
    })
    .await
    .context("login rejection timed out")?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connect() -> Result<()> {
    let fixture = fixture().await?;
    timeout(TIMEOUT, async {
        let server = fixture.server.run_test_server().await?;
        let mut profile = fixture.profile.restore(&server).await?;
        let mut messages = profile.connect()?;
        loop {
            let message = messages.recv().await.context("connection stream ended")?;
            if matches!(message, Message::ConnectionClosed) {
                bail!("connection closed before reaching Connected");
            }
            let connected = matches!(
                message,
                Message::PhaseChanged(ConnectionPhase::Connected { .. })
            );
            profile.update(message)?;
            if connected {
                break;
            }
        }
        profile.close().await;
        server.close().await
    })
    .await
    .context("connect timed out")?
}
