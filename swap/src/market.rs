//! Offers, as nostr events. An offer is only valid for as long as its maker
//! keeps renewing it, since the maker's wallet must be open to swap.

use std::{cmp::Reverse, collections::HashMap};

use nostr_sdk::prelude::*;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use dsw_core::engine::unix_time;

use crate::config::ASSET;

/// Replaceable, so everyone has at most one
const OFFER_KIND: u16 = 18421;
/// Seconds
const LIFETIME: u64 = 10 * 60;
/// Name of sats on Lightning
const LIGHTNING: &str = "bitcoin/ln";

/// What the maker does with dark scruple coins
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Sell,
    Buy,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Offer {
    /// Identifies it, as everyone has at most one
    pub pubkey: String,
    pub side: Side,
    /// What the buyer receives
    pub grains: u64,
    /// What the seller receives
    pub sats: u64,
    /// Id of the maker's iroh node
    pub node: String,
    pub relay: Option<String>,
}

/// What one side of a swap receives
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Leg {
    pub asset: String,
    pub amount: u64,
}

impl Offer {
    /// What the maker sends
    pub fn send(&self) -> Leg {
        self.leg(self.side == Side::Sell)
    }

    /// What the maker receives
    pub fn receive(&self) -> Leg {
        self.leg(self.side == Side::Buy)
    }

    fn leg(&self, is_coins: bool) -> Leg {
        let (asset, amount) = if is_coins {
            (ASSET, self.grains)
        } else {
            (LIGHTNING, self.sats)
        };
        Leg {
            asset: asset.to_owned(),
            amount,
        }
    }

    /// Sats per coin
    pub fn price(&self) -> f64 {
        self.sats as f64 / (self.grains as f64 / 1e8)
    }
}

pub struct Market {
    client: Client,
    keys: Keys,
    network: &'static str,
    /// The newest event of each pubkey
    events: Mutex<HashMap<PublicKey, Event>>,
    last_published: Mutex<u64>,
}

fn is_hex(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// JavaScript cannot count any further
const MAX_NUMBER: u64 = (1 << 53) - 1;

pub fn is_relay(url: &str) -> bool {
    url.starts_with("https://")
}

/// What the maker sends and receives, each as a name and an amount. An event
/// without that closes the offer.
pub fn parse(event: &Event, now: u64) -> Option<Offer> {
    let tag = |name| {
        event
            .tags
            .iter()
            .map(|tag| tag.as_slice())
            .find(|tag| tag.first().is_some_and(|first| first == name))
    };
    let number = |text: &str| {
        text.starts_with(|first| matches!(first, '1'..='9'))
            .then(|| text.parse().ok())
            .flatten()
            .filter(|number| (1..=MAX_NUMBER).contains(number))
    };
    let amount = |name| match tag(name)? {
        [_, asset, amount, ..] => Some((asset.as_str(), number(amount)?)),
        _ => None,
    };
    if number(tag("expiration")?.get(1)?)? <= now {
        return None;
    }
    // Other coins are swapped there as well
    let (side, grains, sats) = match (amount("send")?, amount("receive")?) {
        ((ASSET, grains), (LIGHTNING, sats)) => (Side::Sell, grains, sats),
        ((LIGHTNING, sats), (ASSET, grains)) => (Side::Buy, grains, sats),
        _ => return None,
    };
    let iroh = tag("iroh")?;
    let offer = Offer {
        pubkey: event.pubkey.to_hex(),
        side,
        grains,
        sats,
        node: iroh.get(1)?.clone(),
        relay: iroh.get(2).filter(|relay| !relay.is_empty()).cloned(),
    };
    let is_valid =
        is_hex(&offer.node) && offer.relay.as_deref().is_none_or(is_relay);
    is_valid.then_some(offer)
}

/// `None` closes the offer that was published before
fn build(
    keys: &Keys,
    network: &str,
    offer: Option<&Offer>,
    time: u64,
) -> anyhow::Result<Event> {
    let mut tags = vec![
        Tag::custom("n", [network]),
        Tag::custom("expiration", [(time + LIFETIME).to_string()]),
    ];
    if let Some(offer) = offer {
        for (name, leg) in
            [("send", offer.send()), ("receive", offer.receive())]
        {
            tags.push(Tag::custom(name, [leg.asset, leg.amount.to_string()]));
        }
        let node = [Some(&offer.node), offer.relay.as_ref()];
        tags.push(Tag::custom("iroh", node.into_iter().flatten().cloned()));
    }
    Ok(EventBuilder::new(Kind::from(OFFER_KIND), "")
        .tags(tags)
        .custom_created_at(Timestamp::from(time))
        .finalize(keys)?)
}

impl Market {
    /// The key is only used here. It says nothing about the wallets.
    pub async fn open(
        relays: &[String],
        network: &'static str,
        secret_key: &[u8; 32],
    ) -> anyhow::Result<Self> {
        let keys = Keys::new(SecretKey::from_slice(secret_key)?);
        let client = Client::new();
        for relay in relays {
            client.add_relay(relay.as_str()).await?;
        }
        client.connect().await;
        Ok(Self {
            client,
            keys,
            network,
            events: Mutex::default(),
            last_published: Mutex::new(0),
        })
    }

    /// Identifies our offer
    pub fn pubkey(&self) -> String {
        self.keys.public_key().to_hex()
    }

    /// Collect offers, for as long as it is polled
    pub async fn follow(&self, on_change: impl Fn()) -> anyhow::Result<()> {
        let mut notifications = self.client.notifications();
        let filter = Filter::new()
            .kind(Kind::from(OFFER_KIND))
            .custom_tag(SingleLetterTag::from_char('n')?, self.network)
            .since(Timestamp::from(unix_time().saturating_sub(LIFETIME)));
        self.client.subscribe(filter).await?;
        while let Some(notification) = notifications.next().await {
            if let ClientNotification::Event { event, .. } = notification
                && self.add(*event)
            {
                on_change();
            }
        }
        anyhow::bail!("the connection to the relays was closed")
    }

    fn add(&self, event: Event) -> bool {
        // Relays do not have to send what was asked for
        let is_ours = event.kind == Kind::from(OFFER_KIND)
            && event.tags.iter().any(|tag| {
                tag.kind() == "n" && tag.content() == Some(self.network)
            });
        let mut events = self.events.lock();
        let is_new = events.get(&event.pubkey).is_none_or(|known| {
            (known.created_at, Reverse(known.id))
                < (event.created_at, Reverse(event.id))
        });
        if is_ours && is_new {
            // Forget who is gone
            let oldest = unix_time().saturating_sub(2 * LIFETIME);
            events.retain(|_, event| event.created_at.as_secs() > oldest);
            events.insert(event.pubkey, event);
        }
        is_ours && is_new
    }

    /// Offers of others, those that sell first, and the best ones first
    pub fn offers(&self) -> Vec<Offer> {
        let own = self.keys.public_key();
        let now = unix_time();
        let mut offers: Vec<_> = self
            .events
            .lock()
            .values()
            .filter(|event| event.pubkey != own)
            .filter_map(|event| parse(event, now))
            .collect();
        offers.sort_by(|a, b| {
            let by_price = a.price().total_cmp(&b.price());
            match (a.side, b.side) {
                (Side::Sell, Side::Buy) => std::cmp::Ordering::Less,
                (Side::Buy, Side::Sell) => std::cmp::Ordering::Greater,
                (Side::Sell, Side::Sell) => by_price,
                (Side::Buy, Side::Buy) => by_price.reverse(),
            }
            .then_with(|| a.pubkey.cmp(&b.pubkey))
        });
        offers
    }

    /// Replaces our offer. `None` closes it.
    pub async fn publish(&self, offer: Option<&Offer>) -> anyhow::Result<()> {
        let time = {
            // Relays only replace an event by a later one
            let mut last = self.last_published.lock();
            *last = unix_time().max(*last + 1);
            *last
        };
        let event = build(&self.keys, self.network, offer, time)?;
        let output = self.client.send_event(&event).await?;
        anyhow::ensure!(
            !output.success.is_empty(),
            "No relay accepted the offer"
        );
        Ok(())
    }

    pub async fn close(&self) {
        self.client.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_survive_the_round_trip() {
        let keys = Keys::generate();
        let mut offer = Offer {
            pubkey: keys.public_key().to_hex(),
            side: Side::Sell,
            grains: 50_000_000,
            sats: 10_000,
            node: "ab".repeat(32),
            relay: Some("https://relay.example./".to_owned()),
        };
        let event = build(&keys, "devnet", Some(&offer), 1_000).unwrap();
        assert_eq!(parse(&event, 1_000), Some(offer.clone()));
        assert_eq!(offer.price(), 20_000.0);
        let tags: Vec<_> = event
            .tags
            .iter()
            .map(|tag| tag.as_slice().to_vec())
            .collect();
        assert!(tags.contains(&vec![
            "send".to_owned(),
            "dark-scruple".to_owned(),
            "50000000".to_owned(),
        ]));
        assert!(tags.contains(&vec![
            "receive".to_owned(),
            "bitcoin/ln".to_owned(),
            "10000".to_owned(),
        ]));
        offer.side = Side::Buy;
        let event = build(&keys, "devnet", Some(&offer), 1_000).unwrap();
        assert_eq!(parse(&event, 1_000), Some(offer.clone()));
        // Expired, or taken
        assert_eq!(parse(&event, 1_600), None);
        let event = build(&keys, "devnet", None, 1_000).unwrap();
        assert_eq!(parse(&event, 1_000), None);
        offer.relay = Some("http://relay.example".to_owned());
        let event = build(&keys, "devnet", Some(&offer), 1_000).unwrap();
        assert_eq!(parse(&event, 1_000), None);
        offer.relay = None;
        offer.sats = MAX_NUMBER + 1;
        let event = build(&keys, "devnet", Some(&offer), 1_000).unwrap();
        assert_eq!(parse(&event, 1_000), None);
    }
}
