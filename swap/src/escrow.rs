//! The escrow of a swap: a note of a 2-of-2 key, and pre-signed transactions
//! that spend it, as in `htlc_tests.rs` of dark-scruple.
//!
//! - the claim pays the buyer, and needs the preimage of the Lightning payment
//! - the refund pays the seller, and needs a height
//! - the release pays the seller without condition. The buyer only signs it if
//!   the swap fails before paying.
//!
//! Each transaction is created by the party that it pays, from a seed that it
//! keeps to itself. The seed makes the transaction reproducible, so that a
//! restart loses nothing. It must be secret: Orchard pads transactions
//! with dummy spends, and whoever knows the secrets of a dummy can spend it
//! first, in a transaction of its own, which makes this one invalid forever.
//!
//! The co-signer sees only what the signature covers. See [`check_effects`].

use dark_scruple_types::{
    Transaction, UnsignedTransaction,
    orchard::{
        Address, Anchor, BorshSerializeWithoutAuth, Builder, BundleFlags,
        ExternallySigned, FullViewingKey, MerklePath, Note, NoteValue, Scope,
        SpendingKey,
    },
    program,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::{
    Result, err,
    frost::{self, CoSignature, KeyShare, Signing},
    random_bytes, rng, rng_from,
};

/// When a transaction that spends the escrow is valid
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Condition {
    /// Reveals the preimage of a hash
    Claim(#[serde(with = "const_hex")] [u8; 32]),
    /// Waits for a height
    Refund(u32),
    /// Always
    Release,
}

impl Condition {
    pub fn program(&self) -> Vec<u8> {
        match self {
            Self::Claim(hash) => program::hashlock(hash),
            Self::Refund(height) => program::timelock(*height),
            Self::Release => Vec::new(),
        }
    }
}

/// The part of the viewing key that is not the FROST key. The parties share
/// it, so that both can see the escrow note.
pub fn new_viewing_half() -> [u8; 64] {
    loop {
        if let Some(key) = SpendingKey::from_bytes(random_bytes()).into_option()
        {
            let fvk = FullViewingKey::from(&key).to_bytes();
            return fvk[32..].try_into().expect("64 bytes");
        }
    }
}

pub fn viewing_key(
    share: &KeyShare,
    half: &[u8; 64],
) -> Result<FullViewingKey> {
    let mut bytes = [0; 96];
    bytes[..32].copy_from_slice(&share.group_key()?);
    bytes[32..].copy_from_slice(half);
    FullViewingKey::from_bytes(&bytes)
        .ok_or_else(|| "invalid escrow viewing key".into())
}

/// The address that the seller funds
pub fn address(fvk: &FullViewingKey) -> Address {
    dark_scruple_types::ShieldedAddress(fvk.address_at(0u32, Scope::External))
}

/// Everything that defines a transaction that spends the escrow
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Spend {
    /// Secret. See the module's documentation.
    #[serde(with = "const_hex")]
    pub seed: [u8; 32],
    #[serde(with = "const_hex")]
    pub fvk: [u8; 96],
    pub note: Note,
    pub payee: Address,
    pub fee: u64,
    pub condition: Condition,
}

/// What the requester sends to the co-signer
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SignRequest {
    /// The bundle, as the txid hashes it
    #[serde(with = "crate::hex")]
    pub effects: Vec<u8>,
    #[serde(with = "crate::hex")]
    pub alpha: [u8; 32],
    #[serde(with = "crate::hex")]
    pub commitments: Vec<u8>,
}

impl Spend {
    /// Always returns the same transaction
    fn build(&self) -> Result<(UnsignedTransaction, Vec<u8>)> {
        let mut rng = rng_from(self.seed);
        let fvk = FullViewingKey::from_bytes(&self.fvk)
            .ok_or("invalid escrow viewing key")?;
        let value = self
            .note
            .value()
            .to_grains()
            .checked_sub(self.fee)
            .filter(|value| *value > 0)
            .ok_or("the escrow does not cover the fee")?;
        let mut builder =
            Builder::new_anchor_deferred(BundleFlags::ENABLED, false)
                .map_err(err("escrow spend"))?;
        builder
            .add_spend_unwitnessed(fvk, self.note)
            .map_err(err("escrow spend"))?;
        builder
            .add_output(self.payee, NoteValue::from_raw(value))
            .map_err(err("escrow output"))?;
        let (bundle, _): (ExternallySigned, _) = builder
            .build_external(&mut rng)
            .map_err(err("escrow spend"))?;
        let effects = bundle.effects().map_err(err("escrow spend"))?;
        let effects =
            borsh::to_vec(BorshSerializeWithoutAuth::wrap_ref(&effects))
                .map_err(err("escrow spend"))?;
        let unsigned = UnsignedTransaction::new(
            bundle,
            None,
            self.condition.program(),
            rng,
        )
        .map_err(err("escrow spend"))?;
        Ok((unsigned, effects))
    }

    fn signing_request(
        unsigned: &UnsignedTransaction,
    ) -> Result<dark_scruple_types::orchard::SigningRequest> {
        match unsigned.signing_requests()[..] {
            [request] => Ok(request),
            _ => Err("expected a single escrow spend".into()),
        }
    }

    pub fn request(&self, share: &KeyShare) -> Result<(Signing, SignRequest)> {
        let (unsigned, effects) = self.build()?;
        let alpha = Self::signing_request(&unsigned)?.alpha;
        let (signing, commitments) = Signing::new(share)?;
        Ok((
            signing,
            SignRequest {
                effects,
                alpha,
                commitments,
            },
        ))
    }

    /// Complete the signature, and verify it
    pub fn sign(
        &self,
        share: &KeyShare,
        signing: Signing,
        reply: &CoSignature,
    ) -> Result<[u8; 64]> {
        let (mut unsigned, _) = self.build()?;
        let request = Self::signing_request(&unsigned)?;
        let signature =
            signing.finish(share, &unsigned.txid().0, &request.alpha, reply)?;
        unsigned
            .apply_signature(request.action, signature)
            .map_err(err("escrow signature"))?;
        Ok(signature)
    }

    /// The transaction, once the escrow note is spendable. Creates the proof,
    /// which takes a while.
    pub fn finish(
        &self,
        signature: [u8; 64],
        anchor: Anchor,
        path: MerklePath,
        preimage: Option<[u8; 32]>,
    ) -> Result<Transaction> {
        let payload = match (&self.condition, preimage) {
            (Condition::Claim(hash), Some(preimage)) => {
                if <[u8; 32]>::from(Sha256::digest(preimage)) != *hash {
                    return Err("wrong preimage".into());
                }
                vec![preimage.to_vec()]
            }
            (Condition::Claim(_), None) => {
                return Err("the claim needs the preimage".into());
            }
            (_, _) => Vec::new(),
        };
        let (mut unsigned, _) = self.build()?;
        let action = Self::signing_request(&unsigned)?.action;
        unsigned
            .apply_signature(action, signature)
            .map_err(err("escrow signature"))?;
        unsigned
            .set_witnesses(anchor, vec![(action, path)])
            .map_err(err("escrow witness"))?;
        let transaction =
            unsigned.finish(rng()).map_err(err("escrow proof"))?;
        Ok(Transaction {
            payload,
            ..transaction
        })
    }
}

/// Size of an action in [`SignRequest::effects`]: nullifier, cmx, epk and
/// ciphertext, then cv and rk
const ACTION_SIZE: usize = 32 + 32 + 32 + 52 + 32 + 32;
/// Flags and value balance
const BUNDLE_TAIL_SIZE: usize = 1 + 8;
/// Orchard pads bundles to two actions
const ACTIONS: usize = 2;
/// Version, hash, and value of a withdrawal
const WITHDRAWAL_SIZE: usize = 1 + 32 + 8;

/// The txid that the co-signer signs, if it certainly is that of a transaction
/// with the specified condition.
///
/// The co-signer does not care whom a transaction pays, but its condition is
/// what protects it. The txid hashes the bundle, the withdrawal and the
/// program one after the other, but *not the number of actions*. So the same
/// bytes may also be read as a bundle with another number of actions, followed
/// by another program, which the requester could choose freely, as part of the
/// ephemeral keys that nobody checks. Refuse whatever has a second reading.
fn check_effects(effects: &[u8], condition: &Condition) -> Result<[u8; 32]> {
    if effects.len() != ACTIONS * ACTION_SIZE + BUNDLE_TAIL_SIZE {
        return Err("signing request: unexpected size".into());
    }
    let mut hashed = effects.to_vec();
    // No withdrawal
    hashed.push(0);
    borsh::to_writer(&mut hashed, &condition.program())
        .map_err(err("program"))?;
    let readings = (1..)
        .map(|actions| actions * ACTION_SIZE + BUNDLE_TAIL_SIZE)
        .take_while(|end| *end < hashed.len())
        .filter(|end| {
            let program = match hashed[*end] {
                0 => end + 1,
                1 => end + 1 + WITHDRAWAL_SIZE,
                _ => return false,
            };
            hashed
                .get(program..program + 4)
                .map(|len| {
                    u32::from_le_bytes(len.try_into().expect("4 bytes"))
                        as usize
                })
                .is_some_and(|len| program + 4 + len == hashed.len())
        })
        .count();
    if readings != 1 {
        return Err("signing request: ambiguous transaction".into());
    }
    // Borsh writes the length of the domain
    const DOMAIN: &[u8] = b"dark-scruple-tx-v1";
    let mut hasher = blake3::Hasher::new();
    hasher.update(&(DOMAIN.len() as u32).to_le_bytes());
    hasher.update(DOMAIN);
    hasher.update(&hashed);
    Ok(hasher.finalize().into())
}

/// Sign the peer's transaction, if it has the specified condition
pub fn cosign(
    share: &KeyShare,
    request: &SignRequest,
    condition: &Condition,
) -> Result<CoSignature> {
    let txid = check_effects(&request.effects, condition)?;
    frost::cosign(share, &txid, &request.alpha, &request.commitments)
}

#[cfg(test)]
pub(crate) mod tests {
    use dark_scruple_types::{Amount, Deposit, DepositAddress, MainBlockHash};

    use super::*;

    /// The co-signer computes the same txid as dark-scruple
    #[test]
    fn txid_matches() {
        let key = SpendingKey::from_bytes([42; 32]).unwrap();
        let fvk = FullViewingKey::from(&key);
        let deposit = Deposit {
            address: DepositAddress::from_fvk(&fvk),
            value: Amount::from_grains(50_000),
        };
        for condition in [
            Condition::Claim([7; 32]),
            Condition::Refund(9),
            Condition::Release,
        ] {
            let spend = Spend {
                seed: [1; 32],
                fvk: fvk.to_bytes(),
                note: deposit.note(MainBlockHash([1; 32]), 0).unwrap(),
                payee: address(&fvk),
                fee: 10_000,
                condition,
            };
            let (unsigned, effects) = spend.build().unwrap();
            assert_eq!(
                check_effects(&effects, &condition).unwrap(),
                unsigned.txid().0
            );
            // Building it again gives the same transaction
            assert_eq!(spend.build().unwrap().0.txid(), unsigned.txid());
        }
    }

    #[test]
    fn ambiguous_requests_are_refused() {
        let claim = Condition::Claim([7; 32]);
        let mut effects = vec![0xaa; ACTIONS * ACTION_SIZE + BUNDLE_TAIL_SIZE];
        check_effects(&effects, &claim).unwrap();
        // Read as a single action, whose program succeeds right away
        let end = ACTION_SIZE + BUNDLE_TAIL_SIZE;
        let total = effects.len() + 1 + 4 + claim.program().len();
        for (withdrawal, start) in
            [(0, end + 1), (1, end + 1 + WITHDRAWAL_SIZE)]
        {
            let mut forged = effects.clone();
            forged[end] = withdrawal;
            forged[start..start + 4]
                .copy_from_slice(&((total - start - 4) as u32).to_le_bytes());
            assert!(
                check_effects(&forged, &claim)
                    .unwrap_err()
                    .contains("ambiguous")
            );
        }
        effects.push(0);
        assert!(
            check_effects(&effects, &claim)
                .unwrap_err()
                .contains("size")
        );
    }
}
