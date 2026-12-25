//! What the light server and the wallet say to each other.
//!
//! The server sends the same thing to everybody: compact blocks, which hold
//! just enough for a wallet to find its own notes by trial decryption. It never
//! learns addresses, viewing keys or balances.
//!
//! Bodies are bincode, except for `/v1/info`, `/v1/status` and errors, which
//! are JSON so that they can be read with curl.

use bytemuck::TransparentWrapper as _;
use dark_scruple_types::{
    Amount, BlockHash, Transaction, Txid,
    orchard::{self as types_orchard, Anchor, Frontier},
};
use orchard::note_encryption;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use zcash_note_encryption::EphemeralKeyBytes;

/// Changes whenever old wallets can no longer talk to the server
pub const API_VERSION: u32 = 3;

/// Most blocks in a response to `/v1/blocks`
pub const MAX_BLOCKS: u32 = 1000;

pub mod path {
    /// GET, JSON [`Info`](crate::Info)
    pub const INFO: &str = "/v1/info";
    /// GET `?after=<revision>`, JSON [`Status`](crate::Status).
    /// Waits for up to half a minute until the revision is a different one.
    pub const STATUS: &str = "/v1/status";
    /// GET `?from=<height>&limit=<n>`, a list of
    /// [`CompactBlock`](crate::CompactBlock)s
    pub const BLOCKS: &str = "/v1/blocks";
    /// GET, a list of [`CompactTx`](crate::CompactTx)s
    pub const MEMPOOL: &str = "/v1/mempool";
    /// GET `?height=<n>` or `?time=<unix>`, the last known
    /// [`TreeState`](crate::TreeState) that is not after it, if any
    pub const TREE: &str = "/v1/tree";
    /// POST a transaction
    pub const SUBMIT: &str = "/v1/submit";
}

pub fn encode<T: Serialize>(value: &T) -> Vec<u8> {
    bincode::serialize(value).expect("these types can always be encoded")
}

pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> bincode::Result<T> {
    bincode::deserialize(bytes)
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Info {
    pub api_version: u32,
    /// Hex. Derived from scruple's genesis block and the slot. A wallet stays
    /// with the first chain that it was used with.
    #[serde(default)]
    pub chain_id: String,
    /// `mainnet`, `testnet` or `devnet`
    pub network: String,
    /// Drivechain slot of scruple that this chain is pegged to
    pub slot: u8,
}

impl Info {
    /// How wallets knew the chain up to version 2 of the API. That blockchain
    /// was replaced by the one that `chain_id` stands for.
    pub fn replaced_chain(&self) -> String {
        format!("{}/{}", self.network, self.slot)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Tip {
    pub height: u32,
    pub hash: BlockHash,
    pub time: u64,
}

#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize,
)]
pub struct Status {
    /// Different whenever the tip or the mempool changed
    pub revision: u64,
    pub tip: Option<Tip>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CompactAction {
    nullifier: [u8; 32],
    cmx: [u8; 32],
    ephemeral_key: [u8; 32],
    /// The 52 bytes that hold the note. Serde has no longer arrays than 32.
    ciphertext: ([u8; 32], [u8; 20]),
}

impl CompactAction {
    fn new<A>(action: &types_orchard::Action<A>) -> Self {
        let encrypted = types_orchard::TransmittedNoteCiphertext::peel_ref(
            action.encrypted_note(),
        );
        let ciphertext = &encrypted.enc_ciphertext.0;
        Self {
            nullifier: types_orchard::Nullifier::peel_ref(action.nullifier())
                .to_bytes(),
            cmx: action.cmx().0.to_bytes(),
            ephemeral_key: encrypted.epk_bytes,
            ciphertext: (
                ciphertext[..32].try_into().unwrap(),
                ciphertext[32..52].try_into().unwrap(),
            ),
        }
    }

    pub fn from_bundle(
        bundle: &types_orchard::Bundle<types_orchard::Authorized>,
    ) -> Vec<Self> {
        bundle.actions().iter().map(Self::new).collect()
    }

    /// `None` if the server sent something that is not a field element
    pub fn parse(&self) -> Option<note_encryption::CompactAction> {
        let mut ciphertext = [0; 52];
        ciphertext[..32].copy_from_slice(&self.ciphertext.0);
        ciphertext[32..].copy_from_slice(&self.ciphertext.1);
        Some(note_encryption::CompactAction::from_parts(
            orchard::note::Nullifier::from_bytes(&self.nullifier)
                .into_option()?,
            orchard::note::ExtractedNoteCommitment::from_bytes(&self.cmx)
                .into_option()?,
            EphemeralKeyBytes(self.ephemeral_key),
            ciphertext,
        ))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CompactTx {
    pub txid: Txid,
    /// Fees are public
    pub fee: Amount,
    pub actions: Vec<CompactAction>,
}

impl CompactTx {
    pub fn new(transaction: &Transaction) -> Self {
        Self {
            txid: transaction.txid(),
            fee: transaction.get_fee().unwrap_or(Amount::ZERO),
            actions: CompactAction::from_bundle(&transaction.orchard_bundle),
        }
    }
}

/// Notes are appended to the tree in this order: pegged, coinbase, transactions
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CompactBlock {
    pub height: u32,
    pub hash: BlockHash,
    pub prev_hash: Option<BlockHash>,
    pub time: u64,
    /// Root of the note commitment tree after this block
    pub orchard_root: Anchor,
    /// Commitments of notes that came from scruple. Wallets do not look for
    /// their own ones there, but the tree cannot be computed without them.
    pub pegged: Vec<[u8; 32]>,
    pub coinbase: Vec<CompactAction>,
    pub transactions: Vec<CompactTx>,
}

/// The note commitment tree after a block. A wallet that starts here does not
/// need any earlier block.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TreeState {
    pub height: u32,
    pub hash: BlockHash,
    pub time: u64,
    pub frontier: Frontier,
}
