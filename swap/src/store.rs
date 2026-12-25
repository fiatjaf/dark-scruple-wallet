//! Swaps, and what identifies this wallet on the market, as files. A swap is
//! stored before each step that depends on it, since losing one in the middle
//! can lose coins.

use std::{
    collections::BTreeMap,
    fs::File,
    io::Write as _,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Context as _;
use dark_scruple_types::{
    Transaction, Txid,
    orchard::{FullViewingKey, Note},
};
use dsw_core::engine::unix_time;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

pub use crate::frost::Role;
use crate::{escrow::Spend, frost::KeyShare, market::Offer, random_bytes};

/// How far a swap is.
///
/// - seller: funding, funded, then paid, or refunding and refunded
/// - buyer: waiting, paying, claiming, done, or else failed, expired, released
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// The escrow is not in a block yet
    Funding,
    Funded,
    /// The seller got the sats
    Paid,
    Refunding,
    /// The seller got the escrow back
    Refunded,
    /// The escrow could not be funded in time
    Aborted,
    /// The escrow needs more confirmations
    Waiting,
    Paying,
    Claiming,
    /// The buyer got the escrow
    Done,
    /// The payment failed for good
    Failed,
    /// The escrow was not funded in time
    Expired,
    /// The buyer gave the escrow back
    Released,
}

impl Status {
    pub fn is_final(self) -> bool {
        match self {
            Self::Funding
            | Self::Funded
            | Self::Refunding
            | Self::Waiting
            | Self::Paying
            | Self::Claiming => false,
            Self::Paid
            | Self::Refunded
            | Self::Aborted
            | Self::Done
            | Self::Failed
            | Self::Expired
            | Self::Released => true,
        }
    }
}

/// A transaction, and the height at which it was last sent
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Submitted {
    pub txid: Txid,
    pub transaction: Transaction,
    pub height: Option<u32>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Swap {
    pub id: String,
    pub role: Role,
    pub status: Status,
    /// What the buyer receives
    pub grains: u64,
    /// What the seller receives
    pub sats: u64,
    /// Unix time
    pub created: u64,
    /// Id of the other party's iroh node
    pub peer: String,
    pub relay: Option<String>,
    pub share: KeyShare,
    #[serde(with = "const_hex")]
    pub fvk: [u8; 96],
    /// The one that is in the escrow
    pub note: Note,
    pub invoice: String,
    #[serde(with = "const_hex")]
    pub hash: [u8; 32],
    /// Of the invoice, in Unix time
    pub expires_at: u64,
    /// Height from which on the seller can take the escrow back
    pub timeout: u32,
    /// What pays the escrow to this wallet
    pub spend: Spend,
    #[serde(with = "const_hex")]
    pub signature: [u8; 64],
    /// Only the seller has it
    pub funding: Option<Submitted>,
    /// How often the buyer tried to pay
    pub attempts: u32,
    pub preimage: Option<String>,
    /// The transaction that `spend` describes, once it was created
    pub last: Option<Submitted>,
    /// Height at which it became final
    pub closed: Option<u32>,
    pub error: Option<String>,
}

/// What users see of a swap. Without its keys, so it can be passed around.
#[derive(Clone, Debug)]
pub struct Summary {
    pub id: String,
    pub role: Role,
    pub status: Status,
    /// What the buyer receives
    pub grains: u64,
    /// What the seller receives
    pub sats: u64,
    /// Unix time
    pub created: u64,
    /// Height from which on the seller can take the escrow back
    pub timeout: u32,
    /// What pays the escrow, which only the seller knows
    pub funding: Option<Txid>,
    /// What pays the escrow to this wallet
    pub last: Option<Txid>,
    pub error: Option<String>,
}

impl Swap {
    pub fn summary(&self) -> Summary {
        let txid = |submitted: &Submitted| submitted.txid;
        Summary {
            id: self.id.clone(),
            role: self.role,
            status: self.status,
            grains: self.grains,
            sats: self.sats,
            created: self.created,
            timeout: self.timeout,
            funding: self.funding.as_ref().map(txid),
            last: self.last.as_ref().map(txid),
            error: self.error.clone(),
        }
    }

    pub fn viewing_key(&self) -> anyhow::Result<FullViewingKey> {
        FullViewingKey::from_bytes(&self.fvk)
            .context("invalid escrow viewing key")
    }
}

/// Says nothing about the wallets
#[derive(Clone, Deserialize, Serialize)]
pub struct Identity {
    #[serde(with = "const_hex")]
    pub nostr: [u8; 32],
    #[serde(with = "const_hex")]
    pub iroh: [u8; 32],
    /// Our open offer
    pub offer: Option<Offer>,
}

pub struct Store {
    dir: PathBuf,
    swaps: Mutex<BTreeMap<String, Arc<Swap>>>,
    identity: Mutex<Identity>,
}

/// Replaces the file at once, and makes sure that it is on the disk
fn write(path: &Path, value: &impl Serialize) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec(value)?;
    let temporary = path.with_extension("new");
    let mut options = File::options();
    options.write(true).create(true).truncate(true);
    // They have keys
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&temporary)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    std::fs::rename(&temporary, path)?;
    #[cfg(unix)]
    File::open(path.parent().context("no directory")?)?.sync_all()?;
    Ok(())
}

impl Store {
    pub fn open(dir: &Path) -> anyhow::Result<Self> {
        let swaps_dir = dir.join("swaps");
        std::fs::create_dir_all(&swaps_dir)?;
        let mut swaps = BTreeMap::new();
        for entry in std::fs::read_dir(&swaps_dir)? {
            let path = entry?.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            let swap: Swap = serde_json::from_slice(&std::fs::read(&path)?)
                .with_context(|| {
                    format!("cannot read the swap in {}", path.display())
                })?;
            swaps.insert(swap.id.clone(), Arc::new(swap));
        }
        let path = dir.join("market.json");
        let identity = match std::fs::read(&path) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).context("invalid market.json")?
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let identity = Identity {
                    nostr: random_bytes(),
                    iroh: random_bytes(),
                    offer: None,
                };
                write(&path, &identity)?;
                identity
            }
            Err(err) => return Err(err).context("failed to read market.json"),
        };
        Ok(Self {
            dir: dir.to_owned(),
            swaps: Mutex::new(swaps),
            identity: Mutex::new(identity),
        })
    }

    pub fn identity(&self) -> Identity {
        self.identity.lock().clone()
    }

    pub fn set_offer(&self, offer: Option<Offer>) -> anyhow::Result<()> {
        let mut identity = self.identity.lock();
        identity.offer = offer;
        write(&self.dir.join("market.json"), &*identity)
    }

    /// Newest first
    pub fn swaps(&self) -> Vec<Arc<Swap>> {
        let mut swaps: Vec<_> = self.swaps.lock().values().cloned().collect();
        swaps.sort_by_key(|swap| std::cmp::Reverse(swap.created));
        swaps
    }

    pub fn get(&self, id: &str) -> Option<Arc<Swap>> {
        self.swaps.lock().get(id).cloned()
    }

    pub fn put(&self, swap: Swap) -> anyhow::Result<Arc<Swap>> {
        // Ids come from the peer, but were checked to be hex
        anyhow::ensure!(is_id(&swap.id), "invalid swap id");
        let mut swaps = self.swaps.lock();
        let path = self.dir.join("swaps").join(format!("{}.json", swap.id));
        write(&path, &swap)?;
        let swap = Arc::new(swap);
        swaps.insert(swap.id.clone(), swap.clone());
        Ok(swap)
    }
}

pub fn is_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// A swap whose parties agreed just now
pub struct Agreed {
    pub id: String,
    pub role: Role,
    pub grains: u64,
    pub sats: u64,
    pub peer: String,
    pub relay: Option<String>,
    pub share: KeyShare,
}

impl Agreed {
    #[allow(clippy::too_many_arguments)]
    pub fn sign(
        self,
        status: Status,
        fvk: &FullViewingKey,
        note: Note,
        invoice: String,
        hash: [u8; 32],
        expires_at: u64,
        timeout: u32,
        spend: Spend,
        signature: [u8; 64],
        funding: Option<Submitted>,
    ) -> Swap {
        Swap {
            id: self.id,
            role: self.role,
            status,
            grains: self.grains,
            sats: self.sats,
            created: unix_time(),
            peer: self.peer,
            relay: self.relay,
            share: self.share,
            fvk: fvk.to_bytes(),
            note,
            invoice,
            hash,
            expires_at,
            timeout,
            spend,
            signature,
            funding,
            attempts: 0,
            preimage: None,
            last: None,
            closed: None,
            error: None,
        }
    }
}
