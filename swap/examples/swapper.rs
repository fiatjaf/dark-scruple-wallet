//! Runs a wallet that swaps, without a user interface, for tests. Reads a
//! command from each line of the standard input, and answers with a line of
//! JSON. See `integration_tests/swap.py`.

use std::{io::BufRead as _, path::PathBuf, sync::Arc};

use anyhow::Context as _;
use dsw_core::{
    Amount, client::Birthday, engine::Engine, keys::Keys, wallet::Order,
};
use dsw_swap::{Offer, Side, Swaps};
use serde_json::{Value, json};

fn run(engine: &Engine, swaps: &Swaps, line: &str) -> anyhow::Result<Value> {
    let args: Vec<_> = line.split_whitespace().collect();
    let snapshot = engine.snapshot();
    let market = swaps.snapshot();
    let offer_json = |offer: &Offer| {
        json!({
            "pubkey": offer.pubkey,
            "side": offer.side,
            "grains": offer.grains,
            "sats": offer.sats,
        })
    };
    match args[..] {
        ["status"] => Ok(json!({
            "address": snapshot.address,
            "total": snapshot.balance.total.to_grains(),
            "spendable": snapshot.balance.spendable.to_grains(),
            "height": snapshot.height,
            "synced": snapshot.is_synced(),
            "error": snapshot.error,
            "activity": snapshot.activity.iter().map(|entry| json!({
                "kind": format!("{:?}", entry.kind),
                "amount": entry.amount.to_grains(),
                "height": entry.height,
            })).collect::<Vec<_>>(),
            "sats": market.lightning.map(|balance| balance.available),
            "lightning_error": market.lightning_error,
            "market_error": market.market_error,
            "online": market.is_online,
            "offers": market.offers.iter().map(offer_json).collect::<Vec<_>>(),
            "own_offer": market.own_offer.as_ref().map(offer_json),
            "negotiation": market.negotiation.as_ref().map(|it| it.step),
            "swaps": market.swaps.iter().map(|swap| json!({
                "id": swap.id,
                "status": swap.status,
                "timeout": swap.timeout,
                "error": swap.error,
            })).collect::<Vec<_>>(),
        })),
        ["send", address, value] => {
            engine.send(Order {
                payment: Some((
                    address.parse().ok().context("invalid address")?,
                    Amount::from_grains(value.parse()?),
                )),
                is_escrow: false,
            })?;
            Ok(Value::Null)
        }
        ["offer", side, grains, sats] => {
            let side = match side {
                "sell" => Side::Sell,
                _ => Side::Buy,
            };
            swaps.make_offer(side, grains.parse()?, sats.parse()?)?;
            Ok(Value::Null)
        }
        ["remove-offer"] => {
            swaps.remove_offer()?;
            Ok(Value::Null)
        }
        ["take"] => {
            let offer = market.offers.first().context("no offers")?;
            swaps.take_offer(offer.clone())?;
            Ok(Value::Null)
        }
        ["cancel", id] => {
            swaps.cancel(id)?;
            Ok(Value::Null)
        }
        ["invoice", sats] => Ok(json!(swaps.create_invoice(sats.parse()?)?)),
        _ => anyhow::bail!("unknown command"),
    }
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let (Some(dir), Some(server), Some(phrase)) =
        (args.next(), args.next(), args.next())
    else {
        anyhow::bail!("usage: swapper <dir> <server> <phrase>");
    };
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter("warn,dsw_swap=debug,dsw_core=debug")
        .init();
    let dir = PathBuf::from(dir);
    let engine = Arc::new(Engine::start(
        &dir,
        Keys::from_phrase(&phrase)?,
        &server,
        Birthday::Height(0),
        || (),
    )?);
    let swaps = Swaps::start(engine.clone(), &dir, &phrase, || ())?;
    for line in std::io::stdin().lock().lines() {
        let answer = match run(&engine, &swaps, &line?) {
            Ok(value) => json!({ "ok": value }),
            Err(err) => json!({ "error": format!("{err:#}") }),
        };
        println!("{answer}");
    }
    drop(swaps);
    engine.shutdown();
    Ok(())
}
