//! The dark scruple side of swaps, as in SPEC.md of ../swap-market. Not used by
//! the app yet.
//!
//! - `escrow` and `frost`: what both parties sign

pub mod escrow;
pub mod frost;

#[path = "../../../dark-scruple/lib/frost_redpallas.rs"]
#[allow(dead_code, unused_imports)]
mod frost_redpallas;

type Result<T, E = String> = std::result::Result<T, E>;

fn err<E: std::fmt::Display>(
    context: &'static str,
) -> impl FnOnce(E) -> String {
    move |err| format!("{context}: {err}")
}

/// Hex without a prefix, unlike what `const_hex` writes
mod hex {
    pub use const_hex::serde::deserialize;

    pub fn serialize<S: serde::Serializer>(
        bytes: impl AsRef<[u8]>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&const_hex::encode(bytes))
    }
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
