//! Swaps dark scruple coins and Lightning sats with other wallets, and with the
//! page of ../swap-market. Nobody in between ever holds the coins.
//!
//! - `escrow` and `frost`: what both parties sign
//! - `swap`: the protocol, and what happens after agreeing
//! - `market`: offers, over nostr
//! - `net`: messages between the parties, over iroh
//! - `lightning`: the Lightning wallet
//! - `service`: runs all of it in the background

mod config;
mod lightning;
mod market;
mod net;
mod service;
mod store;
mod swap;

pub use config::FEE;
pub use lightning::Balance;
pub use market::{Offer, Side};
pub use service::{Negotiation, Snapshot, Swaps};
pub use store::{Role, Status, Summary};

/// The same source as in the page, so that both always agree
#[path = "../../../swap-market/crates/dark/src/escrow.rs"]
mod escrow;
#[path = "../../../swap-market/crates/dark/src/frost.rs"]
mod frost;
#[path = "../../../dark-scruple/lib/frost_redpallas.rs"]
#[allow(dead_code, unused_imports)]
mod frost_redpallas;

type Result<T, E = String> = std::result::Result<T, E>;

fn err<E: std::fmt::Display>(
    context: &'static str,
) -> impl FnOnce(E) -> String {
    move |err| format!("{context}: {err}")
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("the system provides randomness");
    bytes
}

fn rng_from(seed: [u8; 32]) -> rand::rngs::ChaCha20Rng {
    <rand::rngs::ChaCha20Rng as rand::SeedableRng>::from_seed(seed)
}

fn rng() -> rand::rngs::ChaCha20Rng {
    rng_from(random_bytes())
}
