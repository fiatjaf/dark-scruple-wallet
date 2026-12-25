//! A light wallet for dark scruple.
//!
//! - [`keys`]: the seed phrase, and what derives from it
//! - [`wallet`]: finds notes in compact blocks, and creates transactions
//! - [`client`]: talks to the light server
//! - [`engine`]: keeps a wallet in sync, in the background

pub mod client;
pub mod engine;
pub mod keys;
pub mod settings;
pub mod wallet;

pub use dark_scruple_types::{Amount, ShieldedAddress, TICKER, Txid};
