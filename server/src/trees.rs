//! Note commitment trees of old blocks, where wallets can start.
//!
//! The node only keeps those that it needs for reorgs, in a private format. So
//! follow the chain at a distance, and keep the tree of every hundredth block.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use dark_scruple::{node::Node, types::orchard::Frontier};
use dsw_proto::TreeState;
use parking_lot::RwLock;

const INTERVAL: u32 = 100;

/// Blocks with fewer confirmations are left out, as a wallet that started with
/// a block that is disconnected would have to start again
const CONFIRMATIONS: u32 = 100;

pub struct Trees {
    path: PathBuf,
    /// Oldest first
    states: RwLock<Vec<TreeState>>,
}

impl Trees {
    pub fn load(datadir: &Path) -> anyhow::Result<Self> {
        let path = datadir.join("tree-states.bin");
        let states = match std::fs::read(&path) {
            Ok(bytes) => dsw_proto::decode(&bytes).unwrap_or_else(|err| {
                tracing::warn!("indexing tree states again: {err}");
                Vec::new()
            }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                Vec::new()
            }
            Err(err) => return Err(err).context("failed to read tree states"),
        };
        Ok(Self {
            path,
            states: RwLock::new(states),
        })
    }

    /// The last one that is not after the height
    pub fn at_height(&self, height: u32) -> Option<TreeState> {
        let states = self.states.read();
        let end = states.partition_point(|state| state.height <= height);
        states[..end].last().cloned()
    }

    /// The last one whose block, and all blocks before, are not after the time.
    /// Times of blocks are not strictly in order.
    pub fn at_time(&self, time: u64) -> Option<TreeState> {
        let states = self.states.read();
        states
            .iter()
            .take_while(|state| state.time <= time)
            .last()
            .cloned()
    }

    pub fn update(&self, node: &Node) -> anyhow::Result<()> {
        let chain = node.chain();
        let mut frontier;
        let mut next;
        {
            let mut states = self.states.write();
            let rotxn = chain.env().read_txn()?;
            while let Some(last) = states.last()
                && chain.state().try_get_block_hash(&rotxn, last.height)?
                    != Some(last.hash)
            {
                states.pop();
            }
            (next, frontier) = match states.last() {
                Some(last) => (last.height + 1, last.frontier.clone()),
                None => (0, Frontier::empty()),
            };
        }
        let mut changed = false;
        loop {
            // A short transaction for each interval, so that the node can
            // reuse the space of old data
            let rotxn = chain.env().read_txn()?;
            let end = next + INTERVAL - next % INTERVAL;
            let tip = chain.try_get_tip(&rotxn)?;
            if tip.is_none_or(|tip| tip.height < end + CONFIRMATIONS) {
                break;
            }
            let mut last = None;
            for height in next..=end {
                let hash = chain
                    .state()
                    .try_get_block_hash(&rotxn, height)?
                    .context("the chain has a gap")?;
                let effects = chain
                    .state()
                    .try_get_block_effects(&rotxn, hash)?
                    .context("a block has no effects")?;
                let body = chain.archive().get_body(&rotxn, hash)?;
                let pegged: Vec<_> = effects
                    .deposits
                    .iter()
                    .filter_map(|deposit| Some(deposit.note()?.cmx()))
                    .collect();
                let bundles = body.coinbase.orchard_bundle.iter().chain(
                    body.transactions.iter().map(|tx| &tx.orchard_bundle),
                );
                let outputs = bundles.flat_map(|bundle| {
                    bundle.extracted_note_commitments().copied()
                });
                for cmx in pegged.into_iter().chain(outputs) {
                    anyhow::ensure!(frontier.append(&cmx), "the tree is full");
                }
                last = Some(hash);
            }
            let hash = last.context("empty interval")?;
            let header = chain.archive().get_header(&rotxn, hash)?;
            if header.orchard_root != frontier.root().into() {
                // The chain was reorganized below the last tree
                anyhow::bail!("tree of block {end} does not match its header");
            }
            self.states.write().push(TreeState {
                height: end,
                hash,
                time: header.time,
                frontier: frontier.clone(),
            });
            changed = true;
            next = end + 1;
        }
        if changed {
            let bytes = dsw_proto::encode(&*self.states.read());
            let temporary = self.path.with_extension("new");
            std::fs::write(&temporary, bytes)?;
            std::fs::rename(temporary, &self.path)?;
        }
        Ok(())
    }
}
