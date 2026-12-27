//! The swap protocol, as in SPEC.md of ../swap-market. The seller has dark
//! scruple coins, the buyer pays over Lightning.
//!
//! Negotiation, over one connection that the taker opens:
//!
//! ```text
//! taker  -> maker   take      which offer, and the first round of the keys
//! maker  -> taker   accept
//! both              dkg2      now both have a share of the escrow key
//! seller -> buyer   terms     invoice, escrow note, timeout, refund to co-sign
//! buyer  -> seller  signed    the refund's co-signature, and claim to co-sign
//! seller -> buyer   claim     the claim's co-signature
//! buyer  -> seller  ready     only now does the seller fund the escrow
//! ```
//!
//! After that nobody needs the peer. Each step is stored before acting on it,
//! and [`Inner::advance`] picks up from there after a restart.
//!
//! Rules that keep the coins safe:
//! - the seller funds only when holding a valid refund
//! - the buyer pays only when holding a valid claim, if the escrow is
//!   confirmed, and if even the slowest payment settles before the timeout
//! - the buyer co-signs an early release only if it did not pay, and then never
//!   pays

use std::{sync::Arc, time::Duration};

use anyhow::{Context as _, ensure};
use dark_scruple_types::{
    Amount,
    orchard::{FullViewingKey, Note},
};
use dsw_core::{
    client::Error as SubmitError,
    engine::unix_time,
    wallet::{EscrowNote, MAX_REORG},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    config::FEE,
    escrow::{self, Condition, SignRequest, Spend},
    frost::{CoSignature, Dkg},
    lightning::{ReceiveState, SendState},
    market::{Leg, Offer, Side, is_relay},
    net::{Channel, TIMEOUT},
    random_bytes,
    service::Inner,
    store::{Agreed, Role, Status, Submitted, Swap, is_id},
};

const MAX_PAY_ATTEMPTS: u32 = 5;

/// Errors of the escrow and its keys are strings
pub(crate) fn checked<T>(result: crate::Result<T>) -> anyhow::Result<T> {
    result.map_err(anyhow::Error::msg)
}

#[derive(Deserialize)]
struct KeyRound {
    #[serde(with = "const_hex")]
    dkg: Vec<u8>,
}

/// The first round of the keys of each escrow
#[derive(Clone, Deserialize, Serialize)]
struct Setup {
    #[serde(rename = "dark-scruple", with = "crate::hex")]
    dark_scruple: Vec<u8>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "t", rename = "take")]
pub(crate) struct Take {
    offer: String,
    send: Leg,
    receive: Leg,
    /// Of the taker, who has no offer that tells it
    #[serde(skip_serializing_if = "Option::is_none")]
    relay: Option<String>,
    setup: Setup,
}

impl Take {
    pub fn is_for(&self, offer: &Offer) -> bool {
        self.offer == offer.pubkey
            && self.send == offer.send()
            && self.receive == offer.receive()
    }
}

#[derive(Deserialize)]
struct Accept {
    id: String,
    setup: Setup,
}

#[derive(Deserialize)]
struct Terms {
    #[serde(with = "const_hex")]
    half: [u8; 64],
    note: Note,
    invoice: String,
    timeout: u32,
    refund: SignRequest,
}

#[derive(Deserialize)]
struct Signed {
    refund: CoSignature,
    claim: SignRequest,
}

#[derive(Deserialize)]
struct Claim {
    claim: CoSignature,
}

#[derive(Deserialize)]
struct Ready {}

#[derive(Deserialize)]
struct Released {
    reply: CoSignature,
}

#[derive(Deserialize)]
pub(crate) struct Release {
    id: String,
    request: SignRequest,
}

/// Run something that takes a while, or waits for the node
fn blocking<T>(work: impl FnOnce() -> T) -> T {
    tokio::task::block_in_place(work)
}

impl Inner {
    /// Agree on a swap with whoever is at the other end. `take` is the message
    /// that opened the channel, if the offer is ours.
    pub(crate) async fn negotiate(
        &self,
        offer: &Offer,
        channel: &mut Channel,
        take: Option<&Take>,
    ) -> anyhow::Result<Arc<Swap>> {
        let is_maker = take.is_some();
        let role = if (offer.side == Side::Sell) == is_maker {
            Role::Seller
        } else {
            Role::Buyer
        };
        self.height()?;

        self.step("Generating the escrow key");
        let (mut dkg, round1) = checked(Dkg::new(role))?;
        let setup = Setup {
            dark_scruple: round1,
        };
        let (id, peer_setup, relay) = match take {
            Some(take) => {
                ensure!(
                    take.relay.as_deref().is_none_or(is_relay),
                    "invalid relay"
                );
                let id = const_hex::encode(random_bytes::<32>());
                let accept = json!({ "t": "accept", "id": id, "setup": setup });
                channel.send(&accept).await?;
                (id, take.setup.clone(), take.relay.clone())
            }
            None => {
                let take = Take {
                    offer: offer.pubkey.clone(),
                    send: offer.send(),
                    receive: offer.receive(),
                    relay: self.node()?.relay(),
                    setup,
                };
                channel.send(&serde_json::to_value(take)?).await?;
                let accept: Accept = channel.recv("accept", TIMEOUT).await?;
                ensure!(
                    is_id(&accept.id) && self.store.get(&accept.id).is_none(),
                    "invalid swap id"
                );
                (accept.id, accept.setup, offer.relay.clone())
            }
        };
        let round2 =
            const_hex::encode(checked(dkg.round2(&peer_setup.dark_scruple))?);
        channel.send(&json!({ "t": "dkg2", "dkg": round2 })).await?;
        let round2: KeyRound = channel.recv("dkg2", TIMEOUT).await?;
        let share = checked(dkg.finish(&round2.dkg))?;

        let agreed = Agreed {
            id,
            role,
            grains: offer.grains,
            sats: offer.sats,
            peer: channel.peer(),
            relay,
            share,
        };
        match role {
            Role::Seller => self.sell(agreed, channel).await,
            Role::Buyer => self.buy(agreed, channel).await,
        }
    }

    /// How long before the timeout the buyer has to pay
    async fn payment_blocks(&self) -> anyhow::Result<u32> {
        let minutes = self.lightning()?.max_payment_minutes().await?;
        Ok(minutes + self.config()?.payment_slack)
    }

    /// Something that spends the escrow to us. The seed has to stay secret.
    fn new_spend(
        &self,
        fvk: &FullViewingKey,
        note: Note,
        condition: Condition,
    ) -> anyhow::Result<Spend> {
        Ok(Spend {
            seed: random_bytes(),
            fvk: fvk.to_bytes(),
            note,
            payee: self.engine.swap_address()?,
            fee: FEE.to_grains(),
            condition,
        })
    }

    async fn sell(
        &self,
        agreed: Agreed,
        channel: &mut Channel,
    ) -> anyhow::Result<Arc<Swap>> {
        // The escrow also covers the fee of whatever spends it
        let value = Amount::from_grains(agreed.grains)
            .checked_add(FEE)
            .context("amount overflow")?;
        self.check_coins(agreed.grains)?;
        let half = escrow::new_viewing_half();
        let fvk = checked(escrow::viewing_key(&agreed.share, &half))?;

        self.step("Creating the invoice");
        let lightning = self.lightning()?;
        let description = format!("swap {}", &agreed.id[..8]);
        let invoice =
            lightning.create_invoice(agreed.sats, &description).await?;
        let hash = lightning.decode(&invoice)?.hash;
        self.engine.watch_escrow(&fvk)?;
        let mut held = None;
        let result = self
            .sell_with(agreed, channel, &half, &fvk, value, &invoice, &mut held)
            .await;
        if result.is_err() {
            // Nothing was sent, so nothing is lost
            if let Some(txid) = held
                && let Err(err) = self.engine.release(&txid)
            {
                tracing::error!("releasing {txid}: {err:#}");
            }
            if let Err(err) = lightning.cancel_receive(&hash).await {
                tracing::warn!("cancelling the invoice: {err:#}");
            }
            self.engine.forget_escrow(&fvk)?;
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn sell_with(
        &self,
        agreed: Agreed,
        channel: &mut Channel,
        half: &[u8; 64],
        fvk: &FullViewingKey,
        value: Amount,
        invoice: &str,
        held: &mut Option<dark_scruple_types::Txid>,
    ) -> anyhow::Result<Arc<Swap>> {
        let lightning = self.lightning()?;
        self.step("Preparing the escrow");
        let funding = blocking(|| self.engine.fund_escrow(fvk, value))?;
        let txid = funding.transaction.txid();
        *held = Some(txid);
        let decoded = lightning.decode(invoice)?;
        let timeout = self.height()?
            + self.payment_blocks().await?
            + self.config()?.funding_blocks;

        self.step("Signing");
        let spend =
            self.new_spend(fvk, funding.note, Condition::Refund(timeout))?;
        let (signing, request) = checked(spend.request(&agreed.share))?;
        channel
            .send(&json!({
                "t": "terms",
                "half": const_hex::encode(half),
                "note": funding.note,
                "invoice": invoice,
                "timeout": timeout,
                "refund": request,
            }))
            .await?;
        let signed: Signed =
            channel.recv("signed", Duration::from_secs(180)).await?;
        // Fails if the signature is invalid
        let signature =
            checked(spend.sign(&agreed.share, signing, &signed.refund))?;
        let claim = checked(escrow::cosign(
            &agreed.share,
            &signed.claim,
            &Condition::Claim(decoded.hash),
        ))?;
        channel
            .send(&json!({ "t": "claim", "claim": claim }))
            .await?;
        let Ready {} = channel.recv("ready", TIMEOUT).await?;
        self.store.put(agreed.sign(
            Status::Funding,
            fvk,
            funding.note,
            invoice.to_owned(),
            decoded.hash,
            decoded.expires_at,
            timeout,
            spend,
            signature,
            Some(Submitted {
                txid,
                transaction: funding.transaction,
                height: None,
            }),
        ))
    }

    async fn buy(
        &self,
        agreed: Agreed,
        channel: &mut Channel,
    ) -> anyhow::Result<Arc<Swap>> {
        self.check_sats(agreed.sats).await?;
        self.step("Waiting for the seller to prepare the escrow");
        let terms: Terms =
            channel.recv("terms", Duration::from_secs(300)).await?;
        let fvk = checked(escrow::viewing_key(&agreed.share, &terms.half))?;
        ensure!(
            terms.note.recipient() == escrow::address(&fvk),
            "the note does not belong to the escrow"
        );
        let value = Amount::from_grains(agreed.grains).checked_add(FEE);
        ensure!(
            Some(terms.note.value()) == value,
            "the escrow has the wrong amount"
        );
        let lightning = self.lightning()?;
        let invoice = lightning.decode(&terms.invoice)?;
        ensure!(
            invoice.msats.is_some()
                && invoice.msats == agreed.sats.checked_mul(1000),
            "the invoice has the wrong amount"
        );
        ensure!(
            self.store
                .swaps()
                .iter()
                .all(|swap| swap.hash != invoice.hash),
            "the invoice was used already"
        );
        let left = terms.timeout.saturating_sub(self.height()?);
        let needed =
            self.payment_blocks().await? + self.config()?.confirmations;
        ensure!(left > needed, "the timeout is too early");

        self.step("Signing");
        self.engine.watch_escrow(&fvk)?;
        let result = self.buy_with(agreed, channel, &fvk, terms, invoice).await;
        if result.is_err() {
            self.engine.forget_escrow(&fvk)?;
        }
        let swap = result?;
        // Without it, the seller does not fund, and this expires
        if let Err(err) = channel.send(&json!({ "t": "ready" })).await {
            tracing::warn!("telling the seller: {err:#}");
        }
        Ok(swap)
    }

    async fn buy_with(
        &self,
        agreed: Agreed,
        channel: &mut Channel,
        fvk: &FullViewingKey,
        terms: Terms,
        invoice: crate::lightning::Invoice,
    ) -> anyhow::Result<Arc<Swap>> {
        let spend =
            self.new_spend(fvk, terms.note, Condition::Claim(invoice.hash))?;
        let (signing, request) = checked(spend.request(&agreed.share))?;
        let refund = checked(escrow::cosign(
            &agreed.share,
            &terms.refund,
            &Condition::Refund(terms.timeout),
        ))?;
        channel
            .send(&json!({ "t": "signed", "refund": refund, "claim": request }))
            .await?;
        let reply: Claim =
            channel.recv("claim", Duration::from_secs(120)).await?;
        // Fails if the signature is invalid
        let signature =
            checked(spend.sign(&agreed.share, signing, &reply.claim))?;
        self.store.put(agreed.sign(
            Status::Waiting,
            fvk,
            terms.note,
            terms.invoice,
            invoice.hash,
            invoice.expires_at,
            terms.timeout,
            spend,
            signature,
            None,
        ))
    }

    /// Store a change
    fn update(
        &self,
        id: &str,
        change: impl FnOnce(&mut Swap),
    ) -> anyhow::Result<Arc<Swap>> {
        let swap = self.store.get(id).context("unknown swap")?;
        let mut swap = Swap::clone(&swap);
        change(&mut swap);
        swap.closed = if swap.status.is_final() {
            swap.closed.or_else(|| self.engine.snapshot().height)
        } else {
            None
        };
        let swap = self.store.put(swap)?;
        self.publish();
        Ok(swap)
    }

    fn set_status(
        &self,
        swap: &Swap,
        status: Status,
    ) -> anyhow::Result<Arc<Swap>> {
        tracing::info!("swap {}: {status:?}", &swap.id[..8]);
        self.update(&swap.id, |swap| swap.status = status)
    }

    /// Do whatever can be done for a swap now
    pub(crate) async fn advance(&self, id: &str) {
        let Some(_busy) = self.lock_swap(id) else {
            return;
        };
        // Deadlines are checked against the height
        let (Some(swap), Ok(height)) = (self.store.get(id), self.height())
        else {
            return;
        };
        if swap.status.is_final() && swap.status != Status::Aborted {
            return self.forget_later(&swap, height);
        }
        let result = match swap.role {
            Role::Seller => self.advance_seller(swap.clone(), height).await,
            Role::Buyer => self.advance_buyer(swap.clone(), height).await,
        };
        let error = result.err().map(|err| format!("{err:#}"));
        if let Some(error) = &error {
            tracing::warn!("swap {}: {error}", &swap.id[..8]);
        }
        if error != self.store.get(id).and_then(|swap| swap.error.clone())
            && let Err(err) = self.update(id, |swap| swap.error = error)
        {
            tracing::error!("cannot store a swap: {err:#}");
        }
    }

    /// Stop looking for an escrow, once no reorg can change it any more
    fn forget_later(&self, swap: &Swap, height: u32) {
        let is_old = swap
            .closed
            .is_some_and(|closed| closed.saturating_add(MAX_REORG) < height);
        if is_old
            && let Ok(fvk) = swap.viewing_key()
            && let Err(err) = self.engine.forget_escrow(&fvk)
        {
            tracing::warn!("forgetting an escrow: {err:#}");
        }
    }

    fn escrow(&self, swap: &Swap) -> anyhow::Result<Option<EscrowNote>> {
        let fvk = swap.viewing_key()?;
        let nullifier = swap.note.nullifier(&fvk);
        Ok(self
            .engine
            .escrow_notes(&fvk)?
            .into_iter()
            .find(|note| note.nullifier == nullifier))
    }

    /// Send the transaction that funds the escrow, once at every height
    fn fund(&self, swap: &Swap, height: u32) -> anyhow::Result<()> {
        let funding = swap.funding.as_ref().context("no funding")?;
        if funding.height == Some(height) {
            return Ok(());
        }
        blocking(|| self.engine.submit_for_swap(&funding.transaction))
            .context("Cannot fund the escrow")?;
        self.update(&swap.id, |swap| {
            if let Some(funding) = &mut swap.funding {
                funding.height = Some(height);
            }
        })?;
        Ok(())
    }

    /// Send the transaction that spends the escrow to us, until it is mined.
    /// Returns whether it is.
    async fn spend_escrow(
        &self,
        swap: Arc<Swap>,
        note: &EscrowNote,
        height: u32,
    ) -> anyhow::Result<bool> {
        if let Some((_, txid)) = note.spent {
            ensure!(
                swap.last.as_ref().is_some_and(|last| last.txid == txid),
                "The escrow was spent by the peer"
            );
            return Ok(true);
        }
        if let Some(last) = &swap.last {
            // The mempool may have dropped it
            if last.height == Some(height) {
                return Ok(false);
            }
            let result =
                blocking(|| self.engine.submit_for_swap(&last.transaction));
            match result {
                Ok(()) => {
                    self.update(&swap.id, |swap| {
                        if let Some(last) = &mut swap.last {
                            last.height = Some(height);
                        }
                    })?;
                    return Ok(false);
                }
                // A reorg can make it invalid. Then create it again.
                Err(SubmitError::Rejected(reason)) => {
                    tracing::warn!("creating the spend again: {reason}");
                }
                Err(err) => return Err(err.into()),
            }
        }
        let nullifier = note.nullifier;
        let preimage = swap
            .preimage
            .as_ref()
            .map(const_hex::decode_to_array)
            .transpose()?;
        let transaction = blocking(|| {
            let (anchor, path) = self.engine.escrow_witness(&nullifier)?;
            checked(swap.spend.finish(swap.signature, anchor, path, preimage))
        })?;
        let last = Submitted {
            txid: transaction.txid(),
            transaction: transaction.clone(),
            height: Some(height),
        };
        self.update(&swap.id, |swap| swap.last = Some(last))?;
        blocking(|| self.engine.submit_for_swap(&transaction))?;
        Ok(false)
    }

    async fn advance_seller(
        &self,
        mut swap: Arc<Swap>,
        height: u32,
    ) -> anyhow::Result<()> {
        let note = self.escrow(&swap)?;
        let lightning = self.lightning()?;
        let is_late = height + 1 >= swap.timeout;
        if swap.status == Status::Aborted {
            // It was funded after all
            if note.is_some_and(|note| note.spent.is_none()) {
                swap = self.set_status(&swap, Status::Refunding)?;
            } else {
                self.forget_later(&swap, height);
            }
        }
        if swap.status == Status::Funding {
            if note.is_some() {
                swap = self.set_status(&swap, Status::Funded)?;
            } else if is_late {
                lightning.cancel_receive(&swap.hash).await?;
                self.set_status(&swap, Status::Aborted)?;
                if let Some(funding) = &swap.funding {
                    self.engine.release(&funding.txid)?;
                }
                return Ok(());
            } else {
                return self.fund(&swap, height);
            }
        }
        if swap.status == Status::Funded {
            match lightning.receive_state(&swap.hash).await? {
                ReceiveState::Paid => {
                    self.set_status(&swap, Status::Paid)?;
                    return Ok(());
                }
                ReceiveState::Claiming => {
                    return lightning.claim(&swap.hash).await;
                }
                ReceiveState::Waiting | ReceiveState::Cancelled => (),
            }
            let Some(note) = &note else {
                // A reorg took the funding back
                return self.fund(&swap, height);
            };
            if note.spent.is_some() || !is_late {
                return Ok(());
            }
            // From here on, nobody must be able to pay
            lightning.cancel_receive(&swap.hash).await?;
            swap = self.set_status(&swap, Status::Refunding)?;
        }
        if swap.status == Status::Refunding
            && let Some(note) = &note
            && self.spend_escrow(swap.clone(), note, height).await?
        {
            self.set_status(&swap, Status::Refunded)?;
        }
        Ok(())
    }

    async fn advance_buyer(
        &self,
        mut swap: Arc<Swap>,
        height: u32,
    ) -> anyhow::Result<()> {
        let note = self.escrow(&swap)?;
        let lightning = self.lightning()?;
        let left = swap.timeout.saturating_sub(height);
        let is_spent = note.is_some_and(|note| note.spent.is_some());
        let confirmations =
            note.map_or(0, |note| (height + 1).saturating_sub(note.height));
        let is_confirmed = confirmations >= self.config()?.confirmations;
        if swap.status == Status::Waiting {
            let is_late = left <= self.payment_blocks().await?
                || unix_time() + 60 > swap.expires_at;
            if is_late || is_spent {
                self.set_status(&swap, Status::Expired)?;
                return Ok(());
            }
            if !is_confirmed {
                return Ok(());
            }
            swap = self.set_status(&swap, Status::Paying)?;
        }
        if swap.status == Status::Paying {
            let mut state = lightning.send_state(&swap.hash).await?;
            if state == SendState::Unknown {
                // Not paid yet, or it failed
                let is_late = left <= self.payment_blocks().await?
                    || unix_time() > swap.expires_at;
                if is_late || is_spent || swap.attempts >= MAX_PAY_ATTEMPTS {
                    self.set_status(&swap, Status::Failed)?;
                    return Ok(());
                }
                if !is_confirmed {
                    return Ok(());
                }
                swap = self.update(&swap.id, |swap| swap.attempts += 1)?;
                lightning
                    .pay(&swap.invoice)
                    .await
                    .context("Cannot pay the invoice")?;
                state = lightning.send_state(&swap.hash).await?;
            }
            let SendState::Paid(preimage) = state else {
                return Ok(());
            };
            swap = self.update(&swap.id, |swap| {
                swap.status = Status::Claiming;
                swap.preimage = Some(const_hex::encode(preimage));
            })?;
        }
        if swap.status == Status::Claiming {
            let note = note.context("A reorg removed the escrow")?;
            if self.spend_escrow(swap.clone(), &note, height).await? {
                self.set_status(&swap, Status::Done)?;
            }
        }
        Ok(())
    }

    /// Seller: ask the buyer to give the escrow back before the timeout
    pub(crate) async fn request_release(&self, id: &str) -> anyhow::Result<()> {
        let _busy = self.lock_swap(id).context("Try again in a moment")?;
        let swap = self.store.get(id).context("unknown swap")?;
        ensure!(
            swap.role == Role::Seller && swap.status == Status::Funded,
            "It cannot be cancelled now"
        );
        let mut channel = self
            .node()?
            .connect(&swap.peer, swap.relay.as_deref())
            .await?;
        let result = self.release_with(&swap, &mut channel).await;
        channel.close_after(Duration::ZERO);
        result
    }

    async fn release_with(
        &self,
        swap: &Swap,
        channel: &mut Channel,
    ) -> anyhow::Result<()> {
        let fvk = swap.viewing_key()?;
        let spend = self.new_spend(&fvk, swap.note, Condition::Release)?;
        let (signing, request) = checked(spend.request(&swap.share))?;
        channel
            .send(&json!({ "t": "release", "id": swap.id, "request": request }))
            .await?;
        let answer: Released = channel.recv("released", TIMEOUT).await?;
        let signature =
            checked(spend.sign(&swap.share, signing, &answer.reply))?;
        self.lightning()?.cancel_receive(&swap.hash).await?;
        self.update(&swap.id, |swap| {
            swap.status = Status::Refunding;
            swap.spend = spend;
            swap.signature = signature;
        })?;
        Ok(())
    }

    /// Buyer: give the escrow back if we did not pay
    pub(crate) async fn answer_release(
        &self,
        channel: &mut Channel,
        message: &Release,
    ) -> anyhow::Result<()> {
        let swap = self
            .store
            .get(&message.id)
            .filter(|swap| {
                swap.role == Role::Buyer && swap.peer == channel.peer()
            })
            .context("unknown swap")?;
        let _busy = self.lock_swap(&swap.id).context("busy")?;
        // It may have changed before it was locked
        let swap = self.store.get(&swap.id).context("unknown swap")?;
        match swap.status {
            Status::Waiting => (),
            Status::Expired | Status::Failed | Status::Released => {
                // It must have failed for good. If we cannot tell, do not sign.
                let state = self.lightning()?.send_state(&swap.hash).await?;
                ensure!(state == SendState::Unknown, "already paid");
            }
            _ => anyhow::bail!("already paid"),
        }
        let reply = checked(escrow::cosign(
            &swap.share,
            &message.request,
            &Condition::Release,
        ))?;
        // Stored first, so that we never pay after signing
        self.set_status(&swap, Status::Released)?;
        channel
            .send(&json!({ "t": "released", "reply": reply }))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn take_matches_the_spec() {
        let offer = Offer {
            pubkey: "ab".repeat(32),
            side: Side::Sell,
            grains: 100_000_000,
            sats: 25_000,
            node: "cd".repeat(32),
            relay: None,
        };
        let message = json!({
            "t": "take",
            "offer": offer.pubkey,
            "send": { "asset": "dark-scruple", "amount": 100_000_000 },
            "receive": { "asset": "bitcoin/ln", "amount": 25_000 },
            "setup": { "dark-scruple": "0102" },
        });
        let take: Take = serde_json::from_value(message.clone()).unwrap();
        assert!(take.is_for(&offer));
        assert_eq!(serde_json::to_value(&take).unwrap(), message);
        for (key, value) in [
            (
                "grains",
                Offer {
                    grains: 1,
                    ..offer.clone()
                },
            ),
            (
                "sats",
                Offer {
                    sats: 1,
                    ..offer.clone()
                },
            ),
            (
                "side",
                Offer {
                    side: Side::Buy,
                    ..offer.clone()
                },
            ),
            (
                "pubkey",
                Offer {
                    pubkey: String::new(),
                    ..offer
                },
            ),
        ] {
            assert!(!take.is_for(&value), "{key}");
        }
    }

    #[test]
    fn both_sides_sign_what_the_spec_says() {
        use dark_scruple_types::{
            Deposit, DepositAddress, MainBlockHash, orchard::SpendingKey,
        };

        let (mut seller, seller1) = Dkg::new(Role::Seller).unwrap();
        let (mut buyer, buyer1) = Dkg::new(Role::Buyer).unwrap();
        let seller2 = seller.round2(&buyer1).unwrap();
        let buyer2 = buyer.round2(&seller1).unwrap();
        let seller = seller.finish(&buyer2).unwrap();
        let buyer = buyer.finish(&seller2).unwrap();
        let half = escrow::new_viewing_half();
        let fvk = escrow::viewing_key(&seller, &half).unwrap();
        assert_eq!(fvk, escrow::viewing_key(&buyer, &half).unwrap());
        let note = Deposit {
            address: DepositAddress::from_fvk(&fvk),
            value: Amount::from_grains(50_000),
        }
        .note(MainBlockHash([1; 32]), 0)
        .unwrap();
        let payee =
            FullViewingKey::from(&SpendingKey::from_bytes([42; 32]).unwrap());
        let mut claim_program = vec![2, 1, 32];
        claim_program.extend([7; 32]);
        claim_program.push(3);
        for (asks, signs, condition, program) in [
            (&buyer, &seller, Condition::Claim([7; 32]), claim_program),
            (
                &seller,
                &buyer,
                Condition::Refund(0x0102),
                vec![1, 4, 2, 1, 0, 0, 4],
            ),
            (&seller, &buyer, Condition::Release, vec![]),
        ] {
            assert_eq!(condition.program(), program);
            let spend = Spend {
                seed: [1; 32],
                fvk: fvk.to_bytes(),
                note,
                payee: escrow::address(&payee),
                fee: FEE.to_grains(),
                condition,
            };
            let (signing, request) = spend.request(asks).unwrap();
            let request = serde_json::to_value(request).unwrap();
            for key in ["effects", "alpha", "commitments"] {
                assert!(!request[key].as_str().unwrap().starts_with("0x"));
            }
            let request = serde_json::from_value(request).unwrap();
            let reply = escrow::cosign(signs, &request, &condition).unwrap();
            let reply = serde_json::to_value(reply).unwrap();
            for key in ["commitments", "share"] {
                assert!(!reply[key].as_str().unwrap().starts_with("0x"));
            }
            let reply = serde_json::from_value(reply).unwrap();
            spend.sign(asks, signing, &reply).unwrap();
        }
        let note = serde_json::to_value(note).unwrap();
        for key in ["rho", "rseed"] {
            assert_eq!(note[key].as_str().unwrap().len(), 64, "{note}");
        }
    }
}
