//! The Lightning wallet: bark, or a pretend one on devnet. Amounts are in sats.

use std::{path::Path, time::Duration};

use anyhow::Context as _;
use bark::{
    OpenWalletArgs, Wallet, WalletSeed,
    actions::lightning::{
        pay::LightningSendState,
        receive::{LightningReceiveState, Progress},
    },
    ark::{
        bitcoin::{Amount, Network},
        lightning::PaymentHash,
    },
    lightning_invoice::Bolt11Invoice,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{config::Backend, random_bytes};

pub type Hash = [u8; 32];

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
pub struct Balance {
    pub available: u64,
    pub pending: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ReceiveState {
    Waiting,
    /// Cannot be cancelled any more
    Claiming,
    Paid,
    Cancelled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SendState {
    /// Never tried, or failed for good
    Unknown,
    InProgress,
    /// With the preimage
    Paid(Hash),
}

/// What an invoice says
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
pub struct Invoice {
    #[serde(with = "const_hex")]
    pub hash: Hash,
    pub msats: Option<u64>,
    #[serde(rename = "expiresAt")]
    pub expires_at: u64,
}

pub enum Lightning {
    Bark(Wallet),
    Fake {
        agent: ureq::Agent,
        url: String,
        id: String,
    },
}

/// Longest time that a payment can take on devnet, in minutes
const FAKE_PAYMENT_MINUTES: u32 = 60;

fn sats(amount: Amount) -> u64 {
    amount.to_sat()
}

impl Lightning {
    /// The phrase is the same as for dark scruple, as in ../swap-market
    pub async fn open(
        backend: &Backend,
        dir: &Path,
        phrase: &str,
    ) -> anyhow::Result<Self> {
        match backend {
            Backend::Bark {
                is_mainnet,
                server,
                esplora,
            } => {
                let network = if *is_mainnet {
                    Network::Bitcoin
                } else {
                    Network::Signet
                };
                let phrase = phrase
                    .parse()
                    .map_err(|_| anyhow::anyhow!("invalid phrase"))?;
                let config = bark::Config {
                    server_address: (*server).to_owned(),
                    esplora_address: Some((*esplora).to_owned()),
                    ..bark::Config::network_default(network)
                };
                let wallet = Wallet::open(
                    network,
                    WalletSeed::new_from_mnemonic(network, &phrase),
                    config,
                    OpenWalletArgs {
                        datadir: Some(dir.join("bark")),
                        ..OpenWalletArgs::default()
                    },
                )
                .await?;
                Ok(Self::Bark(wallet))
            }
            Backend::Fake { url } => {
                let path = dir.join("fake-lightning");
                let id = match std::fs::read_to_string(&path) {
                    Ok(id) => id,
                    Err(_) => {
                        let id = const_hex::encode(random_bytes::<16>());
                        std::fs::write(&path, &id)?;
                        id
                    }
                };
                let agent = ureq::AgentBuilder::new()
                    .timeout(Duration::from_secs(10))
                    .build();
                Ok(Self::Fake {
                    agent,
                    url: url.clone(),
                    id,
                })
            }
        }
    }

    /// Ask the pretend Lightning network
    fn fake<T: DeserializeOwned>(
        &self,
        method: &str,
        mut params: Value,
    ) -> anyhow::Result<T> {
        let Self::Fake { agent, url, id } = self else {
            unreachable!("only called for this variant")
        };
        params["id"] = json!(id);
        let answer: Value = tokio::task::block_in_place(|| {
            anyhow::Ok(
                agent
                    .post(&format!("{url}/{method}"))
                    .send_string(&params.to_string())?
                    .into_json()?,
            )
        })?;
        if let Some(error) = answer["error"].as_str() {
            anyhow::bail!("{error}");
        }
        Ok(serde_json::from_value(answer)?)
    }

    /// Connections may be dead after the device slept
    pub fn wake(&self) {
        if let Self::Bark(wallet) = self
            && let Err(err) = wallet.wake_daemon()
        {
            tracing::warn!("lightning: {err:#}");
        }
    }

    pub async fn balance(&self) -> anyhow::Result<Balance> {
        match self {
            Self::Bark(wallet) => {
                let balance = wallet.balance().await?;
                Ok(Balance {
                    available: sats(balance.spendable),
                    pending: sats(balance.needs_refresh + balance.pending()),
                })
            }
            Self::Fake { .. } => self.fake("balance", json!({})),
        }
    }

    /// Receives sats from other Ark wallets
    pub async fn ark_address(&self) -> anyhow::Result<String> {
        match self {
            Self::Bark(wallet) => Ok(wallet.new_address().await?.to_string()),
            Self::Fake { id, .. } => Ok(format!("fake:{id}")),
        }
    }

    pub async fn create_invoice(
        &self,
        sats: u64,
        description: &str,
    ) -> anyhow::Result<String> {
        match self {
            Self::Bark(wallet) => {
                let description = Some(description.to_owned());
                let invoice = wallet
                    .bolt11_invoice(Amount::from_sat(sats), description, None)
                    .await?;
                Ok(invoice.to_string())
            }
            Self::Fake { .. } => {
                #[derive(Deserialize)]
                struct Created {
                    invoice: String,
                }
                let params =
                    json!({ "sats": sats, "description": description });
                Ok(self.fake::<Created>("invoice", params)?.invoice)
            }
        }
    }

    pub fn decode(&self, invoice: &str) -> anyhow::Result<Invoice> {
        match self {
            Self::Bark(_) => {
                let invoice: Bolt11Invoice = invoice
                    .parse()
                    .map_err(|err| anyhow::anyhow!("invalid invoice: {err}"))?;
                let expires_at = invoice
                    .expires_at()
                    .context("the invoice never expires")?
                    .as_secs();
                Ok(Invoice {
                    hash: PaymentHash::from(&invoice).into(),
                    msats: invoice.amount_milli_satoshis(),
                    expires_at,
                })
            }
            Self::Fake { .. } => {
                let data = invoice
                    .strip_prefix("lnfake")
                    .and_then(decode_base64)
                    .context("invalid invoice")?;
                Ok(serde_json::from_slice(&data)?)
            }
        }
    }

    pub async fn receive_state(
        &self,
        hash: &Hash,
    ) -> anyhow::Result<ReceiveState> {
        match self {
            Self::Bark(wallet) => {
                let hash = PaymentHash::from(*hash);
                match wallet.lightning_receive_state(hash).await {
                    Ok(LightningReceiveState::Settled(_)) => {
                        Ok(ReceiveState::Paid)
                    }
                    Ok(LightningReceiveState::InProgress(receive)) => {
                        Ok(match receive.progress {
                            Progress::AwaitingPayment => ReceiveState::Waiting,
                            _ => ReceiveState::Claiming,
                        })
                    }
                    // Bark forgets what was cancelled
                    Err(err)
                        if format!("{err:#}")
                            .contains("no pending lightning receive") =>
                    {
                        Ok(ReceiveState::Cancelled)
                    }
                    Err(err) => Err(err),
                }
            }
            Self::Fake { .. } => {
                #[derive(Deserialize)]
                struct Received {
                    state: ReceiveState,
                }
                let params = json!({ "hash": const_hex::encode(hash) });
                Ok(self.fake::<Received>("receive-state", params)?.state)
            }
        }
    }

    /// Take a payment that has arrived
    pub async fn claim(&self, hash: &Hash) -> anyhow::Result<()> {
        if let Self::Bark(wallet) = self {
            wallet
                .try_claim_lightning_receive(PaymentHash::from(*hash), false)
                .await?;
        }
        Ok(())
    }

    /// Once this succeeds, nobody can pay the invoice any more
    pub async fn cancel_receive(&self, hash: &Hash) -> anyhow::Result<()> {
        if self.receive_state(hash).await? == ReceiveState::Cancelled {
            return Ok(());
        }
        match self {
            Self::Bark(wallet) => {
                wallet
                    .cancel_lightning_receive(PaymentHash::from(*hash))
                    .await
            }
            Self::Fake { .. } => {
                let params = json!({ "hash": const_hex::encode(hash) });
                self.fake::<Value>("cancel", params).map(drop)
            }
        }
    }

    /// Start to pay. [`Self::send_state`] tells how it goes.
    pub async fn pay(&self, invoice: &str) -> anyhow::Result<()> {
        match self {
            Self::Bark(wallet) => wallet
                .pay_lightning_invoice(invoice, None, false)
                .await
                .map(drop),
            Self::Fake { .. } => self
                .fake::<Value>("pay", json!({ "invoice": invoice }))
                .map(drop),
        }
    }

    /// What a payment costs, with fees
    pub async fn cost(&self, sats: u64) -> anyhow::Result<u64> {
        match self {
            Self::Bark(wallet) => {
                let amount = Amount::from_sat(sats);
                let fee = wallet.estimate_lightning_send_fee(amount).await?;
                Ok(fee.gross_amount.to_sat())
            }
            Self::Fake { .. } => Ok(sats),
        }
    }

    pub async fn send_state(&self, hash: &Hash) -> anyhow::Result<SendState> {
        match self {
            Self::Bark(wallet) => {
                let hash = PaymentHash::from(*hash);
                Ok(match wallet.check_lightning_payment(hash, false).await? {
                    LightningSendState::Unknown => SendState::Unknown,
                    LightningSendState::InProgress(_) => SendState::InProgress,
                    LightningSendState::Paid(paid) => {
                        SendState::Paid(paid.preimage.into())
                    }
                })
            }
            Self::Fake { .. } => {
                #[derive(Deserialize, Serialize)]
                struct State {
                    r#type: String,
                    preimage: Option<String>,
                }
                let params = json!({ "hash": const_hex::encode(hash) });
                let state: State = self.fake("send-state", params)?;
                match (state.r#type.as_str(), state.preimage) {
                    ("unknown", _) => Ok(SendState::Unknown),
                    ("inProgress", _) => Ok(SendState::InProgress),
                    ("paid", Some(preimage)) => Ok(SendState::Paid(
                        const_hex::decode_to_array(preimage)?,
                    )),
                    _ => anyhow::bail!("unexpected payment state"),
                }
            }
        }
    }

    /// The longest that a payment can stay in flight, in minutes
    pub async fn max_payment_minutes(&self) -> anyhow::Result<u32> {
        match self {
            Self::Bark(wallet) => {
                let info = wallet
                    .ark_info()
                    .await?
                    .context("The Ark server is unreachable")?;
                // Bitcoin blocks may take longer than usual
                let blocks = u32::from(u16::from(info.htlc_send_expiry_delta));
                Ok(blocks * 15 + 6 * 60)
            }
            Self::Fake { .. } => Ok(FAKE_PAYMENT_MINUTES),
        }
    }

    /// Pay an invoice, a Lightning or Ark address, or a bitcoin address
    pub async fn send_to(
        &self,
        payment: &str,
        sats: Option<u64>,
    ) -> anyhow::Result<()> {
        let Self::Bark(wallet) = self else {
            anyhow::ensure!(
                payment.starts_with("lnfake"),
                "Only invoices can be paid on devnet"
            );
            return self.pay(payment).await;
        };
        let request = wallet.parse_payment_request(payment).await?;
        let method = &request
            .default_option()
            .context("This cannot be paid")?
            .method;
        let amount = sats.map(Amount::from_sat).or(request.amount);
        wallet
            .send_payment(method, amount, None::<&str>, false)
            .await?;
        Ok(())
    }
}

/// Only for invoices of the pretend Lightning network
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut bits = 0u32;
    let mut count = 0;
    for char in text.trim_end_matches('=').bytes() {
        let value = match char {
            b'A'..=b'Z' => char - b'A',
            b'a'..=b'z' => char - b'a' + 26,
            b'0'..=b'9' => char - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = bits << 6 | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            bytes.push((bits >> count) as u8);
        }
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use dsw_core::engine::unix_time;

    use super::*;

    /// Uses the public servers for signet, and creates a wallet that is empty
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs the internet"]
    async fn bark_on_signet() {
        let _already_chosen =
            rustls::crypto::ring::default_provider().install_default();
        let config = crate::config::Config::new("testnet").unwrap();
        let dir = temp_dir::TempDir::new().unwrap();
        let phrase = dsw_core::keys::generate_phrase();
        let open = || Lightning::open(&config.backend, dir.path(), &phrase);
        let lightning = open().await.unwrap();
        assert_eq!(lightning.balance().await.unwrap(), Balance::default());
        let address = lightning.ark_address().await.unwrap();
        assert!(address.starts_with("tark1"), "{address}");
        let text = lightning.create_invoice(5_000, "test").await.unwrap();
        let invoice = lightning.decode(&text).unwrap();
        assert_eq!(invoice.msats, Some(5_000_000));
        assert!(invoice.expires_at > unix_time() + 60);
        let state = lightning.receive_state(&invoice.hash).await.unwrap();
        assert_eq!(state, ReceiveState::Waiting);
        assert_eq!(
            lightning.send_state(&invoice.hash).await.unwrap(),
            SendState::Unknown
        );
        let minutes = lightning.max_payment_minutes().await.unwrap();
        assert!((60..20_000).contains(&minutes), "{minutes}");
        // Without a payment, nothing is due for longer
        lightning.cancel_receive(&invoice.hash).await.unwrap();
        let state = lightning.receive_state(&invoice.hash).await.unwrap();
        assert_eq!(state, ReceiveState::Cancelled);
        drop(lightning);
        // The wallet is still there afterwards
        let lightning = open().await.unwrap();
        assert_eq!(lightning.balance().await.unwrap(), Balance::default());
    }

    #[test]
    fn base64() {
        let decode = |text| super::decode_base64(text).unwrap();
        assert_eq!(decode("eyJhIjoxfQ=="), br#"{"a":1}"#);
        assert_eq!(decode("aGk/"), b"hi?");
        assert!(super::decode_base64("a b").is_none());
    }
}
