//! Keeps a wallet in sync, in the background.
//!
//! Functions of [`Engine`] block, and some take seconds, so user interfaces
//! should call them on another thread. [`Engine::snapshot`] does not.

use std::{
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::Context as _;
use dark_scruple_types::light::{Info, Status};
use dark_scruple_types::{
    Amount, ShieldedAddress, Transaction, Txid,
    orchard::{Anchor, FullViewingKey, MerklePath, Note, Nullifier, Scope},
};
use parking_lot::{Condvar, Mutex};

use crate::{
    client::{self, Birthday, Client},
    keys::Keys,
    wallet::{
        Balance, Entry, EscrowChange, EscrowNote, Finished, Order, Prepared,
        Source, Wallet,
    },
};

/// Blocks in each request. Few enough to show progress on slow connections.
const BATCH: u32 = 500;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    /// From somebody, or from this wallet
    Received,
    /// Fees of a block that was mined for this wallet
    Mined,
    /// From scruple
    Deposited,
    Sent,
    /// Into the escrow of a swap
    ToSwap,
    /// Out of the escrow of a swap
    FromSwap,
    /// Only paid a fee, for example to cancel another transaction
    ToSelf,
}

/// Something that happened to the wallet, as users see it
#[derive(Clone, Debug)]
pub struct Activity {
    /// Unique, and stays the same
    pub id: String,
    pub kind: Kind,
    /// Without the fee
    pub amount: Amount,
    /// If this wallet paid it
    pub fee: Option<Amount>,
    pub time: Option<u64>,
    pub height: Option<u32>,
    pub confirmations: u32,
    pub txid: Option<Txid>,
    /// Who was paid, if that is known
    pub address: Option<String>,
    /// Whether the fee can be raised, or the transaction cancelled
    pub replaceable: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub address: String,
    pub balance: Balance,
    /// The most that can be paid at once, and the fee for that
    pub max_payment: Amount,
    pub max_payment_fee: Amount,
    /// Newest first
    pub activity: Vec<Activity>,
    /// Last block that was scanned
    pub height: Option<u32>,
    /// Where scanning started
    pub birthday: u32,
    /// Best block of the server
    pub target: Option<u32>,
    /// Why the wallet cannot sync right now
    pub error: Option<String>,
    pub network: Option<String>,
    pub slot: Option<u8>,
}

impl Snapshot {
    pub fn is_synced(&self) -> bool {
        self.error.is_none()
            && self.target.is_some()
            && self.height >= self.target
    }

    /// Whether the user should know that the wallet is behind. Every new block
    /// makes it so for a moment, which is not worth mentioning.
    pub fn is_catching_up(&self) -> bool {
        const TOLERATED: u32 = 2;
        match (self.height, self.target) {
            (Some(height), Some(target)) => {
                height.saturating_add(TOLERATED) < target
            }
            _ => true,
        }
    }

    /// How much was scanned, from 0 to 1
    pub fn progress(&self) -> f32 {
        let Some(target) = self.target else {
            return 0.0;
        };
        let total = target.saturating_sub(self.birthday).max(1);
        let done = self.height.map_or(0, |height| {
            height.saturating_sub(self.birthday).min(total)
        });
        done as f32 / total as f32
    }
}

struct State {
    /// `None` once the engine was shut down
    wallet: Option<Wallet>,
    info: Option<Info>,
    status: Option<Status>,
    error: Option<String>,
}

struct Shared {
    client: Mutex<Client>,
    birthday: Birthday,
    state: Mutex<State>,
    /// Wakes the sync thread when it waits to try again
    wake: Condvar,
    snapshot: Mutex<Arc<Snapshot>>,
    on_change: Box<dyn Fn() + Send + Sync>,
    /// Two transactions at once could spend the same notes
    sending: Mutex<()>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Submission {
    Accepted,
    /// The server could not be reached. The wallet will keep trying.
    Queued,
}

/// A transaction that funds an escrow, which was not sent to anyone
pub struct Funding {
    pub transaction: Transaction,
    /// The one that is in the escrow
    pub note: Note,
}

pub struct Engine(Arc<Shared>);

pub fn unix_time() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Refuse servers of networks that this version does not know
fn check_network(info: &Info) -> anyhow::Result<()> {
    anyhow::ensure!(
        ["mainnet", "testnet", "devnet"].contains(&info.network.as_str()),
        "The server uses an unknown network"
    );
    Ok(())
}

impl Engine {
    /// Open the wallet in the directory, and sync it from now on.
    /// `on_change` is called whenever there is another snapshot.
    pub fn start(
        dir: &Path,
        keys: Keys,
        server: &str,
        birthday: Birthday,
        on_change: impl Fn() + Send + Sync + 'static,
    ) -> anyhow::Result<Self> {
        let wallet = Wallet::open(dir, keys)?;
        let shared = Arc::new(Shared {
            client: Mutex::new(Client::new(server)),
            birthday,
            state: Mutex::new(State {
                wallet: Some(wallet),
                info: None,
                status: None,
                error: None,
            }),
            wake: Condvar::new(),
            snapshot: Mutex::default(),
            on_change: Box::new(on_change),
            sending: Mutex::new(()),
        });
        shared.publish()?;
        std::thread::Builder::new().name("sync".to_owned()).spawn({
            let shared = shared.clone();
            move || shared.run()
        })?;
        Ok(Self(shared))
    }

    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.0.snapshot.lock().clone()
    }

    /// Stop, and close the wallet's files
    pub fn shutdown(&self) {
        self.0.state.lock().wallet = None;
        self.0.wake.notify_all();
    }

    /// Use another server, which has to follow the same chain
    pub fn set_server(&self, url: &str) -> anyhow::Result<()> {
        let client = Client::new(url);
        let info = client.info()?;
        check_network(&info)?;
        {
            let mut state = self.0.state.lock();
            check_chain(state.wallet()?.chain_id(), &info)?;
            // The sync thread connects to it
            state.info = None;
            state.status = None;
            state.error = None;
            *self.0.client.lock() = client;
        }
        self.0.wake.notify_all();
        self.0.publish()
    }

    /// Try again now, if the server could not be reached
    pub fn retry(&self) {
        self.0.wake.notify_all();
    }

    pub fn new_address(&self) -> anyhow::Result<ShieldedAddress> {
        let address = self.0.state.lock().wallet()?.new_address()?;
        self.0.publish()?;
        Ok(address)
    }

    pub fn estimate_fee(&self, order: &Order) -> anyhow::Result<Amount> {
        self.0.state.lock().wallet()?.estimate_fee(order)
    }

    /// Create a transaction, and send it. Takes a few seconds.
    pub fn send(&self, order: Order) -> anyhow::Result<(Txid, Submission)> {
        self.send_with(|wallet| wallet.prepare(order))
    }

    /// Replace a transaction by one that pays a higher fee, or that returns the
    /// funds
    pub fn replace(
        &self,
        txid: Txid,
        cancel: bool,
    ) -> anyhow::Result<(Txid, Submission)> {
        self.send_with(|wallet| wallet.prepare_replacement(txid, cancel))
    }

    fn send_with(
        &self,
        prepare: impl FnOnce(&Wallet) -> anyhow::Result<Prepared>,
    ) -> anyhow::Result<(Txid, Submission)> {
        let _guard = self.0.sending.lock();
        let prepared = prepare(self.0.state.lock().wallet()?)?;
        // Syncing goes on in the meantime
        let finished = prepared.finish()?;
        let txid = finished.transaction.txid();
        self.0
            .state
            .lock()
            .wallet()?
            .add_outgoing(&finished, unix_time())?;
        let result = self.submit(&finished, txid);
        self.0.publish()?;
        result.map(|submission| (txid, submission))
    }

    fn submit(
        &self,
        finished: &Finished,
        txid: Txid,
    ) -> anyhow::Result<Submission> {
        let result = self.0.client().submit(&finished.transaction);
        let mut state = self.0.state.lock();
        let wallet = state.wallet()?;
        match result {
            Ok(()) => {
                wallet.confirm_outgoing(finished)?;
                Ok(Submission::Accepted)
            }
            Err(client::Error::Rejected(reason)) => {
                wallet.remove_outgoing(&txid)?;
                anyhow::bail!("The transaction was rejected: {reason}")
            }
            Err(err) => {
                tracing::warn!("will submit {txid} later: {err}");
                Ok(Submission::Queued)
            }
        }
    }

    /// Create a transaction that pays into an escrow, which has to be watched
    /// already. Its notes are reserved until it is mined, or given up with
    /// [`Self::release`]. Takes a few seconds.
    pub fn fund_escrow(
        &self,
        fvk: &FullViewingKey,
        value: Amount,
    ) -> anyhow::Result<Funding> {
        let _guard = self.0.sending.lock();
        let address = ShieldedAddress(fvk.address_at(0u32, Scope::External));
        let prepared = self.0.state.lock().wallet()?.prepare(Order {
            payment: Some((address, value)),
            is_escrow: true,
        })?;
        let finished = prepared.finish()?;
        let ivk = fvk.to_ivk(Scope::External);
        let bundle = &finished.transaction.orchard_bundle;
        let [(_, note)] = bundle.decrypt_outputs_with_keys(&[ivk])[..] else {
            anyhow::bail!("expected a single escrow note");
        };
        self.0
            .state
            .lock()
            .wallet()?
            .add_outgoing(&finished, unix_time())?;
        self.0.publish()?;
        Ok(Funding {
            transaction: finished.transaction,
            note,
        })
    }

    /// Transactions of [`Self::fund_escrow`] that were not mined yet
    pub fn held_transactions(&self) -> anyhow::Result<Vec<Txid>> {
        Ok(self.0.state.lock().wallet()?.held_transactions())
    }

    /// Give up a transaction that nobody has seen
    pub fn release(&self, txid: &Txid) -> anyhow::Result<()> {
        self.0.state.lock().wallet()?.remove_outgoing(txid)?;
        self.0.publish()
    }

    pub fn swap_address(&self) -> anyhow::Result<ShieldedAddress> {
        Ok(self.0.state.lock().wallet()?.swap_address())
    }

    pub fn watch_escrow(&self, fvk: &FullViewingKey) -> anyhow::Result<()> {
        self.0.state.lock().wallet()?.watch_escrow(fvk)
    }

    pub fn forget_escrow(&self, fvk: &FullViewingKey) -> anyhow::Result<()> {
        self.0.state.lock().wallet()?.forget_escrow(fvk)
    }

    pub fn escrow_notes(
        &self,
        fvk: &FullViewingKey,
    ) -> anyhow::Result<Vec<EscrowNote>> {
        Ok(self.0.state.lock().wallet()?.escrow_notes(fvk))
    }

    pub fn escrow_witness(
        &self,
        nullifier: &Nullifier,
    ) -> anyhow::Result<(Anchor, MerklePath)> {
        self.0.state.lock().wallet()?.escrow_witness(nullifier)
    }

    /// Send a transaction of a swap. The wallet does not try again by itself.
    pub fn submit_for_swap(
        &self,
        transaction: &Transaction,
    ) -> Result<(), client::Error> {
        self.0.client().submit(transaction)
    }

    /// Scan everything again
    pub fn rescan(&self) -> anyhow::Result<()> {
        let client = self.0.client();
        let info = client.info()?;
        let (status, birthday) = {
            let mut state = self.0.state.lock();
            let wallet = state.wallet()?;
            (check_chain(wallet.chain_id(), &info)?, wallet.birthday())
        };
        let start = match (status, birthday) {
            (ChainStatus::Replaced, _) => None,
            (_, Some(height)) => client.tree(Birthday::Height(height))?,
            (_, None) => client.tree(self.0.birthday)?,
        };
        let mut state = self.0.state.lock();
        state.wallet()?.restart(&info.chain_id, start)?;
        drop(state);
        self.0.publish()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shutdown()
    }
}

/// How the chain of a server relates to that of the wallet
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ChainStatus {
    /// The wallet was not used with any chain yet
    New,
    Same,
    /// The wallet was used with the blockchain that this one replaced
    Replaced,
}

/// How wallets knew the chain up to version 2 of the API. That blockchain was
/// replaced by the one that the chain ID stands for.
fn replaced_chain(info: &Info) -> String {
    format!("{}/{}", info.network, info.slot)
}

/// Notes of one chain do not exist on another
fn check_chain(chain_id: &str, info: &Info) -> anyhow::Result<ChainStatus> {
    if chain_id.is_empty() {
        Ok(ChainStatus::New)
    } else if chain_id == info.chain_id {
        Ok(ChainStatus::Same)
    } else if chain_id == replaced_chain(info) {
        Ok(ChainStatus::Replaced)
    } else {
        anyhow::bail!(
            "This server is for another chain ({}, but the wallet uses \
             {chain_id})",
            info.chain_id
        )
    }
}

impl State {
    fn wallet(&mut self) -> anyhow::Result<&mut Wallet> {
        self.wallet.as_mut().context("The wallet was closed")
    }
}

impl Shared {
    fn client(&self) -> Client {
        self.client.lock().clone()
    }

    fn is_running(&self) -> bool {
        self.state.lock().wallet.is_some()
    }

    fn publish(&self) -> anyhow::Result<()> {
        {
            // Lock both, so that an old snapshot cannot replace a newer one
            let mut state = self.state.lock();
            if state.wallet.is_none() {
                return Ok(());
            }
            *self.snapshot.lock() = Arc::new(state.snapshot()?);
        }
        (self.on_change)();
        Ok(())
    }

    /// The sync thread
    fn run(&self) {
        let mut delay = Duration::from_secs(1);
        while self.is_running() {
            let url = self.client().url().to_owned();
            // Only returns once something went wrong, or the server changed
            let result = self.follow(&url, &mut delay);
            let mut state = self.state.lock();
            if state.wallet.is_none() {
                return;
            }
            if let Err(err) = result
                && self.client.lock().url() == url
            {
                tracing::warn!("sync failed: {err:#}");
                state.error = Some(format!("{err:#}"));
                drop(state);
                if let Err(err) = self.publish() {
                    tracing::error!("{err:#}");
                }
                state = self.state.lock();
                if state.wallet.is_none() {
                    return;
                }
                self.wake.wait_for(&mut state, delay);
                delay = (delay * 2).min(Duration::from_secs(30));
            }
        }
    }

    fn follow(&self, url: &str, delay: &mut Duration) -> anyhow::Result<()> {
        let client = Client::new(url);
        let is_current =
            || self.is_running() && self.client.lock().url() == url;
        let info = client.info()?;
        check_network(&info)?;
        let status =
            check_chain(self.state.lock().wallet()?.chain_id(), &info)?;
        let start = match status {
            ChainStatus::New => Some(client.tree(self.birthday)?),
            // The birthday was that of the old blockchain
            ChainStatus::Replaced => Some(None),
            ChainStatus::Same => None,
        };
        if let Some(start) = start {
            self.state.lock().wallet()?.restart(&info.chain_id, start)?;
        }
        self.state.lock().info = Some(info);
        let mut revision = None;
        while is_current() {
            let status = client.status(revision)?;
            if !is_current() {
                break;
            }
            if revision != Some(status.revision) {
                {
                    let mut state = self.state.lock();
                    state.status = Some(status);
                    state.error = None;
                }
                self.publish()?;
                self.sync_blocks(&client, &status, &is_current)?;
                if !is_current() {
                    break;
                }
                self.sync_mempool(&client, &status)?;
                self.publish()?;
                revision = Some(status.revision);
            }
            *delay = Duration::from_secs(1);
        }
        Ok(())
    }

    fn sync_blocks(
        &self,
        client: &Client,
        status: &Status,
        is_current: &impl Fn() -> bool,
    ) -> anyhow::Result<()> {
        let Some(tip) = status.tip else {
            return Ok(());
        };
        let mut reorgs = 0;
        while is_current() {
            let (next, is_ancestor) = {
                let mut state = self.state.lock();
                let wallet = state.wallet()?;
                let known = wallet.block_hash(tip.height);
                let is_ancestor = known == Some(tip.hash);
                // Blocks can be disconnected without a replacement, when
                // scruple abandons the block that they are anchored to
                if is_ancestor && wallet.next_height() > tip.height + 1 {
                    tracing::info!("disconnecting blocks after {}", tip.height);
                    wallet.rollback(tip.height)?;
                }
                (wallet.next_height(), is_ancestor)
            };
            if is_ancestor {
                return self.publish();
            }
            let blocks = client.blocks(next, BATCH)?;
            let is_reorg = if blocks.is_empty() {
                true
            } else {
                let result =
                    self.state.lock().wallet()?.scan(&blocks, tip.height);
                match result {
                    Ok(()) => false,
                    Err(err)
                        if matches!(
                            err.downcast_ref(),
                            Some(crate::wallet::Error::Reorg)
                        ) =>
                    {
                        true
                    }
                    Err(err) => return Err(err),
                }
            };
            if is_reorg {
                reorgs += 1;
                anyhow::ensure!(
                    reorgs <= 5,
                    "The server's blocks do not form a chain"
                );
                self.disconnect(client)?;
            }
            self.publish()?;
        }
        Ok(())
    }

    /// Go back to the last block that the server also has
    fn disconnect(&self, client: &Client) -> anyhow::Result<()> {
        let recent = self.state.lock().wallet()?.recent_blocks().clone();
        let Some((first, _)) = recent.first_key_value() else {
            anyhow::bail!("The server has no blocks yet");
        };
        let count = recent.len() as u32;
        let last_common = client
            .blocks(*first, count)?
            .iter()
            .filter(|block| recent.get(&block.height) == Some(&block.hash))
            .map(|block| block.height)
            .max();
        if let Some(height) = last_common {
            tracing::info!("disconnecting blocks after {height}");
            return self.state.lock().wallet()?.rollback(height);
        }
        // Too deep, or the server is on another fork entirely
        tracing::warn!("no recent block is known to the server");
        let (chain, birthday) = {
            let mut state = self.state.lock();
            let wallet = state.wallet()?;
            (wallet.chain_id().to_owned(), wallet.birthday())
        };
        let start = match birthday {
            Some(height) => client.tree(Birthday::Height(height))?,
            None => None,
        };
        self.state.lock().wallet()?.restart(&chain, start)
    }

    fn sync_mempool(
        &self,
        client: &Client,
        status: &Status,
    ) -> anyhow::Result<()> {
        let mempool = client.mempool()?;
        let missing = {
            let mut state = self.state.lock();
            let wallet = state.wallet()?;
            wallet.set_mempool(mempool)?;
            // It cannot judge transactions unless it has the same blocks
            if status.tip.map(|tip| (tip.height, tip.hash)) != wallet.tip() {
                return Ok(());
            }
            wallet.missing_transactions()
        };
        for transaction in missing {
            // It may be submitted by `Engine::submit` at the moment
            let Some(_guard) = self.sending.try_lock() else {
                return Ok(());
            };
            let txid = transaction.txid();
            match client.submit(&transaction) {
                Ok(()) => tracing::info!("submitted {txid} again"),
                Err(client::Error::Rejected(reason)) => {
                    tracing::warn!("dropping {txid}: {reason}");
                    self.state.lock().wallet()?.remove_outgoing(&txid)?;
                }
                Err(err) => return Err(err.into()),
            }
        }
        Ok(())
    }
}

impl State {
    fn snapshot(&mut self) -> anyhow::Result<Snapshot> {
        let status = self.status;
        let info = self.info.clone();
        let error = self.error.clone();
        let wallet = self.wallet()?;
        let height = wallet.tip().map(|(height, _)| height);
        let (max_payment, max_payment_fee) = wallet.max_payment()?;
        Ok(Snapshot {
            address: wallet.address().to_string(),
            balance: wallet.balance()?,
            max_payment,
            max_payment_fee,
            activity: wallet
                .entries()
                .map(|entry| activity(wallet, entry, height))
                .collect(),
            height,
            birthday: wallet.birthday().unwrap_or(0),
            target: status.and_then(|status| status.tip).map(|tip| tip.height),
            error,
            network: info.as_ref().map(|info| info.network.clone()),
            slot: info.map(|info| info.slot),
        })
    }
}

fn activity(wallet: &Wallet, entry: &Entry, tip: Option<u32>) -> Activity {
    let txid = match entry.source {
        Source::Transaction(txid) => Some(txid),
        Source::Coinbase | Source::Deposit(..) => None,
    };
    let sent = txid.and_then(|txid| wallet.sent(&txid));
    let is_ours = entry.spent > Amount::ZERO;
    let left = [entry.received, entry.fee]
        .into_iter()
        .try_fold(entry.spent, Amount::checked_sub)
        .unwrap_or(Amount::ZERO);
    let payment = sent.and_then(|sent| sent.payment);
    let mut address = None;
    let (kind, amount) = match (entry.source, entry.escrow, payment) {
        (Source::Coinbase, _, _) => (Kind::Mined, entry.received),
        (Source::Deposit(..), _, _) => (Kind::Deposited, entry.received),
        (_, Some(EscrowChange::Spent(_)), _) if !is_ours => {
            (Kind::FromSwap, entry.received)
        }
        _ if !is_ours => (Kind::Received, entry.received),
        (_, Some(EscrowChange::Funded(value)), _) => (Kind::ToSwap, value),
        (_, _, Some((receiver, value))) => {
            address = Some(receiver.to_string());
            (Kind::Sent, value)
        }
        // Sent from another device with the same recovery phrase
        _ if left > Amount::ZERO => (Kind::Sent, left),
        _ => (Kind::ToSelf, Amount::ZERO),
    };
    let height = entry.block.map(|(height, _)| height);
    let id = match (entry.source, height) {
        (Source::Transaction(txid), _) => txid.to_string(),
        (Source::Coinbase, height) => {
            format!("block-{}", height.unwrap_or(0))
        }
        (Source::Deposit(main_block, index), _) => {
            format!("deposit-{main_block}-{index}")
        }
    };
    Activity {
        id,
        kind,
        amount,
        fee: is_ours.then_some(entry.fee),
        time: entry
            .block
            .map(|(_, time)| time)
            .or(sent.map(|sent| sent.time)),
        height,
        confirmations: height
            .zip(tip)
            .map_or(0, |(height, tip)| tip.saturating_sub(height) + 1),
        txid,
        address,
        replaceable: height.is_none()
            && txid.is_some_and(|txid| wallet.is_replaceable(&txid)),
    }
}

#[cfg(test)]
mod tests {
    use dark_scruple_types::light::{API_VERSION, Info};

    use super::{ChainStatus, Snapshot, check_chain};

    #[test]
    fn a_new_block_is_not_catching_up() {
        let at = |height, target| Snapshot {
            height,
            target,
            ..Snapshot::default()
        };
        assert!(!at(Some(10), Some(10)).is_catching_up());
        assert!(!at(Some(10), Some(11)).is_catching_up());
        assert!(!at(Some(11), Some(10)).is_catching_up());
        assert!(at(Some(10), Some(13)).is_catching_up());
        assert!(at(None, Some(0)).is_catching_up());
        assert!(at(Some(10), None).is_catching_up());
        // Swaps are stricter
        assert!(!at(Some(10), Some(11)).is_synced());
    }

    #[test]
    fn wallets_move_to_the_chain_that_replaced_theirs() {
        let info = Info {
            api_version: API_VERSION,
            chain_id: "aa".to_owned(),
            network: "testnet".to_owned(),
            slot: 1,
        };
        let check = |chain_id| check_chain(chain_id, &info).ok();
        assert_eq!(check(""), Some(ChainStatus::New));
        assert_eq!(check("aa"), Some(ChainStatus::Same));
        assert_eq!(check("testnet/1"), Some(ChainStatus::Replaced));
        for other in ["bb", "testnet/0", "mainnet/1"] {
            assert_eq!(check(other), None);
        }
    }
}
