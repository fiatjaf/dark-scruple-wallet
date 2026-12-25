//! Runs a wallet without a user interface, for tests. Reads a command from each
//! line of the standard input, and answers with a line of JSON.

use std::{io::BufRead as _, path::PathBuf, time::Duration};

use anyhow::Context as _;
use dsw_core::{
    Amount, client::Birthday, engine::Engine, keys::Keys, wallet::Order,
};
use serde_json::{Value, json};

fn run(engine: &Engine, line: &str) -> anyhow::Result<Value> {
    let args: Vec<_> = line.split_whitespace().collect();
    let snapshot = engine.snapshot();
    let grains = |arg: &str| -> anyhow::Result<Amount> {
        Ok(Amount::from_grains(arg.parse()?))
    };
    let sent = match args[..] {
        ["status"] => {
            return Ok(json!({
                "address": snapshot.address,
                "total": snapshot.balance.total.to_grains(),
                "spendable": snapshot.balance.spendable.to_grains(),
                "height": snapshot.height,
                "target": snapshot.target,
                "birthday": snapshot.birthday,
                "synced": snapshot.is_synced(),
                "error": snapshot.error,
                "activity": snapshot.activity.iter().map(|entry| json!({
                    "kind": format!("{:?}", entry.kind),
                    "amount": entry.amount.to_grains(),
                    "fee": entry.fee.map(Amount::to_grains),
                    "height": entry.height,
                    "txid": entry.txid.map(|txid| txid.to_string()),
                    "address": entry.address,
                    "replaceable": entry.replaceable,
                })).collect::<Vec<_>>(),
            }));
        }
        ["new-address"] => {
            return Ok(json!(engine.new_address()?.to_string()));
        }
        ["rescan"] => {
            engine.rescan()?;
            return Ok(Value::Null);
        }
        ["server", url] => {
            engine.set_server(url)?;
            return Ok(Value::Null);
        }
        ["send", address, value] => engine.send(Order {
            payment: Some((
                address.parse().context("invalid address")?,
                grains(value)?,
            )),
            is_escrow: false,
        })?,
        ["bump", txid] => engine.replace(txid.parse()?, false)?,
        ["cancel", txid] => engine.replace(txid.parse()?, true)?,
        _ => anyhow::bail!("unknown command"),
    };
    Ok(json!({ "txid": sent.0.to_string(), "result": format!("{:?}", sent.1) }))
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let (Some(dir), Some(server), Some(phrase)) =
        (args.next(), args.next(), args.next())
    else {
        anyhow::bail!("usage: cli <dir> <server> <phrase> [birthday height]");
    };
    let birthday = args.next().map(|height| height.parse()).transpose()?;
    let engine = Engine::start(
        &PathBuf::from(dir),
        Keys::from_phrase(&phrase)?,
        &server,
        Birthday::Height(birthday.unwrap_or(0)),
        || (),
    )?;
    for line in std::io::stdin().lock().lines() {
        let answer = match run(&engine, &line?) {
            Ok(value) => json!({ "ok": value }),
            Err(err) => json!({ "error": format!("{err:#}") }),
        };
        println!("{answer}");
    }
    engine.shutdown();
    // Let the sync thread notice
    std::thread::sleep(Duration::from_millis(100));
    Ok(())
}
