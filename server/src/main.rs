//! Serves compact blocks of dark scruple to light wallets.
//!
//! This is a full node that has no wallet and does not mine, with an HTTP API
//! that is described in `dsw_proto`. Everybody gets the same answers, so it
//! does not learn who owns what. It can see who submits a transaction, though.

use std::{
    collections::HashSet, net::SocketAddr, path::PathBuf, sync::Arc,
    time::Duration,
};

use anyhow::Context as _;
use clap::Parser;
use dark_scruple::{
    mainchain,
    net::resolve_peer_address,
    node::{self, Node},
    types::{Network, net::PeerAddress},
};
use futures::StreamExt as _;

mod api;
mod trees;

use trees::Trees;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Where to store the blockchain. Must not be that of another node.
    #[arg(long)]
    datadir: PathBuf,
    /// Address of the API for wallets. Put a proxy with TLS in front of it.
    #[arg(long, default_value = "127.0.0.1:4180")]
    listen: SocketAddr,
    /// Address for peers of the dark scruple network
    #[arg(long, default_value = "0.0.0.0:4109")]
    net_addr: SocketAddr,
    /// Connect to this peer. Can be repeated.
    #[arg(long = "add-peer")]
    add_peers: Vec<PeerAddress>,
    /// Host name used by the p2p server. Can be repeated.
    #[arg(long = "server-name")]
    server_names: Vec<String>,
    #[arg(long, value_enum, default_value_t)]
    network: Network,
    /// Scruple drivechain slot that the chain uses
    #[arg(
        long,
        default_value_t = 0,
        value_parser = clap::value_parser!(u8)
            .range(0..scruple::drivechain::SLOTS as i64),
    )]
    slot: u8,
    /// Data directory of the scruple node, which has the RPC cookie.
    /// Defaults to scruple's own default.
    #[arg(long)]
    scruple_datadir: Option<PathBuf>,
    /// RPC address of the scruple node. Defaults to scruple's default port on
    /// this machine.
    #[arg(long)]
    scruple_rpc_addr: Option<String>,
}

pub struct Server {
    node: Node,
    trees: Trees,
    /// Counts changes of the tip and the mempool
    revision: tokio::sync::watch::Sender<u64>,
}

fn unix_time() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Run a job that blocks, again and again. Errors are logged and retried.
async fn repeat(
    what: &'static str,
    server: Arc<Server>,
    interval: Duration,
    job: fn(&Server) -> anyhow::Result<()>,
) {
    loop {
        let server = server.clone();
        match tokio::task::spawn_blocking(move || job(&server)).await {
            Ok(Ok(())) => (),
            Ok(Err(err)) => tracing::warn!("{what}: {err:#}"),
            Err(err) => tracing::error!("{what}: {err}"),
        }
        tokio::time::sleep(interval).await;
    }
}

/// The node dials its peers when it starts, and when it loses one, but it gives
/// up in some cases. For example, a peer refuses a server that was restarted
/// until it noticed that the previous connection is dead.
async fn keep_peers(server: Arc<Server>, peers: Vec<PeerAddress>) {
    loop {
        tokio::time::sleep(Duration::from_secs(10)).await;
        if !server.node.get_active_peers().is_empty() {
            continue;
        }
        for peer in &peers {
            let res = match resolve_peer_address(
                server.node.dns_resolver(),
                peer.clone(),
            )
            .await
            {
                Ok(address) => server
                    .node
                    .connect_peer(address)
                    .map_err(anyhow::Error::new),
                Err(err) => Err(anyhow::Error::new(err)),
            };
            if let Err(err) = res {
                tracing::warn!("cannot connect to {peer}: {err:#}");
            }
        }
    }
}

async fn watch_changes(server: Arc<Server>) {
    let mut changes = futures::stream::select(
        server.node.watch_state().boxed(),
        server.node.watch_mempool().boxed(),
    );
    while changes.next().await.is_some() {
        server.revision.send_modify(|revision| *revision += 1);
    }
}

async fn terminated() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::select! {
            _ = terminate.recv() => Ok(()),
            res = tokio::signal::ctrl_c() => res,
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    let runtime = tokio::runtime::Runtime::new()?;
    // The node opens its socket right away
    let _guard = runtime.enter();
    let (fatal_tx, mut fatal_rx) = futures::channel::mpsc::unbounded();
    let main_chain = mainchain::Config {
        rpc_addr: cli.scruple_rpc_addr.unwrap_or_else(|| {
            match cli.network {
                Network::Devnet | Network::Mainnet => "127.0.0.1:18332",
                Network::Testnet => "127.0.0.1:28332",
            }
            .to_owned()
        }),
        data_dir: cli.scruple_datadir.unwrap_or_else(|| {
            scruple::paths::default_data_dir(cli.network.into())
        }),
        network: cli.network,
        slot: cli.slot,
    };
    let node = Node::new(
        node::Config {
            datadir: cli.datadir.clone(),
            bind_addr: cli.net_addr,
            magic_bytes_override: None,
            main_chain,
            add_peers: HashSet::from_iter(cli.add_peers.iter().cloned()),
            server_names: HashSet::from_iter(cli.server_names),
        },
        &runtime,
        fatal_tx,
    )?;
    let server = Arc::new(Server {
        node,
        trees: Trees::load(&cli.datadir)?,
        // Different after a restart, or a wallet could miss a change
        revision: tokio::sync::watch::Sender::new(unix_time() << 20),
    });
    runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind(cli.listen)
            .await
            .with_context(|| format!("cannot listen on {}", cli.listen))?;
        tracing::info!("serving wallets on http://{}", cli.listen);
        tokio::spawn(watch_changes(server.clone()));
        tokio::spawn(keep_peers(server.clone(), cli.add_peers));
        tokio::spawn(repeat(
            "index tree states",
            server.clone(),
            Duration::from_secs(20),
            |server| server.trees.update(&server.node),
        ));
        tokio::select! {
            res = axum::serve(listener, api::router(server)) => anyhow::Ok(res?),
            res = terminated() => anyhow::Ok(res?),
            err = fatal_rx.next() => match err {
                Some(err) => Err(err.into()),
                None => Ok(()),
            },
        }
    })?;
    // Long polls would keep it alive otherwise
    runtime.shutdown_timeout(Duration::from_secs(5));
    Ok(())
}
