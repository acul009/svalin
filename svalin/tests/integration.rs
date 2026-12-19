#[path = "integration/fixture.rs"]
mod fixture;

use anyhow::{Context, Result, bail};
use fixture::{TIMEOUT, TestServer, USERNAME, fixture, password};
use secrecy::SecretSlice;
use svalin::agent;
use svalin::profile::{
    ConnectionPhase, Message, ProfileState,
    first_connect::{FirstConnect, Login},
    first_connect_in_folder,
};
use svalin::shared::commands::login::LoginDispatcherError;
use svalin::store::agent_store::AgentStore;
use svalin_pki::{Certificate, CertificateType};
use svalin_rpc::rpc::{
    command::dispatcher::DispatcherError, connection::ConnectionDispatchError,
    session::SessionDispatchError,
};
use tokio::{sync::mpsc, time::timeout};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn init() -> Result<(), &'static anyhow::Error> {
    fixture::init_fixture().await.as_ref().map(|_| ())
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

async fn connect_profile(profile: &mut ProfileState) -> Result<mpsc::Receiver<Message>> {
    let mut messages = profile.connect()?;
    loop {
        let message = messages.recv().await.context("connection stream ended")?;
        if matches!(message, Message::ConnectionClosed) {
            bail!("connection closed before reaching Connected");
        }
        let connected = matches!(
            message,
            Message::PhaseChanged(ConnectionPhase::Connected(_))
        );
        profile.update(message)?;
        if connected {
            return Ok(messages);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connect() -> Result<()> {
    let fixture = fixture().await?;
    timeout(TIMEOUT, async {
        let server = fixture.server.run_test_server().await?;
        let mut profile = fixture.profile.restore(&server).await?;
        let _messages = connect_profile(&mut profile).await?;
        profile.close().await;
        server.close().await
    })
    .await
    .context("connect timed out")?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn add_agent() -> Result<()> {
    let fixture = fixture().await?;
    timeout(TIMEOUT, async {
        let server = fixture.server.run_test_server().await?;
        let mut profile = fixture.profile.restore(&server).await?;
        let _messages = connect_profile(&mut profile).await?;

        enroll_agent(&server, &profile, &[]).await?;
        profile.close().await;
        server.close().await
    })
    .await
    .context("agent enrollment timed out")?
}

async fn enroll_agent(
    server: &TestServer,
    profile: &ProfileState,
    earlier: &[Certificate],
) -> Result<Certificate> {
    let dir = tempfile::tempdir()?;
    let waiting = agent::init_in_folder(dir.path(), server.address.clone()).await?;
    let code = waiting.join_code().to_string().parse()?;
    let certificate = profile.server().add_agent_with_code(code).await?;
    waiting.wait_for_init_in_folder(dir.path()).await?;

    assert_eq!(certificate.certificate_type(), CertificateType::Agent);
    assert!(dir.path().join("config.json").is_file());
    let store = AgentStore::open(dir.path().join("agent-store.sqlite")).await?;
    let trust = store.transaction_store().read_trust_store().await?;
    assert_eq!(
        trust.as_reader().get(certificate.spki_hash()).as_ref(),
        Some(&certificate)
    );

    for previous in earlier {
        assert_ne!(previous.spki_hash(), certificate.spki_hash());
        assert_eq!(
            trust.as_reader().get(previous.spki_hash()).as_ref(),
            Some(previous)
        );
    }
    store.close_handle().close().await;
    Ok(certificate)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn add_multiple_agents() -> Result<()> {
    let fixture = fixture().await?;
    timeout(TIMEOUT, async {
        let server = fixture.server.run_test_server().await?;
        let mut profile = fixture.profile.restore(&server).await?;
        let _messages = connect_profile(&mut profile).await?;

        let mut certificates = Vec::new();
        for _ in 0..4 {
            let certificate = enroll_agent(&server, &profile, &certificates).await?;
            certificates.push(certificate);
        }

        profile.close().await;
        server.close().await
    })
    .await
    .context("multiple agent enrollment timed out")?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn add_agents_in_parallel() -> Result<()> {
    let fixture = fixture().await?;
    timeout(TIMEOUT, async {
        let server = fixture.server.run_test_server().await?;
        let mut profile = fixture.profile.restore(&server).await?;
        let _messages = connect_profile(&mut profile).await?;

        let enrollments = (0..4).map(|_| enroll_agent(&server, &profile, &[]));
        let results = futures::future::join_all(enrollments).await;

        profile.close().await;
        server.close().await?;

        let mut agents = std::collections::HashSet::new();
        for (index, result) in results.into_iter().enumerate() {
            let certificate = result.with_context(|| format!("enrolling agent {index}"))?;
            assert!(agents.insert(certificate.spki_hash().clone()));
        }
        Ok(())
    })
    .await
    .context("parallel agent enrollment timed out")?
}
