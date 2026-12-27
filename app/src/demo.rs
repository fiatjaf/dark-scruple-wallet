//! Made-up data, to look at screens without a wallet:
//! `dark-scruple-wallet --snap home.png --scene home`

use std::sync::Arc;

use dsw_core::{
    Amount, Txid,
    engine::{Activity, Kind, Snapshot, Submission, unix_time},
    wallet::Balance,
};
#[cfg(feature = "swap")]
use dsw_swap::{Negotiation, Offer, Role, Side, Status, Summary};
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
    #[cfg(feature = "swap")]
    ("market", |app| at(app, Screen::Market)),
    #[cfg(feature = "swap")]
    ("market-empty", |app| {
        at(app, Screen::Market);
        app.market = Arc::default();
    }),
    #[cfg(feature = "swap")]
    ("market-busy", |app| {
        at(app, Screen::Market);
        let market = Arc::make_mut(&mut app.market);
        market.own_offer = None;
        market.negotiation = Some(Negotiation {
            pubkey: market.offers[0].pubkey.clone(),
            step: "Preparing the escrow",
        });
        app.swap_error = Some("The peer is unreachable".to_owned());
    }),
    #[cfg(feature = "swap")]
    ("new-offer", |app| {
        home(app);
        app.open_sats(Screen::NewOffer);
        app.swap.coins = TextEdit::new("2.5");
        app.swap.sats = TextEdit::new("51000");
    }),
    #[cfg(feature = "swap")]
    ("take-buy", |app| {
        home(app);
        app.open(Screen::Take(app.market.offers[0].clone()));
    }),
    #[cfg(feature = "swap")]
    ("take-gone", |app| {
        home(app);
        app.open(Screen::Take(app.market.offers[0].clone()));
        app.market = Arc::default();
    }),
    #[cfg(feature = "swap")]
    ("take-sell", |app| {
        home(app);
        app.open(Screen::Take(app.market.offers[2].clone()));
    }),
    #[cfg(feature = "swap")]
    ("swap", |app| at(app, Screen::Swap(id(1).to_string()))),
    #[cfg(feature = "swap")]
    ("swap-claiming", |app| {
        at(app, Screen::Swap(id(2).to_string()))
    }),
    #[cfg(feature = "swap")]
    ("swap-done", |app| at(app, Screen::Swap(id(3).to_string()))),
    #[cfg(feature = "swap")]
    ("sats", |app| at(app, Screen::Sats)),
    #[cfg(feature = "swap")]
    ("receive-sats", |app| {
        home(app);
        app.open_sats(Screen::ReceiveSats);
    }),
    #[cfg(feature = "swap")]
    ("invoice", |app| {
        home(app);
        app.open_sats(Screen::ReceiveSats);
        // As long as real ones
        app.swap.to_show = Some(format!("lnbc250u1p{}", "5qk3vz8n".repeat(35)));
    }),
    #[cfg(feature = "swap")]
    ("send-sats", |app| {
        home(app);
        app.open_sats(Screen::SendSats);
    }),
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

#[cfg(feature = "swap")]
fn market(now: u64) -> dsw_swap::Snapshot {
    let offer = |byte, side, grains, sats| Offer {
        pubkey: id(byte).to_string(),
        side,
        grains,
        sats,
        node: id(byte).to_string(),
        relay: None,
    };
    let swap = |byte, role, status, grains, sats, minutes: u64| Summary {
        id: id(byte).to_string(),
        role,
        status,
        grains,
        sats,
        created: now - minutes * 60,
        timeout: 48_600,
        funding: (role == Role::Seller).then_some(id(7)),
        last: status.is_final().then_some(id(8)),
        error: None,
    };
    dsw_swap::Snapshot {
        lightning: Some(dsw_swap::Balance {
            available: 182_450,
            pending: 12_000,
        }),
        is_online: true,
        offers: vec![
            offer(11, Side::Sell, 150_000_000, 30_000),
            offer(12, Side::Sell, 1_000_000_000, 215_000),
            offer(13, Side::Buy, 320_000_000, 60_800),
            offer(14, Side::Buy, 25_000_000, 4_500),
        ],
        own_offer: Some(offer(10, Side::Sell, 200_000_000, 42_000)),
        swaps: vec![
            swap(1, Role::Seller, Status::Funded, 60_000_000, 12_000, 4),
            swap(2, Role::Buyer, Status::Claiming, 90_000_000, 18_000, 9),
            swap(3, Role::Seller, Status::Paid, 500_000_000, 99_000, 1_560),
        ],
        ..dsw_swap::Snapshot::default()
    }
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
    #[cfg(feature = "swap")]
    {
        app.market = Arc::new(market(now));
    }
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
