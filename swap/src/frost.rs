//! 2-of-2 FROST: key generation, and signatures with one round trip.
//!
//! The party that a transaction pays asks for the signature. It commits to its
//! nonces in the request, the co-signer replies with its own commitments and
//! signature share, and the requester completes the signature.

use std::collections::BTreeMap;

use rand_core_06::OsRng;
use serde::{Deserialize, Serialize};

use crate::{
    Result, err,
    frost_redpallas::{
        Identifier, SigningPackage,
        keys::{KeyPackage, PublicKeyPackage, dkg},
        rerandomized::{self, RandomizedParams, Randomizer, SignatureShare},
        round1::{self, SigningCommitments, SigningNonces},
    },
};

/// The parties of a swap, and their FROST identifiers
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Has Dark Scruple coins, funds the escrow, and gets paid over Lightning
    Seller,
    /// Pays over Lightning, and claims the escrow
    Buyer,
}

impl Role {
    fn id(self) -> Identifier {
        match self {
            Self::Seller => 1u16,
            Self::Buyer => 2,
        }
        .try_into()
        .expect("not zero")
    }

    fn peer(self) -> Self {
        match self {
            Self::Seller => Self::Buyer,
            Self::Buyer => Self::Seller,
        }
    }
}

/// A party's share of the escrow key
#[derive(Clone, Deserialize, Serialize)]
pub struct KeyShare {
    role: Role,
    #[serde(with = "const_hex")]
    key: Vec<u8>,
    #[serde(with = "const_hex")]
    public: Vec<u8>,
}

impl KeyShare {
    fn key(&self) -> Result<KeyPackage> {
        KeyPackage::deserialize(&self.key).map_err(err("key share"))
    }

    fn public(&self) -> Result<PublicKeyPackage> {
        PublicKeyPackage::deserialize(&self.public).map_err(err("public key"))
    }

    /// The key that both parties hold together: the `ak` of the escrow
    pub fn group_key(&self) -> Result<[u8; 32]> {
        self.public()?
            .verifying_key()
            .serialize()
            .map_err(err("group key"))?
            .try_into()
            .map_err(|_| "group key: wrong size".into())
    }
}

enum DkgState {
    Round1(
        dkg::round1::SecretPackage<crate::frost_redpallas::PallasBlake2b512>,
    ),
    Round2 {
        secret: dkg::round2::SecretPackage<
            crate::frost_redpallas::PallasBlake2b512,
        >,
        peer: dkg::round1::Package<crate::frost_redpallas::PallasBlake2b512>,
    },
}

/// Distributed key generation. Nobody ever knows the whole key.
/// It only lives in memory: nothing is at stake until it is done.
pub struct Dkg {
    role: Role,
    state: Option<DkgState>,
}

impl Dkg {
    pub fn new(role: Role) -> Result<(Self, Vec<u8>)> {
        let (secret, package) =
            dkg::part1(role.id(), 2, 2, OsRng).map_err(err("dkg part 1"))?;
        let package = package.serialize().map_err(err("dkg part 1"))?;
        let state = Some(DkgState::Round1(secret));
        Ok((Self { role, state }, package))
    }

    pub fn round2(&mut self, peer: &[u8]) -> Result<Vec<u8>> {
        let Some(DkgState::Round1(secret)) = self.state.take() else {
            return Err("dkg: out of order".into());
        };
        let peer = dkg::round1::Package::deserialize(peer)
            .map_err(err("dkg part 1"))?;
        let received = BTreeMap::from([(self.role.peer().id(), peer.clone())]);
        let (secret, packages) =
            dkg::part2(secret, &received).map_err(err("dkg part 2"))?;
        self.state = Some(DkgState::Round2 { secret, peer });
        packages[&self.role.peer().id()]
            .serialize()
            .map_err(err("dkg part 2"))
    }

    pub fn finish(&mut self, peer: &[u8]) -> Result<KeyShare> {
        let Some(DkgState::Round2 {
            secret,
            peer: round1,
        }) = self.state.take()
        else {
            return Err("dkg: out of order".into());
        };
        let peer = dkg::round2::Package::deserialize(peer)
            .map_err(err("dkg part 2"))?;
        let id = self.role.peer().id();
        let (key, public) = dkg::part3(
            &secret,
            &BTreeMap::from([(id, round1)]),
            &BTreeMap::from([(id, peer)]),
        )
        .map_err(err("dkg part 3"))?;
        Ok(KeyShare {
            role: self.role,
            key: key.serialize().map_err(err("key share"))?,
            public: public.serialize().map_err(err("public key"))?,
        })
    }
}

/// Reply of the co-signer
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CoSignature {
    #[serde(with = "crate::hex")]
    commitments: Vec<u8>,
    #[serde(with = "crate::hex")]
    share: Vec<u8>,
}

/// The requester's side of a signature. The nonces only live here, and
/// [`Self::finish`] consumes them, so that they cannot be used twice.
pub struct Signing {
    nonces: SigningNonces,
    commitments: SigningCommitments,
}

impl Signing {
    /// Returns the commitments to send
    pub fn new(share: &KeyShare) -> Result<(Self, Vec<u8>)> {
        let (nonces, commitments) =
            round1::commit(share.key()?.signing_share(), &mut OsRng);
        let bytes = commitments.serialize().map_err(err("commitments"))?;
        Ok((
            Self {
                nonces,
                commitments,
            },
            bytes,
        ))
    }

    pub fn finish(
        self,
        share: &KeyShare,
        message: &[u8; 32],
        alpha: &[u8; 32],
        reply: &CoSignature,
    ) -> Result<[u8; 64]> {
        let theirs = SigningCommitments::deserialize(&reply.commitments)
            .map_err(err("commitments"))?;
        let their_share = SignatureShare::deserialize(&reply.share)
            .map_err(err("signature share"))?;
        let package = SigningPackage::new(
            BTreeMap::from([
                (share.role.id(), self.commitments),
                (share.role.peer().id(), theirs),
            ]),
            message,
        );
        let randomizer =
            Randomizer::deserialize(alpha).map_err(err("randomizer"))?;
        let public = share.public()?;
        let params = RandomizedParams::from_randomizer(
            public.verifying_key(),
            randomizer,
        );
        let our_share = rerandomized::sign(
            &package,
            &self.nonces,
            &share.key()?,
            randomizer,
        )
        .map_err(err("sign"))?;
        let shares = BTreeMap::from([
            (share.role.id(), our_share),
            (share.role.peer().id(), their_share),
        ]);
        rerandomized::aggregate(&package, &shares, &public, &params)
            .map_err(err("aggregate"))?
            .serialize()
            .map_err(err("signature"))?
            .try_into()
            .map_err(|_| "signature: wrong size".into())
    }
}

/// Sign `message` for the peer. The caller must know what it signs.
pub fn cosign(
    share: &KeyShare,
    message: &[u8; 32],
    alpha: &[u8; 32],
    commitments: &[u8],
) -> Result<CoSignature> {
    let theirs = SigningCommitments::deserialize(commitments)
        .map_err(err("commitments"))?;
    let key = share.key()?;
    let (nonces, ours) = round1::commit(key.signing_share(), &mut OsRng);
    let package = SigningPackage::new(
        BTreeMap::from([
            (share.role.id(), ours),
            (share.role.peer().id(), theirs),
        ]),
        message,
    );
    let randomizer =
        Randomizer::deserialize(alpha).map_err(err("randomizer"))?;
    let signature = rerandomized::sign(&package, &nonces, &key, randomizer)
        .map_err(err("sign"))?;
    Ok(CoSignature {
        commitments: ours.serialize().map_err(err("commitments"))?,
        share: signature.serialize(),
    })
}
