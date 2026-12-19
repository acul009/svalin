use std::{fs, net::Ipv4Addr, path::Path, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use secrecy::SecretSlice;
use svalin::{
    profile::{self, ProfileState, first_connect::FirstConnect, first_connect_in_folder},
    server::Server,
};
use svalin_rpc::rpc::server::RpcServer;
use tempfile::TempDir;
use tokio::{sync::OnceCell, time::timeout};
use tokio_util::sync::CancellationToken;
use totp_rs::Totp;
use uuid::Uuid;

pub const TIMEOUT: Duration = Duration::from_secs(60);
pub const USERNAME: &str = "admin";

pub fn password() -> SecretSlice<u8> {
    r#"Pässwörd 🔐 東京 ' " \ !@#$%"#.as_bytes().to_vec().into()
}

static FIXTURE: OnceCell<Result<Fixture>> = OnceCell::const_new();

pub struct Fixture {
    pub server: ServerFixture,
    pub profile: ProfileFixture,
    pub totp: Totp,
}

pub struct ServerFixture {
    config: Vec<u8>,
    database: Vec<u8>,
    mls_database: Vec<u8>,
}

pub struct ProfileFixture {
    pub id: Uuid,
    pub metadata: serde_json::Value,
    database: Vec<u8>,
}

pub struct TestServer {
    _cancel: tokio_util::sync::DropGuard,
    server: Server,
    pub address: String,
    dir: TempDir,
}

pub async fn init_fixture() -> &'static Result<Fixture> {
    FIXTURE
        .get_or_init(|| async {
            timeout(TIMEOUT, Fixture::capture())
                .await
                .context("initialization timed out")?
        })
        .await
}

pub async fn fixture() -> Result<&'static Fixture> {
    init_fixture()
        .await
        .as_ref()
        .map_err(|_| anyhow::anyhow!("blocked by init"))
}

impl Fixture {
    async fn capture() -> Result<Self> {
        let dir = TempDir::new()?;
        let server_dir = dir.path().join("server");
        let client_dir = dir.path().join("client");
        let socket = RpcServer::create_socket((Ipv4Addr::LOCALHOST, 0).into())?;
        let address = socket.local_addr()?.to_string();
        let cancel = CancellationToken::new();
        let _guard = cancel.clone().drop_guard();
        let totp = Totp::default();

        // The server only finishes starting once a client has initialized it.
        let initialize = async {
            let FirstConnect::Init(init) =
                first_connect_in_folder(&client_dir, address, "initial".into()).await?
            else {
                bail!("fresh server did not request initialization");
            };
            init.init(USERNAME.into(), password(), totp.clone()).await
        };
        let (server, profile) = tokio::try_join!(
            Server::start_in_folder(&server_dir, socket, cancel),
            initialize,
        )?;

        let id = profile.id();
        profile.close().await;
        server.close(Duration::from_secs(5)).await?;
        drop(server);

        let profile_dir = client_dir.join(id.to_string());
        let server = ServerFixture {
            config: fs::read(server_dir.join("base_config.json"))?,
            database: read_database(&server_dir, "db.sqlite")?,
            mls_database: read_database(&server_dir, "mls-store.sqlite")?,
        };
        let profile = ProfileFixture {
            id,
            metadata: serde_json::from_slice(&fs::read(profile_dir.join("profile.json"))?)?,
            database: read_database(&profile_dir, "client-store.sqlite")?,
        };
        dir.close()?;
        ensure!(
            profile.metadata["username"] == USERNAME,
            "unexpected initial username"
        );
        ensure!(
            profile.metadata["name"] == "initial",
            "unexpected initial profile name"
        );
        Ok(Self {
            server,
            profile,
            totp,
        })
    }
}

fn read_database(dir: &Path, name: &str) -> Result<Vec<u8>> {
    for suffix in ["-wal", "-journal"] {
        let sidecar = dir.join(format!("{name}{suffix}"));
        ensure!(
            !sidecar.try_exists()?,
            "database still has {}",
            sidecar.display()
        );
    }
    fs::read(dir.join(name)).with_context(|| format!("reading {name}"))
}

impl ServerFixture {
    pub async fn run_test_server(&self) -> Result<TestServer> {
        let dir = TempDir::new()?;
        let folder = dir.path().join("server");
        fs::create_dir(&folder)?;
        fs::write(folder.join("base_config.json"), &self.config)?;
        fs::write(folder.join("db.sqlite"), &self.database)?;
        fs::write(folder.join("mls-store.sqlite"), &self.mls_database)?;

        let socket = RpcServer::create_socket((Ipv4Addr::LOCALHOST, 0).into())?;
        let address = socket.local_addr()?.to_string();
        let cancel = CancellationToken::new();
        let guard = cancel.clone().drop_guard();
        let server = Server::start_in_folder(&folder, socket, cancel).await?;
        Ok(TestServer {
            server,
            address,
            dir,
            _cancel: guard,
        })
    }
}

impl ProfileFixture {
    pub async fn restore(&self, server: &TestServer) -> Result<ProfileState> {
        let client = server.client_dir();
        let folder = client.join(self.id.to_string());
        fs::create_dir_all(&folder)?;

        // Each restored server has its own ephemeral port.
        let mut metadata = self.metadata.clone();
        metadata["upstream_address"] = server.address.clone().into();
        fs::write(folder.join("profile.json"), serde_json::to_vec(&metadata)?)?;
        fs::write(folder.join("client-store.sqlite"), &self.database)?;
        profile::unlock_in_folder(&client, self.id, password()).await
    }
}

impl TestServer {
    pub fn client_dir(&self) -> std::path::PathBuf {
        self.dir.path().join("client")
    }

    pub async fn close(self) -> Result<()> {
        self.server.close(Duration::from_secs(5)).await?;
        drop(self.server);
        self.dir.close()?;
        Ok(())
    }
}
