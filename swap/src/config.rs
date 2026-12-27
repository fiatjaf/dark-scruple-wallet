//! What differs between networks. Has to agree with SPEC.md of ../swap-market.

use dark_scruple_types::Amount;

/// Name of the coins on the market, which has others as well
pub const ASSET: &str = "dark-scruple";
/// What each transaction of a swap pays
pub const FEE: Amount = dsw_core::wallet::SWAP_FEE;

const RELAYS: [&str; 3] = [
    "wss://relay.damus.io",
    "wss://nos.lol",
    "wss://relay.primal.net",
];

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Backend {
    /// A Lightning wallet on top of an Ark server
    Bark {
        is_mainnet: bool,
        server: &'static str,
        esplora: &'static str,
    },
    /// A server that pretends to be the Lightning network, for tests
    Fake { url: String },
}

#[derive(Clone, Debug)]
pub struct Config {
    /// Name of the market
    pub market: &'static str,
    pub relays: Vec<String>,
    pub backend: Backend,
    /// Blocks between the longest payment and the timeout
    pub payment_slack: u32,
    /// Blocks that the seller adds to the longest time that a payment can take
    pub funding_blocks: u32,
    /// Blocks that the escrow needs before the buyer pays
    pub confirmations: u32,
}

impl Config {
    /// `network` is that of dark scruple. The environment variables
    /// `DSW_NOSTR_RELAYS` and `DSW_FAKE_LIGHTNING` override what tests need.
    pub fn new(network: &str) -> anyhow::Result<Self> {
        let relays = |defaults: &[&str]| match std::env::var("DSW_NOSTR_RELAYS")
        {
            Ok(relays) => {
                relays.split_whitespace().map(str::to_owned).collect()
            }
            Err(_) => {
                defaults.iter().map(|relay| (*relay).to_owned()).collect()
            }
        };
        let config = |market, backend| Self {
            market,
            relays: relays(&RELAYS),
            backend,
            payment_slack: 120,
            funding_blocks: 180,
            confirmations: 6,
        };
        Ok(match network {
            "mainnet" => config(
                "mainnet",
                Backend::Bark {
                    is_mainnet: true,
                    server: "https://ark.second.tech",
                    esplora: "https://mempool.second.tech/api",
                },
            ),
            // Test coins on both sides
            "testnet" => config(
                "signet",
                Backend::Bark {
                    is_mainnet: false,
                    server: "https://ark.signet.2nd.dev",
                    esplora: "https://esplora.signet.2nd.dev",
                },
            ),
            "devnet" => Self {
                market: "devnet",
                relays: relays(&["ws://127.0.0.1:10547"]),
                backend: Backend::Fake {
                    url: std::env::var("DSW_FAKE_LIGHTNING")
                        .unwrap_or("http://127.0.0.1:8788".to_owned()),
                },
                payment_slack: 0,
                funding_blocks: 60,
                confirmations: 4,
            },
            _ => anyhow::bail!("There is no market on this network"),
        })
    }
}
