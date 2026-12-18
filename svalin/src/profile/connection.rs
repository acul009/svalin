use anyhow::{Context, Result};
use svalin_pki::{Limit, TrustStoreVerifier, Verifier};
use svalin_rpc::rpc::client::RpcClient;
use svalin_rpc::rpc::connection::{Connection, direct_connection::DirectConnection};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::shared::commands::get_user_credentials::GetUserCredential;
use crate::shared::commands::subscribe_trust_store::SubscribeTrustStore;
use crate::store::client_store::ClientStore;

use super::{Connected, ConnectionInfo, ConnectionPhase, Message};

enum ConnectionMessage {
    Upstream(DirectConnection),
    Forward(Message),
    Error(anyhow::Error),
}

pub(super) fn start(
    connection_info: ConnectionInfo,
    client_store: ClientStore,
    cancel: CancellationToken,
) -> mpsc::Receiver<Message> {
    let (conn_send, conn_recv) = mpsc::channel::<ConnectionMessage>(20);
    let (super_send, super_recv) = mpsc::channel::<Message>(20);

    tokio::spawn(connection_closer(conn_recv, super_send, cancel.clone()));
    tokio::spawn(connect_internal(
        conn_send,
        connection_info,
        cancel,
        client_store,
    ));

    super_recv
}

async fn connection_closer(
    mut connection_recv: mpsc::Receiver<ConnectionMessage>,
    super_send: mpsc::Sender<Message>,
    cancel: CancellationToken,
) {
    let mut upstream = None;
    loop {
        tokio::select! {
            _ = super_send.closed() => {
                cancel.cancel();
                break;
            }
            _ = cancel.cancelled() => break,
            message = connection_recv.recv() => match message {
                Some(ConnectionMessage::Upstream(connection)) => upstream = Some(connection),
                Some(ConnectionMessage::Forward(message)) => {
                    if let Err(err) = super_send.send(message).await {
                        tracing::error!(%err, "failed to forward connection message");
                    }
                }
                Some(ConnectionMessage::Error(err)) => {
                    tracing::error!(?err, "connection failed");
                    cancel.cancel();
                    break;
                }
                None => break,
            },
        }
    }

    let drain = async {
        if let Err(err) = super_send
            .send(Message::PhaseChanged(ConnectionPhase::Disconnecting))
            .await
        {
            tracing::error!(%err, "failed to send Disconnecting");
        }

        while let Some(message) = connection_recv.recv().await {
            match message {
                ConnectionMessage::Upstream(connection) => upstream = Some(connection),
                ConnectionMessage::Forward(message) => {
                    if let Err(err) = super_send.send(message).await {
                        tracing::error!(%err, "failed to forward connection message");
                    }
                }
                ConnectionMessage::Error(err) => {
                    tracing::error!(?err, "connection failed during shutdown");
                }
            }
        }
    };

    if tokio::time::timeout(std::time::Duration::from_secs(5), drain)
        .await
        .is_err()
    {
        tracing::error!("timed out draining connection messages");
    }

    if let Some(connection) = upstream {
        connection.close(0u32.into(), b"graceful shutdown, goodbye");
    }

    if let Err(err) = super_send.send(Message::ConnectionClosed).await {
        tracing::error!(%err, "failed to send ConnectionClosed");
    }
}

async fn connect_internal(
    send: mpsc::Sender<ConnectionMessage>,
    connection_info: ConnectionInfo,
    cancel: CancellationToken,
    client_store: ClientStore,
) {
    async fn start_connection(
        send: mpsc::Sender<ConnectionMessage>,
        connection_info: ConnectionInfo,
        cancel: CancellationToken,
        client_store: ClientStore,
    ) -> Result<()> {
        let transactions = client_store.transaction_store();
        let writer = transactions.read_trust_store().await?;
        send.send(ConnectionMessage::Forward(Message::TrustStoreLoaded(
            writer.reader(),
        )))
        .await
        .map_err(|_| anyhow::anyhow!("connection closer stopped after loading trust store"))?;

        let rpc = RpcClient::connect(
            &connection_info.upstream_address,
            Some(&connection_info.device_credential),
            TrustStoreVerifier::new(writer.reader())
                .server_only()
                .to_tls_verifier(),
            cancel.clone(),
        )
        .await?;

        send.send(ConnectionMessage::Upstream(rpc.upstream_connection()))
            .await
            .map_err(|_| anyhow::anyhow!("connection closer stopped during connect"))?;

        send.send(ConnectionMessage::Forward(Message::PhaseChanged(
            ConnectionPhase::SynchronizingTrustStore,
        )))
        .await
        .map_err(|_| anyhow::anyhow!("connection closer stopped before trust store sync"))?;

        let (trust_store_updates, mut updates) = broadcast::channel(16);
        let (ready_send, ready_recv) = oneshot::channel();
        let subscription = SubscribeTrustStore::new(
            writer,
            transactions.clone(),
            Some(trust_store_updates.clone()),
            ready_send,
            cancel.clone(),
        );
        let upstream = rpc.upstream_connection();
        let error_send = send.clone();
        tokio::spawn(async move {
            if let Err(err) = upstream.dispatch(subscription).await {
                if let Err(err) = error_send.send(ConnectionMessage::Error(err.into())).await {
                    tracing::error!(?err, "failed to report trust store subscription failure");
                }
            }
        });

        ready_recv
            .await
            .context("trust store subscription ended before initial sync completed")?;

        send.send(ConnectionMessage::Forward(Message::TrustStoreReady))
            .await
            .map_err(|_| anyhow::anyhow!("connection closer stopped after trust store sync"))?;

        let update_send = send.clone();
        tokio::spawn(async move {
            while let Some(update) = cancel.run_until_cancelled(updates.recv()).await {
                match update {
                    // A refresh reads the latest state even if we missed some digests.
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                }
                let message = ConnectionMessage::Forward(Message::TrustStoreUpdated);
                if update_send.send(message).await.is_err() {
                    break;
                }
            }
        });

        send.send(ConnectionMessage::Forward(Message::PhaseChanged(
            ConnectionPhase::LoadingUserCredential,
        )))
        .await
        .map_err(|_| anyhow::anyhow!("connection closer stopped before loading user credential"))?;

        let response = rpc
            .upstream_connection()
            .dispatch(GetUserCredential)
            .await?;
        let key = response
            .params
            .derive_encryption_key(connection_info.password)
            .await?;
        let user_credential = response.credential.decrypt(&key)?;

        send.send(ConnectionMessage::Forward(Message::PhaseChanged(
            ConnectionPhase::StartingBackgroundJobs,
        )))
        .await
        .map_err(|_| {
            anyhow::anyhow!("connection closer stopped before starting background jobs")
        })?;

        // TODO: Initialize and spawn the remaining background jobs.

        send.send(ConnectionMessage::Forward(Message::PhaseChanged(
            ConnectionPhase::Connected(Connected {
                client: rpc,
                credential: user_credential,
                trust_store_updates,
            }),
        )))
        .await
        .map_err(|_| anyhow::anyhow!("connection closer stopped before reporting Connected"))?;

        Ok(())
    }

    let result =
        start_connection(send.clone(), connection_info, cancel.clone(), client_store).await;
    if let Err(err) = result {
        cancel.cancel();
        if let Err(err) = send.send(ConnectionMessage::Error(err)).await {
            tracing::error!(?err, "failed to report connection startup failure");
        }
    }
}
