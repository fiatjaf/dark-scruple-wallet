//! The Lightning wallet, whose sats pay for swaps

use rune::{ClipboardContent, Cx, El, TextEdit, Tx, col, text};

use super::receive::address_card;
use crate::{
    state::{App, Screen},
    theme::*,
    widgets::*,
};

pub fn sats(app: &App, cx: &Cx<App>) -> El {
    let market = &app.market;
    let balance = match market.lightning {
        Some(balance) => app.sats(balance.available),
        None => "Connecting".to_owned(),
    };
    let pending = market
        .lightning
        .filter(|balance| balance.pending > 0)
        .map(|balance| format!("{} pending", app.sats(balance.pending)));
    let mut body = vec![
        col()
            .w_full()
            .items_center()
            .gap(6.0)
            .py(24.0)
            .child(text(balance).key("sats").font(TITLE).color(TEXT))
            .child(
                text(pending.unwrap_or_default())
                    .font(SMALL)
                    .color(DIM)
                    .h(18.0),
            ),
        paragraph(
            "These sats pay for coins, and are what you get for coins that \
             you sell. The recovery phrase restores them as well.",
            DIM,
        ),
        small(
            "They are bitcoin on Ark, which can pay and be paid over \
             Lightning. They have to be refreshed before they expire, so open \
             the app at least every other week, and keep only small amounts \
             here.",
            DIM,
        ),
    ];
    body.extend(market.lightning_error.as_ref().map(error));
    page(
        cx,
        "Sats",
        body,
        [
            primary("Receive sats", |app, _| {
                app.open_sats(Screen::ReceiveSats)
            }),
            secondary("Send sats", |app, _| app.open_sats(Screen::SendSats)),
        ],
    )
}

pub fn receive(app: &App, cx: &Cx<App>) -> El {
    let form = &app.swap;
    let mut body = match &form.to_show {
        Some(address) => vec![
            address_card(address),
            small("Keep the app open until the sats arrive.", DIM),
        ],
        None => vec![
            labelled(
                "Amount in sats",
                None,
                field("sats", "Amount of sats", "0", &form.sats, |app| {
                    &mut app.swap.sats
                })
                .input_mode(rune::InputMode::Decimal),
            ),
            small(
                "An invoice can be paid once, by any Lightning wallet. Other \
                 Ark wallets can pay your Ark address without one.",
                DIM,
            ),
        ],
    };
    body.extend(app.error.as_ref().map(error));
    let actions = match (app.busy, &form.to_show) {
        (Some(busy), _) => vec![working(busy)],
        (None, Some(_)) => vec![primary("Done", |app, _| app.back())],
        (None, None) => vec![
            primary("Create an invoice", |app, _| app.create_invoice()),
            secondary("Show my Ark address", |app, _| app.show_ark_address()),
        ],
    };
    page(cx, "Receive sats", body, actions)
}

fn paste(_: &mut App, tx: &mut Tx) {
    tx.read_clipboard(|app: &mut App, content: &ClipboardContent, _| {
        app.swap.payment = TextEdit::new(content.text().trim());
        app.error = None;
    });
}

pub fn send(app: &App, cx: &Cx<App>) -> El {
    let form = &app.swap;
    let available = app.market.lightning.unwrap_or_default().available;
    let mut body = vec![
        labelled(
            "To",
            Some(link("Paste", paste)),
            field(
                "payment",
                "To",
                "Lightning invoice or address",
                &form.payment,
                |app| &mut app.swap.payment,
            ),
        ),
        labelled(
            "Amount in sats",
            None,
            field(
                "sats",
                "Amount of sats",
                "Only if the invoice has none",
                &form.sats,
                |app| &mut app.swap.sats,
            )
            .input_mode(rune::InputMode::Decimal),
        ),
        small(format!("You have {}", app.sats(available)), FAINT),
        small(
            "Ark and bitcoin addresses work, too. Paying the latter costs more, \
             as it needs a transaction on the blockchain.",
            DIM,
        ),
    ];
    if app.market.is_swapping() {
        body.push(small(
            "A swap is going on. If you spend the sats that it needs, it \
             fails.",
            RUST,
        ));
    }
    body.extend(app.error.as_ref().map(error));
    let action = match app.busy {
        Some(busy) => working(busy),
        None => primary("Send", |app, tx| {
            app.confirm_presence(tx, "Confirm the payment", |app| {
                app.send_sats()
            })
        }),
    };
    page(cx, "Send sats", body, [action])
}
