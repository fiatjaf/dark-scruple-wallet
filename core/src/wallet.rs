//! Finds the notes of a wallet in compact blocks, and spends them.
//!
//! There is a single pool, so everything but the note commitment tree fits into
//! one value, [`Data`]. It is stored in the same database transaction as the
//! tree, so the two always agree.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
    rc::Rc,
};

use anyhow::Context as _;
use bytemuck::TransparentWrapper as _;
use dark_scruple_types::light::{
    CompactAction, CompactBlock, CompactTx, TreeState,
};
use dark_scruple_types::{
    Amount, BlockHash, MainBlockHash, ShieldedAddress, Transaction, Txid,
    authorization,
    orchard::{
        self as types_orchard, Anchor, FullViewingKey, IncomingViewingKey,
        MerkleHashOrchard, MerklePath, Note, NoteValue, Nullifier, Scope,
        ShardTreeDb, ShardTreeDbTxn, ShardTreeStore,
        shardtree_db::CheckpointId,
    },
};
use heed::types::SerdeBincode;
use incrementalmerkletree::{Marking, Position, Retention};
use orchard::{
    keys::PreparedIncomingViewingKey, note_encryption::IronwoodDomain,
};
use parking_lot::RwLock;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use shardtree::store::caching::CachingShardStore;
use sneed::UnitKey;
use thiserror::Error;

use crate::keys::Keys;

/// Notes can be spent once this many blocks follow the one that has them.
/// Same as in the node's wallet: it hides when the wallet last synced, and
/// keeps transactions valid during short reorgs.
pub const ANCHOR_DEPTH: u32 = 3;

/// Blocks that can be disconnected without scanning again from the birthday
pub const MAX_REORG: u32 = 100;

/// What the transactions of a swap pay. The same as in ../swap-market, where
/// both parties rely on it.
pub const SWAP_FEE: Amount = Amount::from_grains(10_000);

/// Has another name whenever the format of [`Data`] changes. A wallet whose
/// data is missing scans everything again.
const DATA_DB: &str = "wallet-3";

/// Keeps transactions, and the time to prove them, reasonable
const MAX_SPENDS: usize = 50;

#[derive(Debug, Error)]
pub enum Error {
    #[error("Not enough spendable funds")]
    NotEnoughFunds,
    /// The blocks do not follow the last one that was scanned
    #[error("the chain was reorganized")]
    Reorg,
    #[error("The server sent inconsistent blocks")]
    InconsistentBlocks,
    #[error("The transaction is not pending any more")]
    NotPending,
    #[error("The escrow needs a few more confirmations")]
    EscrowNotReady,
}

/// Identifies the escrow of a swap. It is the public key that both parties hold
/// together.
type EscrowId = [u8; 32];

fn escrow_id(fvk: &FullViewingKey) -> EscrowId {
    fvk.to_bytes()[..32].try_into().expect("32 of 96 bytes")
}

pub struct WalletEnv;
type Env = sneed::Env<heed::WithoutTls, WalletEnv>;
type RwTxn<'a> = sneed::RwTxn<'a, WalletEnv>;
type Database<KC, DC> = sneed::DatabaseUnique<KC, DC, WalletEnv>;

/// Unlike the node, use large shards, and forget old checkpoints. The whole
/// tree is loaded whenever it is used, so it has to stay small.
type Tree<'a> = shardtree::ShardTree<
    CachingShardStore<ShardTreeStore<'a, WalletEnv>>,
    { orchard::NOTE_COMMITMENT_TREE_DEPTH as u8 },
    16,
>;
type SharedTxn<'a> = Rc<RwLock<Option<ShardTreeDbTxn<'a, WalletEnv>>>>;

const TREE_PREFIX: &str = "tree";
const TREE_DBS: [&str; ShardTreeDb::<WalletEnv>::NUM_DBS as usize] = [
    "tree_cap",
    "tree_checkpoint_seq_to_tip",
    "tree_checkpoints",
    "tree_position_to_checkpoint_seq",
    "tree_shards",
];

#[derive(Clone, Debug, Deserialize, Serialize)]
struct OwnedNote {
    note: Note,
    /// Set if it is in an escrow, so that it does not belong to this wallet
    /// alone
    escrow: Option<EscrowId>,
    height: u32,
    position: u64,
    /// Height of the block that spent it, and the transaction
    spent: Option<(u32, Txid)>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Source {
    /// Fees of a block that the owner of this seed mined
    Coinbase,
    Transaction(Txid),
    /// From scruple. Has the scruple block, and the position in it.
    Deposit(MainBlockHash, u32),
}

/// What a transaction did to the escrow of a swap
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum EscrowChange {
    Funded(Amount),
    Spent(Amount),
}

/// How a block, or a pending transaction, changed the balance
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Entry {
    pub source: Source,
    /// Height and time of the block. `None` if pending.
    pub block: Option<(u32, u64)>,
    /// Total of the notes that were received, including change
    pub received: Amount,
    /// Total of our notes that were spent
    pub spent: Amount,
    pub fee: Amount,
    pub escrow: Option<EscrowChange>,
}

/// What only the sender knows about a payment, since transactions do not tell
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Sent {
    pub payment: Option<(ShieldedAddress, Amount)>,
    pub time: u64,
}

/// A transaction that was created here
#[derive(Clone, Debug, Deserialize, Serialize)]
struct Outgoing {
    transaction: Transaction,
    compact: CompactTx,
    mined: Option<u32>,
    /// Whether it only reserves its notes, until a swap submits it, or releases
    /// it with [`Wallet::remove_outgoing`]
    held: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct Data {
    /// The first address, to notice another recovery phrase
    owner: Option<ShieldedAddress>,
    chain_id: String,
    /// Height that scanning starts after. `None` to start with the first
    /// block.
    birthday: Option<u32>,
    /// Recent blocks that were scanned, which have a checkpoint in the tree
    blocks: BTreeMap<u32, BlockHash>,
    address_index: u32,
    /// Viewing keys of escrows to look for
    escrows: BTreeMap<EscrowId, Vec<u8>>,
    notes: Vec<OwnedNote>,
    /// Oldest first
    entries: Vec<Entry>,
    outbox: Vec<Outgoing>,
    sent: BTreeMap<Txid, Sent>,
}

/// A note that is in an escrow
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EscrowNote {
    pub nullifier: Nullifier,
    pub value: Amount,
    pub height: u32,
    /// Height of the block that spent it, and the transaction
    pub spent: Option<(u32, Txid)>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Balance {
    /// Everything, including change that is not confirmed yet
    pub total: Amount,
    pub spendable: Amount,
}

/// What a transaction should do. Value that is left returns to the wallet.
#[derive(Clone, Debug, Default)]
pub struct Order {
    pub payment: Option<(ShieldedAddress, Amount)>,
    /// Whether the payment funds an escrow. Then it only reserves its notes.
    pub is_escrow: bool,
}

/// Everything that is needed to prove a transaction, without the wallet
pub struct Prepared {
    builder: types_orchard::Builder,
    signing_key: types_orchard::SpendAuthorizingKey,
    order: Order,
    replaces: Option<Txid>,
    pub fee: Amount,
}

pub struct Wallet {
    env: Env,
    tree: ShardTreeDb<WalletEnv>,
    data_db: Database<UnitKey, SerdeBincode<Data>>,
    data: Data,
    keys: Keys,
    /// Nullifiers of the notes in `data`, by which they are found
    by_nullifier: HashMap<[u8; 32], usize>,
    mempool: Vec<CompactTx>,
    /// Outputs of pending transactions that belong to this wallet
    pending: Vec<Entry>,
    /// Notes that pending transactions spend, by index
    pending_spends: BTreeSet<usize>,
}

fn sum(amounts: impl IntoIterator<Item = Amount>) -> anyhow::Result<Amount> {
    Amount::checked_sum(amounts).context("amount overflow")
}

/// About twice what nodes require. A proof has 2720 + 2272 bytes per action,
/// and an action has 276 bytes.
pub fn standard_fee(actions: usize) -> Amount {
    Amount::from_grains(500 * (actions.max(2) as u64 + 1))
}

impl Order {
    fn value(&self) -> Amount {
        self.payment.map_or(Amount::ZERO, |(_, value)| value)
    }

    /// The fee when spending the specified number of notes
    fn fee(&self, spends: usize) -> Amount {
        let outputs = usize::from(self.payment.is_some()) + 1;
        let fee = standard_fee(spends.max(outputs));
        if self.is_escrow {
            fee.max(SWAP_FEE)
        } else {
            fee
        }
    }
}

impl Prepared {
    /// Prove and sign. Takes a few seconds.
    pub fn finish(self) -> anyhow::Result<Finished> {
        let mut rng = rand::rng();
        let (bundle, _metadata) = self
            .builder
            .build(&mut rng)?
            .context("the transaction is empty")?;
        let transaction = Transaction {
            orchard_bundle: bundle,
            withdrawal: None,
            program: Vec::new(),
            payload: Vec::new(),
        }
        .create_proof(&mut rng)?;
        let transaction = authorization::sign_transaction(
            &mut rng,
            &[self.signing_key],
            transaction,
        )?;
        Ok(Finished {
            transaction,
            order: self.order,
            replaces: self.replaces,
        })
    }
}

pub struct Finished {
    pub transaction: Transaction,
    order: Order,
    replaces: Option<Txid>,
}

/// Trial decryption of many actions at once. Returns the notes that belong to
/// the wallet, or to an escrow, by the action's position.
fn decrypt(
    viewers: &[(IncomingViewingKey, Option<EscrowId>)],
    actions: &[orchard::note_encryption::CompactAction],
) -> HashMap<usize, (Note, Option<EscrowId>)> {
    const CHUNK: usize = 256;
    let ivks: Vec<_> = viewers
        .iter()
        .map(|(ivk, _)| PreparedIncomingViewingKey::new(ivk))
        .collect();
    actions
        .par_chunks(CHUNK)
        .enumerate()
        .flat_map_iter(|(chunk_idx, chunk)| {
            let outputs: Vec<_> = chunk
                .iter()
                .map(|action| {
                    (IronwoodDomain::for_compact_action(action), action.clone())
                })
                .collect();
            zcash_note_encryption::batch::try_compact_note_decryption(
                &ivks, &outputs,
            )
            .into_iter()
            .enumerate()
            .filter_map(move |(idx, found)| {
                let ((note, _address), key) = found?;
                let found = (Note::wrap(note), viewers[key].1);
                Some((chunk_idx * CHUNK + idx, found))
            })
            .collect::<Vec<_>>()
        })
        // Dummy outputs that pad a transaction
        .filter(|(_, (note, _))| note.value() != Amount::ZERO)
        .collect()
}

fn parse_actions<'a>(
    actions: impl Iterator<Item = &'a CompactAction>,
) -> anyhow::Result<Vec<orchard::note_encryption::CompactAction>> {
    actions
        .map(CompactAction::parse)
        .collect::<Option<_>>()
        .ok_or(Error::InconsistentBlocks.into())
}

impl Wallet {
    /// Open the wallet in the directory, or create it if there is none.
    /// The keys have to be the same every time.
    pub fn open(dir: &Path, keys: Keys) -> anyhow::Result<Self> {
        std::fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(
                dir,
                std::fs::Permissions::from_mode(0o700),
            )?;
        }
        // Reserves address space, not storage. 32-bit phones have little.
        const MAP_SIZE: usize = if cfg!(target_pointer_width = "64") {
            4 << 30
        } else {
            256 << 20
        };
        let mut options = heed::EnvOpenOptions::new().read_txn_without_tls();
        options
            .map_size(MAP_SIZE)
            // One more for data in the format of an older version
            .max_dbs(ShardTreeDb::<WalletEnv>::NUM_DBS + 2);
        // SAFETY: nothing else modifies the files
        let env = unsafe { Env::open(&options, dir) }?;
        let mut rwtxn = env.write_txn()?;
        let tree = ShardTreeDb::new(&env, &mut rwtxn, Some(TREE_PREFIX))?;
        let data_db = Database::create(&env, &mut rwtxn, DATA_DB)?;
        let data = data_db.try_get(&rwtxn, &())?;
        rwtxn.commit()?;
        let mut wallet = Self {
            env,
            tree,
            data_db,
            data: data.unwrap_or_default(),
            keys,
            by_nullifier: HashMap::new(),
            mempool: Vec::new(),
            pending: Vec::new(),
            pending_spends: BTreeSet::new(),
        };
        let owner = wallet.keys.address(0);
        anyhow::ensure!(
            *wallet.data.owner.get_or_insert(owner) == owner,
            "The wallet data belongs to another recovery phrase"
        );
        wallet.index_notes()?;
        wallet.update_pending()?;
        Ok(wallet)
    }

    fn save(&self) -> anyhow::Result<()> {
        let mut rwtxn = self.env.write_txn()?;
        self.data_db.put(&mut rwtxn, &(), &self.data)?;
        rwtxn.commit()?;
        Ok(())
    }

    fn index_notes(&mut self) -> anyhow::Result<()> {
        self.by_nullifier.clear();
        for idx in 0..self.data.notes.len() {
            self.index_note(idx)?;
        }
        Ok(())
    }

    fn index_note(&mut self, idx: usize) -> anyhow::Result<()> {
        let owned = &self.data.notes[idx];
        let nullifier = match &owned.escrow {
            None => owned.note.nullifier(&self.keys.fvk),
            Some(id) => owned.note.nullifier(&self.escrow_key(id)?),
        };
        self.by_nullifier.insert(nullifier_bytes(&nullifier), idx);
        Ok(())
    }

    fn escrow_key(&self, id: &EscrowId) -> anyhow::Result<FullViewingKey> {
        self.data
            .escrows
            .get(id)
            .and_then(|key| key.as_slice().try_into().ok())
            .and_then(FullViewingKey::from_bytes)
            .context("the escrow is unknown")
    }

    /// Keys that find notes, and which escrow they belong to, if any
    fn viewers(
        &self,
    ) -> anyhow::Result<Vec<(IncomingViewingKey, Option<EscrowId>)>> {
        let own = self.keys.ivks.iter().map(|ivk| Ok((ivk.clone(), None)));
        let escrows = self.data.escrows.keys().map(|id| {
            let ivk = self.escrow_key(id)?.to_ivk(Scope::External);
            Ok((ivk, Some(*id)))
        });
        own.chain(escrows).collect()
    }

    /// Look for the notes of an escrow in blocks that follow
    pub fn watch_escrow(&mut self, fvk: &FullViewingKey) -> anyhow::Result<()> {
        self.data
            .escrows
            .insert(escrow_id(fvk), fvk.to_bytes().to_vec());
        self.save()
    }

    /// Forget an escrow. Every one that is watched makes scanning slower.
    pub fn forget_escrow(
        &mut self,
        fvk: &FullViewingKey,
    ) -> anyhow::Result<()> {
        let id = escrow_id(fvk);
        if self.data.escrows.remove(&id).is_some() {
            self.data.notes.retain(|note| note.escrow != Some(id));
            self.save()?;
            self.index_notes()?;
            self.update_pending()?;
        }
        Ok(())
    }

    /// Notes of an escrow that is watched
    pub fn escrow_notes(&self, fvk: &FullViewingKey) -> Vec<EscrowNote> {
        let id = escrow_id(fvk);
        self.data
            .notes
            .iter()
            .filter(|note| note.escrow == Some(id))
            .map(|note| EscrowNote {
                nullifier: note.note.nullifier(fvk),
                value: note.note.value(),
                height: note.height,
                spent: note.spent,
            })
            .collect()
    }

    /// What it takes to spend a note of an escrow
    pub fn escrow_witness(
        &self,
        nullifier: &Nullifier,
    ) -> anyhow::Result<(Anchor, MerklePath)> {
        let note = self
            .by_nullifier
            .get(&nullifier_bytes(nullifier))
            .map(|idx| &self.data.notes[*idx])
            .ok_or(Error::EscrowNotReady)?;
        let is_ready = self.tip().is_some_and(|(tip, _)| {
            note.height.saturating_add(ANCHOR_DEPTH) <= tip
        });
        anyhow::ensure!(is_ready, Error::EscrowNotReady);
        let depth = self.anchor_depth(Error::EscrowNotReady)?;
        // The transaction is dropped, and changes nothing
        let (tree, _txn) = self.load_tree(self.env.write_txn()?)?;
        let anchor = tree
            .root_at_checkpoint_depth(Some(depth))?
            .context("the anchor is unknown")?;
        let path = tree
            .witness_at_checkpoint_depth(note.position.into(), depth)?
            .context("the position of a note is unknown")?;
        Ok((anchor.into(), path.into()))
    }

    /// [`ANCHOR_DEPTH`], if the tree has a checkpoint for each block that it
    /// counts
    fn anchor_depth(&self, otherwise: Error) -> anyhow::Result<usize> {
        let is_known = self.tip().is_some_and(|(tip, _)| {
            (0..=ANCHOR_DEPTH).all(|depth| {
                tip.checked_sub(depth)
                    .is_some_and(|height| self.block_hash(height).is_some())
            })
        });
        anyhow::ensure!(is_known, otherwise);
        Ok(ANCHOR_DEPTH as usize)
    }

    /// Chain that the wallet is used with. Empty before the first sync.
    pub fn chain_id(&self) -> &str {
        &self.data.chain_id
    }

    /// Height that the wallet starts scanning after
    pub fn birthday(&self) -> Option<u32> {
        self.data.birthday
    }

    pub fn tip(&self) -> Option<(u32, BlockHash)> {
        self.data
            .blocks
            .last_key_value()
            .map(|(height, hash)| (*height, *hash))
    }

    pub fn next_height(&self) -> u32 {
        self.tip().map_or(0, |(height, _)| height + 1)
    }

    pub fn block_hash(&self, height: u32) -> Option<BlockHash> {
        self.data.blocks.get(&height).copied()
    }

    pub fn recent_blocks(&self) -> &BTreeMap<u32, BlockHash> {
        &self.data.blocks
    }

    fn load_tree<'a>(
        &self,
        rwtxn: RwTxn<'a>,
    ) -> anyhow::Result<(Tree<'a>, SharedTxn<'a>)> {
        let txn = Rc::new(RwLock::new(Some(ShardTreeDbTxn::Rw(rwtxn))));
        let store = ShardTreeStore {
            txn: Rc::downgrade(&txn),
            db: self.tree.clone(),
        };
        let store = CachingShardStore::load(store)?;
        Ok((Tree::new(store, MAX_REORG as usize + 1), txn))
    }

    /// Store the tree and `data`, or neither
    fn commit(
        &self,
        tree: Tree<'_>,
        txn: SharedTxn<'_>,
        data: &Data,
    ) -> anyhow::Result<()> {
        drop(tree.into_store().flush()?);
        let Some(ShardTreeDbTxn::Rw(mut rwtxn)) = txn.write().take() else {
            unreachable!("the transaction was put there by `load_tree`")
        };
        self.data_db.put(&mut rwtxn, &(), data)?;
        rwtxn.commit()?;
        Ok(())
    }

    /// Forget everything that was scanned, and start after the specified block,
    /// or with the first one. Addresses and what was sent are kept, except for
    /// transactions of another chain, which can never be mined on this one.
    pub fn restart(
        &mut self,
        chain_id: &str,
        start: Option<TreeState>,
    ) -> anyhow::Result<()> {
        let mut rwtxn = self.env.write_txn()?;
        for name in TREE_DBS {
            let db: Database<heed::types::Bytes, heed::types::Bytes> =
                Database::create(&self.env, &mut rwtxn, name)?;
            db.clear(&mut rwtxn)?;
        }
        self.tree = ShardTreeDb::new(&self.env, &mut rwtxn, Some(TREE_PREFIX))?;
        let mut data = Data {
            chain_id: chain_id.to_owned(),
            birthday: start.as_ref().map(|start| start.height),
            blocks: BTreeMap::new(),
            notes: Vec::new(),
            entries: Vec::new(),
            ..self.data.clone()
        };
        if chain_id != self.data.chain_id {
            data.outbox.clear();
        }
        for outgoing in &mut data.outbox {
            outgoing.mined = None;
        }
        let seq = self.tree.next_checkpoint_seq(&rwtxn)?;
        let (mut tree, txn) = self.load_tree(rwtxn)?;
        if let Some(start) = start {
            let frontier = start.frontier.take();
            let id = CheckpointId {
                pos: frontier.as_ref().map(|frontier| {
                    types_orchard::NonEmptyFrontier::peel_ref(frontier)
                        .position()
                }),
                seq,
                tip: Some(start.hash),
            };
            match frontier {
                Some(frontier) => tree.insert_frontier_nodes(
                    types_orchard::NonEmptyFrontier::peel(frontier),
                    Retention::Checkpoint {
                        id,
                        marking: Marking::None,
                    },
                )?,
                None => {
                    tree.checkpoint(id)?;
                }
            }
            data.blocks.insert(start.height, start.hash);
        }
        self.commit(tree, txn, &data)?;
        self.data = data;
        self.index_notes()?;
        self.update_pending()
    }

    /// Scan blocks that follow the last one. `chain_height` is the height of
    /// the best block, up to which the wallet will scan next.
    pub fn scan(
        &mut self,
        blocks: &[CompactBlock],
        chain_height: u32,
    ) -> anyhow::Result<()> {
        let (Some(first), Some(last)) = (blocks.first(), blocks.last()) else {
            return Ok(());
        };
        if first.height != self.next_height()
            || first.prev_hash != self.tip().map(|(_, hash)| hash)
        {
            return Err(Error::Reorg.into());
        }
        let is_chain = blocks.windows(2).all(|pair| {
            pair[1].prev_hash == Some(pair[0].hash)
                && pair[1].height == pair[0].height + 1
        });
        if !is_chain {
            return Err(Error::InconsistentBlocks.into());
        }
        let actions = parse_actions(blocks.iter().flat_map(|block| {
            block
                .coinbase
                .iter()
                .chain(block.transactions.iter().flat_map(|tx| &tx.actions))
        }))?;
        let mut found = decrypt(&self.viewers()?, &actions);

        // Changes go to a copy, so that an error leaves the wallet as it was
        let previous = self.data.clone();
        let result = self.scan_inner(
            blocks,
            &actions,
            &mut found,
            chain_height,
            last.height,
        );
        if result.is_err() {
            self.data = previous;
            self.index_notes()?;
        }
        result?;
        self.update_pending()
    }

    fn scan_inner(
        &mut self,
        blocks: &[CompactBlock],
        actions: &[orchard::note_encryption::CompactAction],
        found: &mut HashMap<usize, (Note, Option<EscrowId>)>,
        chain_height: u32,
        last_height: u32,
    ) -> anyhow::Result<()> {
        // Cloning an `Env` is cheap. It lets `self` change while this is open.
        let env = self.env.clone();
        let rwtxn = env.write_txn()?;
        let mut seq = self.tree.next_checkpoint_seq(&rwtxn)?;
        let (mut tree, txn) = self.load_tree(rwtxn)?;
        let mut position = tree
            .max_leaf_position(None)?
            .map_or(0, |position| u64::from(position) + 1);
        let mut action_idx = 0;
        for block in blocks {
            let start = position;
            let mut leaves: Vec<(MerkleHashOrchard, bool)> = Vec::new();

            for deposit in &block.deposits {
                let note = deposit.note().ok_or(Error::InconsistentBlocks)?;
                let is_ours = note.value() != Amount::ZERO
                    && self
                        .keys
                        .fvk
                        .scope_for_address(&note.recipient().0)
                        .is_some();
                leaves.push((
                    MerkleHashOrchard::from_cmx(&note.cmx().0),
                    is_ours,
                ));
                if is_ours {
                    self.data.entries.push(Entry {
                        source: Source::Deposit(
                            deposit.main_block,
                            deposit.index,
                        ),
                        block: Some((block.height, block.time)),
                        received: note.value(),
                        spent: Amount::ZERO,
                        fee: Amount::ZERO,
                        escrow: None,
                    });
                    self.add_note(note, None, block.height, position)?;
                }
                position += 1;
            }

            let coinbase = CompactTx {
                txid: Txid::default(),
                fee: Amount::ZERO,
                actions: block.coinbase.clone(),
            };
            let bundles = std::iter::once((Source::Coinbase, &coinbase)).chain(
                block
                    .transactions
                    .iter()
                    .map(|tx| (Source::Transaction(tx.txid), tx)),
            );
            for (source, tx) in bundles {
                let mut received = Vec::new();
                let mut spent = Vec::new();
                let mut escrow = None;
                for _ in &tx.actions {
                    let action = &actions[action_idx];
                    let nullifier = action.nullifier().to_bytes();
                    if let Some(idx) = self.by_nullifier.get(&nullifier) {
                        let note = &mut self.data.notes[*idx];
                        note.spent = Some((block.height, tx.txid));
                        let value = note.note.value();
                        match note.escrow {
                            None => spent.push(value),
                            Some(_) => {
                                escrow = Some(EscrowChange::Spent(value));
                            }
                        }
                    }
                    let note = found.remove(&action_idx);
                    leaves.push((
                        MerkleHashOrchard::from_cmx(&action.cmx()),
                        note.is_some(),
                    ));
                    if let Some((note, owner)) = note {
                        match owner {
                            None => received.push(note.value()),
                            Some(_) => {
                                escrow =
                                    Some(EscrowChange::Funded(note.value()));
                            }
                        }
                        self.add_note(note, owner, block.height, position)?;
                    }
                    action_idx += 1;
                    position += 1;
                }
                if !spent.is_empty() {
                    self.settle_outbox(tx, block.height);
                }
                if !(spent.is_empty() && received.is_empty()) {
                    self.data.entries.push(Entry {
                        source,
                        block: Some((block.height, block.time)),
                        received: sum(received)?,
                        spent: sum(spent)?,
                        fee: tx.fee,
                        escrow,
                    });
                }
            }

            // Any of the latest blocks may have to be disconnected
            let id = (block.height == last_height
                || block.height.saturating_add(MAX_REORG) > chain_height)
                .then(|| CheckpointId {
                    pos: position.checked_sub(1).map(Position::from),
                    seq,
                    tip: Some(block.hash),
                });
            let leaves_len = leaves.len();
            let values =
                leaves
                    .into_iter()
                    .enumerate()
                    .map(|(idx, (leaf, is_ours))| {
                        let marking = if is_ours {
                            Marking::Marked
                        } else {
                            Marking::None
                        };
                        let retention = match &id {
                            Some(id) if idx + 1 == leaves_len => {
                                Retention::Checkpoint {
                                    id: id.clone(),
                                    marking,
                                }
                            }
                            _ if is_ours => Retention::Marked,
                            _ => Retention::Ephemeral,
                        };
                        (leaf, retention)
                    });
            tree.batch_insert(Position::from(start), values)?;
            if let Some(id) = id {
                if leaves_len == 0 {
                    tree.checkpoint(id)?;
                }
                seq += 1;
                self.data.blocks.insert(block.height, block.hash);
            }
        }
        while self.data.blocks.len() > MAX_REORG as usize {
            self.data.blocks.pop_first();
        }
        let final_depth = last_height.saturating_sub(MAX_REORG);
        self.data
            .outbox
            .retain(|tx| tx.mined.is_none_or(|height| height > final_depth));

        // Proves that no note was left out or made up, compared to the header
        let root = tree
            .root_at_checkpoint_depth(Some(0))?
            .map(types_orchard::Anchor::from);
        if root != blocks.last().map(|block| block.orchard_root) {
            return Err(Error::InconsistentBlocks.into());
        }
        self.commit(tree, txn, &self.data)
    }

    fn add_note(
        &mut self,
        note: Note,
        escrow: Option<EscrowId>,
        height: u32,
        position: u64,
    ) -> anyhow::Result<()> {
        self.data.notes.push(OwnedNote {
            note,
            escrow,
            height,
            position,
            spent: None,
        });
        self.index_note(self.data.notes.len() - 1)
    }

    /// A transaction that spends our notes was mined. It may be one from the
    /// outbox, and others there may never be mined because of it.
    fn settle_outbox(&mut self, mined: &CompactTx, height: u32) {
        let nullifiers: BTreeSet<_> =
            mined.actions.iter().filter_map(action_nullifier).collect();
        self.data.outbox.retain_mut(|outgoing| {
            if outgoing.compact.txid == mined.txid {
                outgoing.mined = Some(height);
                return true;
            }
            !outgoing
                .compact
                .actions
                .iter()
                .filter_map(action_nullifier)
                .any(|nullifier| nullifiers.contains(&nullifier))
        });
    }

    /// Disconnect the blocks after the specified height, which must be one of
    /// [`Self::recent_blocks`]
    pub fn rollback(&mut self, height: u32) -> anyhow::Result<()> {
        let hash = self.block_hash(height).ok_or(Error::Reorg)?;
        let rwtxn = self.env.write_txn()?;
        let id = self.tree.get_checkpoint_id(&rwtxn, Some(hash))?;
        let (mut tree, txn) = self.load_tree(rwtxn)?;
        anyhow::ensure!(
            tree.truncate_to_checkpoint(&id)?,
            "failed to roll back the note commitment tree"
        );
        let mut data = self.data.clone();
        data.blocks.retain(|at, _| *at <= height);
        data.notes.retain(|note| note.height <= height);
        for note in &mut data.notes {
            note.spent = note.spent.filter(|(at, _)| *at <= height);
        }
        data.entries
            .retain(|entry| entry.block.is_some_and(|(at, _)| at <= height));
        for outgoing in &mut data.outbox {
            outgoing.mined = outgoing.mined.filter(|at| *at <= height);
        }
        self.commit(tree, txn, &data)?;
        self.data = data;
        self.index_notes()?;
        self.update_pending()
    }

    /// Replace everything that is known about the mempool
    pub fn set_mempool(
        &mut self,
        mempool: Vec<CompactTx>,
    ) -> anyhow::Result<()> {
        self.mempool = mempool;
        self.update_pending()
    }

    fn update_pending(&mut self) -> anyhow::Result<()> {
        // What was created here is pending even if the server lost it
        let mut transactions: BTreeMap<Txid, &CompactTx> = self
            .data
            .outbox
            .iter()
            .filter(|outgoing| outgoing.mined.is_none())
            .map(|outgoing| (outgoing.compact.txid, &outgoing.compact))
            .collect();
        transactions.extend(self.mempool.iter().map(|tx| (tx.txid, tx)));
        // The mempool may be older than the last block
        transactions.retain(|txid, _| {
            let source = Source::Transaction(*txid);
            !self.data.entries.iter().any(|entry| entry.source == source)
        });
        let actions =
            parse_actions(transactions.values().flat_map(|tx| &tx.actions))?;
        let mut found = decrypt(&self.viewers()?, &actions);
        let mut pending = Vec::new();
        let mut pending_spends = BTreeSet::new();
        let mut action_idx = 0;
        for tx in transactions.values() {
            let mut received = Vec::new();
            let mut spent = Vec::new();
            let mut escrow = None;
            for _ in &tx.actions {
                let nullifier = actions[action_idx].nullifier().to_bytes();
                if let Some(idx) = self.by_nullifier.get(&nullifier) {
                    pending_spends.insert(*idx);
                    let note = &self.data.notes[*idx];
                    let value = note.note.value();
                    match note.escrow {
                        None => spent.push(value),
                        Some(_) => escrow = Some(EscrowChange::Spent(value)),
                    }
                }
                match found.remove(&action_idx) {
                    Some((note, None)) => received.push(note.value()),
                    Some((note, Some(_))) => {
                        escrow = Some(EscrowChange::Funded(note.value()));
                    }
                    None => (),
                }
                action_idx += 1;
            }
            if spent.is_empty() && received.is_empty() {
                continue;
            }
            pending.push(Entry {
                source: Source::Transaction(tx.txid),
                block: None,
                received: sum(received)?,
                spent: sum(spent)?,
                fee: tx.fee,
                escrow,
            });
        }
        self.pending = pending;
        self.pending_spends = pending_spends;
        Ok(())
    }

    /// The address to show. It changes only when asked to.
    pub fn address(&self) -> ShieldedAddress {
        self.keys.address(self.data.address_index)
    }

    /// Old addresses keep working
    pub fn new_address(&mut self) -> anyhow::Result<ShieldedAddress> {
        self.data.address_index += 1;
        self.save()?;
        Ok(self.address())
    }

    pub fn balance(&self) -> anyhow::Result<Balance> {
        let unspent = |(idx, note): &(usize, &OwnedNote)| {
            note.spent.is_none()
                && note.escrow.is_none()
                && !self.pending_spends.contains(idx)
        };
        let confirmed = sum(self
            .data
            .notes
            .iter()
            .enumerate()
            .filter(unspent)
            .map(|(_, note)| note.note.value()))?;
        let pending = sum(self.pending.iter().map(|entry| entry.received))?;
        Ok(Balance {
            total: sum([confirmed, pending])?,
            spendable: sum(self
                .spendable(None)
                .into_iter()
                .map(|note| note.note.value()))?,
        })
    }

    /// Pending ones first, then newest first
    pub fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.pending.iter().chain(self.data.entries.iter().rev())
    }

    pub fn sent(&self, txid: &Txid) -> Option<&Sent> {
        self.data.sent.get(txid)
    }

    /// An address for what a swap pays to this wallet
    pub fn swap_address(&self) -> ShieldedAddress {
        self.keys.swap_address()
    }

    /// Transactions that reserve notes for a swap, and were not mined yet
    pub fn held_transactions(&self) -> Vec<Txid> {
        self.data
            .outbox
            .iter()
            .filter(|outgoing| outgoing.held && outgoing.mined.is_none())
            .map(|outgoing| outgoing.compact.txid)
            .collect()
    }

    /// Whether [`Self::prepare_replacement`] can replace a transaction
    pub fn is_replaceable(&self, txid: &Txid) -> bool {
        self.unmined(txid).is_some()
    }

    fn unmined(&self, txid: &Txid) -> Option<&Outgoing> {
        self.data.outbox.iter().find(|outgoing| {
            outgoing.mined.is_none()
                && !outgoing.held
                && outgoing.compact.txid == *txid
        })
    }

    /// Transactions that the server should have in its mempool, but has not
    pub fn missing_transactions(&self) -> Vec<Transaction> {
        self.data
            .outbox
            .iter()
            .filter(|outgoing| {
                outgoing.mined.is_none()
                    && !outgoing.held
                    && !self
                        .mempool
                        .iter()
                        .any(|tx| tx.txid == outgoing.compact.txid)
            })
            .map(|outgoing| outgoing.transaction.clone())
            .collect()
    }

    /// Notes that can be spent now, the most valuable ones first.
    /// Those that `replaces` spends come before all others.
    fn spendable(&self, replaces: Option<&Outgoing>) -> Vec<&OwnedNote> {
        let Some((tip, _)) = self.tip() else {
            return Vec::new();
        };
        let replaced: BTreeSet<usize> = replaces
            .into_iter()
            .flat_map(|outgoing| &outgoing.compact.actions)
            .filter_map(action_nullifier)
            .filter_map(|nullifier| self.by_nullifier.get(&nullifier).copied())
            .collect();
        let mut notes: Vec<_> = self
            .data
            .notes
            .iter()
            .enumerate()
            .filter(|(idx, note)| {
                note.spent.is_none()
                    && note.escrow.is_none()
                    && note.height.saturating_add(ANCHOR_DEPTH) <= tip
                    && (replaced.contains(idx)
                        || !self.pending_spends.contains(idx))
            })
            .collect();
        notes.sort_by_key(|(idx, note)| {
            (
                !replaced.contains(idx),
                std::cmp::Reverse(note.note.value()),
            )
        });
        notes.into_iter().map(|(_, note)| note).collect()
    }

    /// The most that a single transaction can pay, and its fee
    pub fn max_payment(&self) -> anyhow::Result<(Amount, Amount)> {
        let mut total = Amount::ZERO;
        let mut best = (Amount::ZERO, standard_fee(2));
        for (idx, note) in self
            .spendable(None)
            .into_iter()
            .take(MAX_SPENDS)
            .enumerate()
        {
            total = sum([total, note.note.value()])?;
            // Another small note may cost more than it is worth
            let fee = standard_fee((idx + 1).max(2));
            if let Some(value) = total.checked_sub(fee)
                && value > best.0
            {
                best = (value, fee);
            }
        }
        Ok(best)
    }

    /// The fee that a transaction would pay
    pub fn estimate_fee(&self, order: &Order) -> anyhow::Result<Amount> {
        let notes = self.spendable(None);
        let (_, fee) = select(&notes, order.value(), |n| order.fee(n), 1)?;
        Ok(fee)
    }

    /// Fast, as opposed to [`Prepared::finish`]
    pub fn prepare(&self, order: Order) -> anyhow::Result<Prepared> {
        let notes = self.spendable(None);
        let (count, fee) = select(&notes, order.value(), |n| order.fee(n), 1)?;
        self.build(&notes[..count], order, fee, None)
    }

    /// Replace a pending transaction by one that does the same with a higher
    /// fee, or that returns the funds to the wallet
    pub fn prepare_replacement(
        &self,
        txid: Txid,
        cancel: bool,
    ) -> anyhow::Result<Prepared> {
        let original = self.unmined(&txid).ok_or(Error::NotPending)?;
        let order = if cancel {
            Order::default()
        } else {
            Order {
                payment: self.sent(&txid).and_then(|sent| sent.payment),
                is_escrow: false,
            }
        };
        let notes = self.spendable(Some(original));
        let replaced = original
            .compact
            .actions
            .iter()
            .filter_map(action_nullifier)
            .filter(|nullifier| self.by_nullifier.contains_key(nullifier))
            .count();
        let old_fee = original.compact.fee.to_grains();
        let fee =
            |spends| order.fee(spends).max(Amount::from_grains(old_fee * 2));
        // Spending all of its notes makes sure that only one can be mined
        let (count, fee) = select(&notes, order.value(), fee, replaced)?;
        self.build(&notes[..count], order, fee, Some(txid))
    }

    fn build(
        &self,
        notes: &[&OwnedNote],
        order: Order,
        fee: Amount,
        replaces: Option<Txid>,
    ) -> anyhow::Result<Prepared> {
        let depth = self.anchor_depth(Error::NotEnoughFunds)?;
        let total = sum(notes.iter().map(|note| note.note.value()))?;
        let change = sum([order.value(), fee])
            .ok()
            .and_then(|spent| total.checked_sub(spent))
            .ok_or(Error::NotEnoughFunds)?;
        // The transaction is dropped, and changes nothing
        let (tree, _txn) = self.load_tree(self.env.write_txn()?)?;
        let anchor = tree
            .root_at_checkpoint_depth(Some(depth))?
            .context("the anchor is unknown")?;
        let mut builder = types_orchard::Builder::new(
            types_orchard::BundleFlags::ENABLED,
            false,
            anchor.into(),
        )?;
        for note in notes {
            let path = tree
                .witness_at_checkpoint_depth(note.position.into(), depth)?
                .context("the position of a note is unknown")?;
            builder.add_spend(self.keys.fvk.clone(), note.note, path.into())?;
        }
        if let Some((address, value)) = order.payment {
            builder
                .add_output(address, NoteValue::from_raw(value.to_grains()))?;
        }
        builder.add_output(
            self.keys.change_address(),
            NoteValue::from_raw(change.to_grains()),
        )?;
        Ok(Prepared {
            builder,
            signing_key: self.keys.signing_key()?,
            order,
            replaces,
            fee,
        })
    }

    /// Remember a transaction, before it is sent to anyone
    pub fn add_outgoing(
        &mut self,
        finished: &Finished,
        now: u64,
    ) -> anyhow::Result<()> {
        let compact = CompactTx::new(&finished.transaction);
        // The notes may have been spent while this was proven
        let spends_known_notes = compact
            .actions
            .iter()
            .filter_map(action_nullifier)
            .filter_map(|nullifier| self.by_nullifier.get(&nullifier))
            .all(|idx| self.data.notes[*idx].spent.is_none());
        anyhow::ensure!(spends_known_notes, Error::NotPending);
        self.data.sent.insert(
            compact.txid,
            Sent {
                payment: finished.order.payment,
                time: now,
            },
        );
        self.data.outbox.push(Outgoing {
            transaction: finished.transaction.clone(),
            compact,
            mined: None,
            held: finished.order.is_escrow,
        });
        self.save()?;
        self.update_pending()
    }

    /// The server accepted a transaction, so the one that it replaces is gone
    pub fn confirm_outgoing(
        &mut self,
        finished: &Finished,
    ) -> anyhow::Result<()> {
        if let Some(replaced) = finished.replaces {
            self.remove_outgoing(&replaced)?;
        }
        Ok(())
    }

    /// Forget a transaction that was not accepted
    pub fn remove_outgoing(&mut self, txid: &Txid) -> anyhow::Result<()> {
        self.data
            .outbox
            .retain(|tx| tx.mined.is_some() || tx.compact.txid != *txid);
        self.mempool.retain(|tx| tx.txid != *txid);
        self.save()?;
        self.update_pending()
    }
}

/// How many of the notes to spend, in their order, but at least `min`, and the
/// fee
fn select(
    notes: &[&OwnedNote],
    value: Amount,
    fee: impl Fn(usize) -> Amount,
    min: usize,
) -> anyhow::Result<(usize, Amount)> {
    let mut total = Amount::ZERO;
    for (idx, note) in notes.iter().take(MAX_SPENDS.max(min)).enumerate() {
        let count = idx + 1;
        total = sum([total, note.note.value()])?;
        let fee = fee(count);
        if count >= min && total >= sum([value, fee])? {
            return Ok((count, fee));
        }
    }
    Err(Error::NotEnoughFunds.into())
}

fn nullifier_bytes(nullifier: &Nullifier) -> [u8; 32] {
    Nullifier::peel_ref(nullifier).to_bytes()
}

fn action_nullifier(action: &CompactAction) -> Option<[u8; 32]> {
    action.parse().map(|action| action.nullifier().to_bytes())
}
