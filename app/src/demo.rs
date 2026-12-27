//! Made-up data, to look at screens without a wallet:
//! `dark-scruple-wallet --snap home.png --scene home`

use std::sync::Arc;

use dsw_core::{
    Amount, Txid,
    engine::{Activity, Kind, Snapshot, Submission, unix_time},
    wallet::Balance,
};
use rune::TextEdit;
use zeroize::Zeroizing;

use crate::state::{App, Phase, Screen};

pub const SCENES: &[(&str, fn(&mut App))] = &[
    ("welcome", |app| app.phase = Phase::Welcome),
    ("no-keyring", |app| {
        app.phase = Phase::Welcome;
        app.error = Some("this platform has no credential store".to_owned());
        app.unsaved = Some((Zeroizing::default(), None, false));
    }),
    ("restore", |app| {
        app.phase = Phase::Welcome;
        app.restore_phrase = TextEdit::new("abandon abillity able");
        app.open(Screen::Restore);
        app.restore_wallet();
    }),
    ("broken", |app| {
        app.phase = Phase::Broken("the keyring is locked".to_owned())
    }),
    ("empty", |app| {
        home(app);
        app.snapshot = Arc::new(Snapshot {
            network: Some("mainnet".to_owned()),
            height: Some(10),
            target: Some(10),
            ..Snapshot::default()
        });
    }),
    ("home", |app| {
        home(app);
        app.settings.backed_up = true;
    }),
    ("backup", home),
    ("hidden", |app| {
        home(app);
        app.settings.hide_balances = true;
    }),
    ("syncing", |app| {
        home(app);
        Arc::make_mut(&mut app.snapshot).height = Some(41_000);
    }),
    ("offline", |app| {
        home(app);
        Arc::make_mut(&mut app.snapshot).error =
            Some("Cannot reach the server: Connection refused".to_owned());
    }),
    ("activity", |app| at(app, Screen::Activity)),
    ("detail", |app| {
        let id = id(1).to_string();
        at(app, Screen::Detail(id));
    }),
    ("receive", |app| at(app, Screen::Receive)),
    ("send", |app| {
        home(app);
        app.start_payment("");
    }),
    ("wrong-address", |app| {
        home(app);
        app.start_payment("nonsense");
        app.pay.amount = TextEdit::new("1");
        app.review_payment();
    }),
    ("review", |app| {
        payment(app);
        app.open(Screen::Review);
    }),
    ("proving", |app| {
        payment(app);
        app.open(Screen::Review);
        app.busy = Some("Proving");
    }),
    ("sent", |app| {
        payment(app);
        app.pay.sent = Some((id(1), Submission::Accepted));
        app.open(Screen::Sent);
    }),
    ("more", |app| at(app, Screen::More)),
    ("phrase", |app| {
        let words = "abandon ability able about above absent absorb abstract \
                     absurd abuse access accident account accuse achieve acid \
                     acoustic acquire across act action actor actress actual";
        app.phrase = Some(Zeroizing::new(words.to_owned()));
        at(app, Screen::Phrase);
    }),
    ("server", |app| {
        home(app);
        app.open_server();
    }),
    ("about", |app| at(app, Screen::About)),
    ("delete", |app| at(app, Screen::Delete)),
];

const ADDRESS: &str = include_str!("demo-address.txt");

fn id(byte: u8) -> Txid {
    Txid([byte; 32])
}

fn at(app: &mut App, screen: Screen) {
    home(app);
    app.open(screen);
}

fn payment(app: &mut App) {
    home(app);
    app.start_payment(ADDRESS);
    app.pay.amount_value = Amount::from_grains(125_000_000);
    app.pay.fee = Amount::from_grains(1_500);
}

fn home(app: &mut App) {
    let now = unix_time();
    let entry = |byte, kind, grains, minutes: u64, height| Activity {
        id: id(byte).to_string(),
        kind,
        amount: Amount::from_grains(grains),
        fee: matches!(kind, Kind::Sent | Kind::ToSwap)
            .then_some(Amount::from_grains(1_500)),
        time: Some(now - minutes * 60),
        height,
        confirmations: height.map_or(0, |height| 48_220 - height + 1),
        txid: Some(id(byte)),
        address: None,
        replaceable: height.is_none(),
    };
    let mut activity = vec![
        entry(1, Kind::Sent, 125_000_000, 1, None),
        entry(2, Kind::Received, 40_000_000, 34, Some(48_190)),
        entry(3, Kind::ToSwap, 500_010_000, 60 * 26, Some(46_800)),
        entry(4, Kind::FromSwap, 2_000_000_000, 60 * 80, Some(43_500)),
        entry(5, Kind::Received, 1_234_567, 60 * 24 * 40, Some(1_200)),
        entry(6, Kind::Mined, 90_000, 60 * 24 * 41, Some(1_100)),
    ];
    activity[0].address = Some(ADDRESS.to_owned());
    app.phase = Phase::Open;
    app.snapshot = Arc::new(Snapshot {
        address: ADDRESS.to_owned(),
        balance: Balance {
            total: Amount::from_grains(1_416_321_067),
            spendable: Amount::from_grains(1_251_234_567),
        },
        max_payment: Amount::from_grains(1_251_233_067),
        max_payment_fee: Amount::from_grains(1_500),
        activity,
        height: Some(48_220),
        birthday: 1_000,
        target: Some(48_220),
        error: None,
        network: Some("mainnet".to_owned()),
        slot: Some(0),
    });
}
