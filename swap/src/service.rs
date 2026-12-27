//! Runs swaps in the background, next to the engine that syncs the wallet.
//!
//! Functions of [`Swaps`] block, some for minutes, so user interfaces should
//! call them on another thread. [`Swaps::snapshot`] does not.

use std::{
    collections::HashSet,
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Duration,
};

use anyhow::{Context as _, ensure};
use dark_scruple_types::Amount;
use dsw_core::engine::{Engine, unix_time};
use parking_lot::Mutex;
use zeroize::Zeroizing;

use crate::{
    config::{Backend, Config, FEE},
    lightning::{Balance, Lightning},
    market::{Market, Offer, Side},
    net::{self, Channel, Incoming, Node, TIMEOUT},
    store::{Store, Summary},
    swap::{Release, Take},
};

/// Offers expire unless they are published again, in seconds
const RENEW: u64 = 4 * 60;
/// How often to look at swaps if there is no new block
const INTERVAL: u64 = 15;
/// The device must have slept if this many seconds are missing
const SLEPT: u64 = 30;

/// An offer that somebody is taking
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Negotiation {
    pub pubkey: String,
    pub step: &'static str,
}

#[derive(Clone, Default)]
pub struct Snapshot {
    /// `None` until the Lightning wallet is open
    pub lightning: Option<Balance>,
    pub lightning_error: Option<String>,
    /// Whether offers can be made and taken
    pub is_online: bool,
    pub market_error: Option<String>,
    /// Those of others
    pub offers: Vec<Offer>,
    pub own_offer: Option<Offer>,
    pub negotiation: Option<Negotiation>,
    /// Newest first
    pub swaps: Vec<Summary>,
}

impl Snapshot {
    /// Whether a swap still needs this wallet
    pub fn is_swapping(&self) -> bool {
        self.negotiation.is_some()
            || self.swaps.iter().any(|swap| !swap.status.is_final())
    }
}

#[derive(Default)]
struct State {
    balance: Option<Balance>,
    lightning_error: Option<String>,
    market_error: Option<String>,
    is_online: bool,
    negotiation: Option<Negotiation>,
    /// Swaps that something is happening to
    busy: HashSet<String>,
}

pub(crate) struct Inner {
    pub(crate) engine: Arc<Engine>,
    pub(crate) store: Store,
    dir: PathBuf,
    phrase: Zeroizing<String>,
    on_change: Box<dyn Fn() + Send + Sync>,
    config: OnceLock<Config>,
    lightning: OnceLock<Lightning>,
    market: OnceLock<Market>,
    node: OnceLock<Node>,
    state: Mutex<State>,
    snapshot: Mutex<Arc<Snapshot>>,
}

/// Marks a swap as busy, until it is dropped
pub(crate) struct SwapLock<'a>(&'a Inner, String);

impl Drop for SwapLock<'_> {
    fn drop(&mut self) {
        self.0.state.lock().busy.remove(&self.1);
    }
}

/// Only one offer is negotiated at a time, so that both cannot count on the
/// same coins
struct NegotiationLock<'a>(&'a Inner);

impl Drop for NegotiationLock<'_> {
    fn drop(&mut self) {
        self.0.state.lock().negotiation = None;
        self.0.publish();
    }
}

impl Inner {
    pub(crate) fn config(&self) -> anyhow::Result<&Config> {
        self.config.get().context("The wallet is not connected yet")
    }

    pub(crate) fn lightning(&self) -> anyhow::Result<&Lightning> {
        self.lightning
            .get()
            .context("The Lightning wallet is not open yet")
    }

    fn market(&self) -> anyhow::Result<&Market> {
        self.market.get().context("The market is not open yet")
    }

    pub(crate) fn node(&self) -> anyhow::Result<&Node> {
        self.node.get().context("The market is not open yet")
    }

    /// Of the best block, which deadlines are checked against
    pub(crate) fn height(&self) -> anyhow::Result<u32> {
        let snapshot = self.engine.snapshot();
        snapshot
            .height
            .filter(|_| snapshot.is_synced())
            .context("The wallet is not synced")
    }

    pub(crate) fn lock_swap(&self, id: &str) -> Option<SwapLock<'_>> {
        self.state
            .lock()
            .busy
            .insert(id.to_owned())
            .then(|| SwapLock(self, id.to_owned()))
    }

    fn lock_negotiation(
        &self,
        offer: &Offer,
    ) -> anyhow::Result<NegotiationLock<'_>> {
        {
            let mut state = self.state.lock();
            ensure!(state.negotiation.is_none(), "another swap is starting");
            state.negotiation = Some(Negotiation {
                pubkey: offer.pubkey.clone(),
                step: "Connecting",
            });
        }
        self.publish();
        Ok(NegotiationLock(self))
    }

    /// Tell the user what a negotiation is doing
    pub(crate) fn step(&self, step: &'static str) {
        if let Some(negotiation) = &mut self.state.lock().negotiation {
            negotiation.step = step;
        }
        self.publish();
    }

    pub(crate) fn publish(&self) {
        {
            // Lock both, so that an old snapshot cannot replace a newer one
            let state = self.state.lock();
            let mut snapshot = self.snapshot.lock();
            *snapshot = Arc::new(Snapshot {
                lightning: state.balance,
                lightning_error: state.lightning_error.clone(),
                is_online: state.is_online,
                market_error: state.market_error.clone(),
                offers: self
                    .market
                    .get()
                    .map(Market::offers)
                    .unwrap_or_default(),
                own_offer: self.store.identity().offer,
                negotiation: state.negotiation.clone(),
                swaps: self
                    .store
                    .swaps()
                    .iter()
                    .map(|swap| swap.summary())
                    .collect(),
            });
        }
        (self.on_change)();
    }

    /// Whether there are enough coins to sell so many of them
    pub(crate) fn check_coins(&self, grains: u64) -> anyhow::Result<()> {
        // The escrow pays for a later transaction as well
        let needed = [FEE, FEE]
            .into_iter()
            .try_fold(Amount::from_grains(grains), Amount::checked_add)
            .context("amount overflow")?;
        ensure!(
            self.engine.snapshot().balance.spendable >= needed,
            "Not enough spendable coins"
        );
        Ok(())
    }

    pub(crate) async fn check_sats(&self, sats: u64) -> anyhow::Result<()> {
        let lightning = self.lightning()?;
        ensure!(
            lightning.balance().await?.available
                >= lightning.cost(sats).await?,
            "Not enough sats"
        );
        Ok(())
    }

    async fn check_funds(
        &self,
        offer: &Offer,
        is_maker: bool,
    ) -> anyhow::Result<()> {
        self.height()?;
        self.lightning()?;
        if (offer.side == Side::Sell) == is_maker {
            self.check_coins(offer.grains)
        } else {
            self.check_sats(offer.sats).await
        }
    }

    async fn update_balance(&self) {
        let Ok(lightning) = self.lightning() else {
            return;
        };
        let result = lightning.balance().await;
        {
            let mut state = self.state.lock();
            let error = result.as_ref().err().map(|err| format!("{err:#}"));
            let balance = result.ok().or(state.balance);
            if state.balance == balance && state.lightning_error == error {
                return;
            }
            state.balance = balance;
            state.lightning_error = error;
        }
        self.publish();
    }

    /// Everything that goes on until the wallet is closed
    async fn run(self: Arc<Self>) -> anyhow::Result<()> {
        self.publish();
        let network = loop {
            if let Some(network) = &self.engine.snapshot().network {
                break network.clone();
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        };
        let config = self.config.get_or_init(|| {
            Config::new(&network).expect("the engine checked the network")
        });
        self.release_unused()?;
        tokio::spawn(self.clone().open_lightning());
        tokio::spawn(self.clone().open_market());
        let interval = match config.backend {
            Backend::Bark { .. } => INTERVAL,
            Backend::Fake { .. } => 1,
        };
        let mut last_height = None;
        let mut last_run = 0;
        let mut last_tick = unix_time();
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let now = unix_time();
            if now > last_tick + SLEPT {
                tracing::info!("woke up after {} seconds", now - last_tick);
                self.wake().await;
            }
            last_tick = now;
            let height = self.height().ok();
            if height == last_height && now < last_run + interval {
                continue;
            }
            (last_height, last_run) = (height, now);
            let inner = self.clone();
            tokio::spawn(async move { inner.update_balance().await });
            if height.is_none() || self.lightning.get().is_none() {
                continue;
            }
            for swap in self.store.swaps() {
                let inner = self.clone();
                tokio::spawn(async move { inner.advance(&swap.id).await });
            }
        }
    }

    /// Give back what was reserved for a swap that never started, because the
    /// wallet was closed in the middle of it
    fn release_unused(&self) -> anyhow::Result<()> {
        let swaps = self.store.swaps();
        for txid in self.engine.held_transactions()? {
            let is_used = swaps.iter().any(|swap| {
                swap.funding
                    .as_ref()
                    .is_some_and(|funding| funding.txid == txid)
            });
            if !is_used {
                tracing::info!("releasing {txid}");
                self.engine.release(&txid)?;
            }
        }
        Ok(())
    }

    /// Connections are dead after a device slept
    async fn wake(&self) {
        if let Some(lightning) = self.lightning.get() {
            lightning.wake();
        }
        if let Some(node) = self.node.get() {
            node.wake().await;
        }
        self.publish_offer().await;
    }

    async fn open_lightning(self: Arc<Self>) {
        let Ok(config) = self.config() else { return };
        let mut delay = Duration::from_secs(5);
        loop {
            let result =
                Lightning::open(&config.backend, &self.dir, &self.phrase).await;
            match result {
                Ok(lightning) => {
                    let _opened_twice = self.lightning.set(lightning);
                    self.state.lock().lightning_error = None;
                    return self.update_balance().await;
                }
                Err(err) => {
                    tracing::warn!("opening the Lightning wallet: {err:#}");
                    self.state.lock().lightning_error =
                        Some(format!("{err:#}"));
                    self.publish();
                }
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(120));
        }
    }

    fn set_market_error(&self, error: Option<String>) {
        {
            let mut state = self.state.lock();
            if state.market_error == error {
                return;
            }
            state.market_error = error;
        }
        self.publish();
    }

    async fn open_market(self: Arc<Self>) {
        let mut delay = Duration::from_secs(5);
        while let Err(err) = self.connect_market().await {
            tracing::warn!("opening the market: {err:#}");
            self.set_market_error(Some(format!("{err:#}")));
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(120));
        }
        self.set_market_error(None);
        tokio::spawn(self.clone().follow_market());
        tokio::spawn(self.clone().accept());
        let Ok(node) = self.node() else { return };
        node.online().await;
        self.state.lock().is_online = true;
        self.publish();
        loop {
            let delay = if self.publish_offer().await {
                RENEW
            } else {
                INTERVAL
            };
            tokio::time::sleep(Duration::from_secs(delay)).await;
        }
    }

    async fn connect_market(&self) -> anyhow::Result<()> {
        let config = self.config()?;
        let identity = self.store.identity();
        if self.market.get().is_none() {
            let market =
                Market::open(&config.relays, config.market, &identity.nostr)
                    .await?;
            let _opened_twice = self.market.set(market);
        }
        if self.node.get().is_none() {
            let _opened_twice =
                self.node.set(Node::spawn(&identity.iroh).await?);
        }
        Ok(())
    }

    async fn follow_market(self: Arc<Self>) {
        let Ok(market) = self.market() else { return };
        loop {
            if let Err(err) = market.follow(|| self.publish()).await {
                self.set_market_error(Some(format!("{err:#}")));
            }
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    }

    /// Publish our offer again, before it expires. Returns whether nothing is
    /// left to do.
    async fn publish_offer(&self) -> bool {
        // Also shows that offers of others expired
        self.publish();
        let (Some(mut offer), Ok(market), Ok(node)) =
            (self.store.identity().offer, self.market(), self.node())
        else {
            return true;
        };
        if self.state.lock().negotiation.is_some() {
            return false;
        }
        offer.relay = node.relay();
        let result = async {
            self.check_funds(&offer, true)
                .await
                .context("Your offer is paused")?;
            self.store.set_offer(Some(offer.clone()))?;
            market.publish(Some(&offer)).await
        }
        .await;
        let is_published = result.is_ok();
        self.set_market_error(result.err().map(|err| format!("{err:#}")));
        is_published
    }

    async fn make_offer(
        self: Arc<Self>,
        side: Side,
        grains: u64,
        sats: u64,
    ) -> anyhow::Result<()> {
        let (market, node) = (self.market()?, self.node()?);
        ensure!(
            self.state.lock().is_online,
            "The market is not connected yet"
        );
        ensure!(grains > 0 && sats > 0, "Enter both amounts");
        let offer = Offer {
            pubkey: market.pubkey(),
            side,
            grains,
            sats,
            node: node.id(),
            relay: node.relay(),
        };
        ensure!(
            self.state.lock().negotiation.is_none(),
            "Another swap is starting"
        );
        self.check_funds(&offer, true).await?;
        market.publish(Some(&offer)).await?;
        self.store.set_offer(Some(offer))?;
        self.publish();
        Ok(())
    }

    async fn remove_offer(self: Arc<Self>) -> anyhow::Result<()> {
        if self.store.identity().offer.is_none() {
            return Ok(());
        }
        self.store.set_offer(None)?;
        self.publish();
        self.market()?.publish(None).await
    }

    async fn take_offer(self: Arc<Self>, offer: Offer) -> anyhow::Result<()> {
        ensure!(
            self.market()?.offers().contains(&offer),
            "The offer is gone"
        );
        let _lock = self.lock_negotiation(&offer)?;
        self.check_funds(&offer, false).await?;
        let channel = self
            .node()?
            .connect(&offer.node, offer.relay.as_deref())
            .await?;
        self.negotiate_and_close(&offer, channel, None).await
    }

    async fn negotiate_and_close(
        &self,
        offer: &Offer,
        mut channel: Channel,
        take: Option<&Take>,
    ) -> anyhow::Result<()> {
        match self.negotiate(offer, &mut channel, take).await {
            Ok(swap) => {
                tracing::info!("agreed on swap {}", swap.id);
                channel.close_after(Duration::from_secs(5));
                Ok(())
            }
            Err(err) => {
                channel.fail(&err).await;
                Err(err)
            }
        }
    }

    async fn accept(self: Arc<Self>) {
        let Ok(node) = self.node() else { return };
        while let Some(incoming) = node.accept().await {
            let inner = self.clone();
            tokio::spawn(async move {
                if let Err(err) = inner.answer(incoming).await {
                    tracing::warn!("a peer failed: {err:#}");
                }
            });
        }
    }

    /// Somebody connected to us
    async fn answer(&self, incoming: Incoming) -> anyhow::Result<()> {
        let mut channel = incoming.open().await?;
        let message = channel.recv_any(TIMEOUT).await?;
        let result = match message["t"].as_str() {
            Some("release") => match net::parse::<Release>(message) {
                Ok(message) => {
                    self.answer_release(&mut channel, &message).await
                }
                Err(err) => Err(err),
            },
            Some("take") => match self.check_take(message).await {
                Ok((offer, take, _lock)) => {
                    self.negotiate_and_close(&offer, channel, Some(&take))
                        .await?;
                    drop(_lock);
                    // Whoever is late gets an error
                    self.store.set_offer(None)?;
                    self.publish();
                    return self.market()?.publish(None).await;
                }
                Err(err) => Err(err),
            },
            _ => Err(anyhow::anyhow!("unknown request")),
        };
        match &result {
            Ok(()) => channel.close_after(Duration::from_secs(5)),
            Err(err) => channel.fail(err).await,
        }
        result
    }

    async fn check_take(
        &self,
        message: serde_json::Value,
    ) -> anyhow::Result<(Offer, Take, NegotiationLock<'_>)> {
        let take: Take = net::parse(message)?;
        let offer = self
            .store
            .identity()
            .offer
            .filter(|offer| take.is_for(offer))
            .context("the offer is gone")?;
        let lock = self
            .lock_negotiation(&offer)
            .ok()
            .context("someone else is taking the offer")?;
        self.check_funds(&offer, true).await?;
        Ok((offer, take, lock))
    }
}

pub struct Swaps {
    inner: Arc<Inner>,
    /// `None` only while it is dropped
    runtime: Option<tokio::runtime::Runtime>,
}

impl Swaps {
    /// Go on with the swaps that are stored in the directory, which is that of
    /// the wallet. `on_change` is called whenever there is another snapshot.
    pub fn start(
        engine: Arc<Engine>,
        dir: &Path,
        phrase: &str,
        on_change: impl Fn() + Send + Sync + 'static,
    ) -> anyhow::Result<Self> {
        // Several libraries use TLS, and leave the choice to the program
        let _already_chosen =
            rustls::crypto::ring::default_provider().install_default();
        let inner = Arc::new(Inner {
            engine,
            store: Store::open(dir)?,
            dir: dir.to_owned(),
            phrase: Zeroizing::new(phrase.to_owned()),
            on_change: Box::new(on_change),
            config: OnceLock::new(),
            lightning: OnceLock::new(),
            market: OnceLock::new(),
            node: OnceLock::new(),
            state: Mutex::default(),
            snapshot: Mutex::default(),
        });
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("swaps")
            .enable_all()
            .build()?;
        runtime.spawn({
            let inner = inner.clone();
            async move {
                if let Err(err) = inner.clone().run().await {
                    tracing::error!("swaps: {err:#}");
                    inner.set_market_error(Some(format!("{err:#}")));
                }
            }
        });
        Ok(Self {
            inner,
            runtime: Some(runtime),
        })
    }

    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.inner.snapshot.lock().clone()
    }

    fn wait<T: Send + 'static>(
        &self,
        work: impl Future<Output = anyhow::Result<T>> + Send + 'static,
    ) -> anyhow::Result<T> {
        let runtime = self.runtime.as_ref().context("closed")?;
        runtime.block_on(runtime.spawn(work))?
    }

    /// Replaces the offer that was made before
    pub fn make_offer(
        &self,
        side: Side,
        grains: u64,
        sats: u64,
    ) -> anyhow::Result<()> {
        self.wait(self.inner.clone().make_offer(side, grains, sats))
    }

    pub fn remove_offer(&self) -> anyhow::Result<()> {
        self.wait(self.inner.clone().remove_offer())
    }

    /// Returns once both have signed, which can take minutes. The swap goes on
    /// in the background.
    pub fn take_offer(&self, offer: Offer) -> anyhow::Result<()> {
        self.wait(self.inner.clone().take_offer(offer))
    }

    /// Ask the buyer to give the escrow back
    pub fn cancel(&self, id: &str) -> anyhow::Result<()> {
        let inner = self.inner.clone();
        let id = id.to_owned();
        self.wait(async move { inner.request_release(&id).await })
    }

    pub fn create_invoice(&self, sats: u64) -> anyhow::Result<String> {
        let inner = self.inner.clone();
        self.wait(async move {
            inner
                .lightning()?
                .create_invoice(sats, "Dark Scruple wallet")
                .await
        })
    }

    pub fn ark_address(&self) -> anyhow::Result<String> {
        let inner = self.inner.clone();
        self.wait(async move { inner.lightning()?.ark_address().await })
    }

    /// Pay an invoice, a Lightning or Ark address, or a bitcoin address.
    /// Invoices usually say how much.
    pub fn send_sats(
        &self,
        payment: &str,
        sats: Option<u64>,
    ) -> anyhow::Result<()> {
        let inner = self.inner.clone();
        let payment = payment.trim().to_owned();
        self.wait(async move {
            inner.lightning()?.send_to(&payment, sats).await?;
            inner.update_balance().await;
            Ok(())
        })
    }
}

impl Drop for Swaps {
    fn drop(&mut self) {
        let Some(runtime) = self.runtime.take() else {
            return;
        };
        let inner = self.inner.clone();
        runtime.spawn(async move {
            if let Some(node) = inner.node.get() {
                node.close().await;
            }
            if let Some(market) = inner.market.get() {
                market.close().await;
            }
        });
        // Bark keeps its files locked for as long as its tasks run
        runtime.shutdown_timeout(Duration::from_secs(3));
    }
}
