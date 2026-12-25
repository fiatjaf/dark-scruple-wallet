//! The seed phrase, and what derives from it. Everything belongs to the account
//! that the dark scruple node's own wallet uses for payments, and to that of
//! ../swap-market.

use anyhow::{Context as _, anyhow};
use bip39::{Language, Mnemonic, MnemonicType, Seed};
use dark_scruple_types::{
    ShieldedAddress,
    orchard::{
        FullViewingKey, IncomingViewingKey, Scope, SpendAuthorizingKey,
        SpendingKey,
    },
};
use zeroize::Zeroizing;

/// ZIP 32 coin type ("THOR")
const COIN_TYPE: u32 = 0x5448_4f52;

const ACCOUNT: u32 = 0;

/// Addresses from here on are for swaps, one for each. They are found without
/// remembering them, like all others.
const SWAP_ADDRESSES: u32 = 1 << 31;

/// A new 24-word seed phrase
pub fn generate_phrase() -> Zeroizing<String> {
    let mnemonic = Mnemonic::new(MnemonicType::Words24, Language::English);
    Zeroizing::new(mnemonic.phrase().to_owned())
}

/// Lower case words, separated by single spaces
pub fn normalize_phrase(phrase: &str) -> Zeroizing<String> {
    let words: Vec<_> = phrase.split_whitespace().collect();
    Zeroizing::new(words.join(" ").to_lowercase())
}

/// Whether it is a word that seed phrases can have
pub fn is_word(word: &str) -> bool {
    Language::English
        .wordlist()
        .get_words_by_prefix(word)
        .contains(&word)
}

/// Words that start with `prefix`
pub fn suggest(prefix: &str) -> &'static [&'static str] {
    Language::English.wordlist().get_words_by_prefix(prefix)
}

pub struct Keys {
    seed: Zeroizing<[u8; 64]>,
    pub fvk: FullViewingKey,
    /// For payments, and for change
    pub ivks: [IncomingViewingKey; 2],
}

impl Keys {
    pub fn from_phrase(phrase: &str) -> anyhow::Result<Self> {
        let phrase = normalize_phrase(phrase);
        let mnemonic = Mnemonic::from_phrase(&phrase, Language::English)
            .map_err(|_| anyhow!("This is not a valid recovery phrase"))?;
        let seed = Seed::new(&mnemonic, "");
        let seed = Zeroizing::new(
            <[u8; 64]>::try_from(seed.as_bytes()).expect("seeds are 64 bytes"),
        );
        let fvk = FullViewingKey::from(&spending_key(&seed)?);
        let ivks =
            [Scope::External, Scope::Internal].map(|scope| fvk.to_ivk(scope));
        Ok(Self { seed, fvk, ivks })
    }

    pub fn signing_key(&self) -> anyhow::Result<SpendAuthorizingKey> {
        Ok(SpendAuthorizingKey::from(&spending_key(&self.seed)?))
    }

    /// Another one that nobody has seen before
    pub fn swap_address(&self) -> ShieldedAddress {
        self.address(SWAP_ADDRESSES | rand::random::<u32>())
    }

    /// Nobody can tell whether two addresses belong to the same wallet
    pub fn address(&self, index: u32) -> ShieldedAddress {
        ShieldedAddress(self.fvk.address_at(index, Scope::External))
    }

    pub fn change_address(&self) -> ShieldedAddress {
        ShieldedAddress(self.fvk.address_at(0u32, Scope::Internal))
    }
}

fn spending_key(seed: &[u8; 64]) -> anyhow::Result<SpendingKey> {
    let account = zip32::AccountId::try_from(ACCOUNT).expect("a valid account");
    SpendingKey::from_zip32_seed(seed, COIN_TYPE, account)
        .map_err(|err| anyhow!("{err}"))
        .context("failed to derive a key")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phrases() {
        let phrase = generate_phrase();
        assert_eq!(phrase.split(' ').count(), 24);
        assert!(phrase.split(' ').all(is_word));
        assert!(!is_word("aband"));
        assert!(suggest("aband").contains(&"abandon"));
        let messy = format!("  {}\n", phrase.to_uppercase().replace(' ', "  "));
        let keys = Keys::from_phrase(&messy).unwrap();
        let same = Keys::from_phrase(&phrase).unwrap();
        assert_eq!(keys.address(0), same.address(0));
        assert_ne!(keys.address(0), keys.address(1));
        assert_ne!(keys.swap_address(), keys.swap_address());
        assert!(Keys::from_phrase("abandon abandon").is_err());
    }
}
