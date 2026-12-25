//! Direct messages between two wallets, over iroh. The same protocol as that of
//! `crates/net` in ../swap-market.

use std::time::Duration;

use anyhow::Context as _;
use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayUrl, SecretKey,
    endpoint::{Connection, RecvStream, SendStream, presets},
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

const ALPN: &[u8] = b"dark-swap/1";
/// Far more than any message of the protocol
const MAX_MESSAGE: usize = 256 * 1024;
/// How long to wait for an answer that takes no work
pub const TIMEOUT: Duration = Duration::from_secs(60);

pub struct Node(Endpoint);

impl Node {
    pub async fn spawn(secret_key: &[u8; 32]) -> anyhow::Result<Self> {
        let endpoint = Endpoint::builder(presets::N0)
            .secret_key(SecretKey::from_bytes(secret_key))
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await?;
        Ok(Self(endpoint))
    }

    pub fn id(&self) -> String {
        self.0.id().to_string()
    }

    /// Returns once others can connect to us, with the URL of our relay
    pub async fn online(&self) -> Option<String> {
        self.0.online().await;
        self.relay()
    }

    pub fn relay(&self) -> Option<String> {
        self.0.addr().relay_urls().next().map(|url| url.to_string())
    }

    /// Look for other ways to reach the network
    pub async fn wake(&self) {
        self.0.network_change().await;
    }

    pub async fn connect(
        &self,
        id: &str,
        relay: Option<&str>,
    ) -> anyhow::Result<Channel> {
        let mut addr = EndpointAddr::new(id.parse::<EndpointId>()?);
        if let Some(relay) = relay {
            addr = addr.with_relay_url(relay.parse::<RelayUrl>()?);
        }
        let connect = async {
            let connection = self.0.connect(addr, ALPN).await?;
            let (send, recv) = connection.open_bi().await?;
            anyhow::Ok(Channel::new(connection, send, recv))
        };
        tokio::time::timeout(Duration::from_secs(30), connect)
            .await
            .ok()
            .and_then(|channel| {
                channel
                    .inspect_err(|err| tracing::warn!("connecting: {err:#}"))
                    .ok()
            })
            .context("The peer is unreachable")
    }

    /// The next connection, or `None` after the node is closed. Its stream
    /// opens with the first message of the peer, so accept the next connection
    /// before that: see [`Incoming::open`].
    pub async fn accept(&self) -> Option<Incoming> {
        loop {
            let incoming = self.0.accept().await?;
            // Whoever fails to connect may try again
            if let Ok(connection) = incoming.await {
                return Some(Incoming(connection));
            }
        }
    }

    pub async fn close(&self) {
        self.0.close().await;
    }
}

pub struct Incoming(Connection);

impl Incoming {
    pub async fn open(self) -> anyhow::Result<Channel> {
        let (send, recv) =
            tokio::time::timeout(TIMEOUT, self.0.accept_bi()).await??;
        Ok(Channel::new(self.0, send, recv))
    }
}

/// Carries JSON, each message after its length
pub struct Channel {
    connection: Connection,
    send: SendStream,
    recv: RecvStream,
}

impl Channel {
    fn new(connection: Connection, send: SendStream, recv: RecvStream) -> Self {
        Self {
            connection,
            send,
            recv,
        }
    }

    /// Id of the other endpoint, which the connection authenticates
    pub fn peer(&self) -> String {
        self.connection.remote_id().to_string()
    }

    pub async fn send(&mut self, message: &Value) -> anyhow::Result<()> {
        let message = message.to_string();
        let len = u32::try_from(message.len())?;
        self.send.write_all(&len.to_be_bytes()).await?;
        self.send.write_all(message.as_bytes()).await?;
        Ok(())
    }

    async fn read(&mut self) -> anyhow::Result<Vec<u8>> {
        let mut len = [0; 4];
        self.recv.read_exact(&mut len).await?;
        let len = u32::from_be_bytes(len) as usize;
        anyhow::ensure!(len <= MAX_MESSAGE, "The peer sent too much");
        let mut message = vec![0; len];
        self.recv.read_exact(&mut message).await?;
        Ok(message)
    }

    /// The next message, whatever it is. Do not go on after an error.
    pub async fn recv_any(
        &mut self,
        timeout: Duration,
    ) -> anyhow::Result<Value> {
        let message = tokio::time::timeout(timeout, self.read())
            .await
            .context("The peer does not answer")?
            .context("The peer is gone")?;
        let message: Value = serde_json::from_slice(&message)
            .context("The peer sent garbage")?;
        if message["t"] == "error" {
            let error = message["error"].as_str().unwrap_or("unknown error");
            let error: String = error
                .chars()
                .filter(|char| !char.is_control())
                .take(200)
                .collect();
            anyhow::bail!("The peer says: {error}");
        }
        Ok(message)
    }

    /// The next message, which must have the expected type
    pub async fn recv<T: DeserializeOwned>(
        &mut self,
        r#type: &str,
        timeout: Duration,
    ) -> anyhow::Result<T> {
        let message = self.recv_any(timeout).await?;
        anyhow::ensure!(message["t"] == r#type, "The peer broke the protocol");
        parse(message)
    }

    /// Tell the peer what went wrong, and hang up
    pub async fn fail(mut self, err: &anyhow::Error) {
        let message = json!({ "t": "error", "error": err.to_string() });
        let _gone = self.send(&message).await;
        self.close_after(Duration::from_secs(1));
    }

    /// Hang up, but give the last message time to arrive
    pub fn close_after(self, delay: Duration) {
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            self.connection.close(0u32.into(), b"bye");
        });
    }
}

pub fn parse<T: DeserializeOwned>(message: Value) -> anyhow::Result<T> {
    T::deserialize(message).context("The peer broke the protocol")
}
