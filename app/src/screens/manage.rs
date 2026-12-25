//! Everything behind the menu

use rune::{Cx, El, col, el, row, text};

use crate::{
    icons,
    state::{App, Screen},
    theme::*,
    widgets::*,
};

pub fn more(app: &App, cx: &Cx<App>) -> El {
    let menu = col()
        .w_full()
        .gap(2.0)
        .child(menu_item(
            &icons::KEY,
            "Recovery phrase",
            if app.settings.backed_up {
                "Backed up"
            } else {
                "Not backed up yet"
            },
            TEXT,
            |app, tx| {
                app.confirm_presence(tx, "Show the recovery phrase", |app| {
                    app.show_phrase()
                })
            },
        ))
        .child(menu_item(
            &icons::SERVER,
            "Server",
            &app.settings.server,
            TEXT,
            |app, _| app.open_server(),
        ))
        .child(menu_item(
            &icons::INFO,
            "About",
            concat!("Version ", env!("CARGO_PKG_VERSION")),
            TEXT,
            |app, _| app.open(Screen::About),
        ))
        .child(menu_item(
            &icons::TRASH,
            "Delete the wallet",
            "From this device",
            RUST,
            |app, _| app.open(Screen::Delete),
        ));
    let body = [menu].into_iter().chain(app.error.as_ref().map(error));
    page(cx, "More", body, app.busy.map(working))
}

pub fn phrase(app: &App, cx: &Cx<App>) -> El {
    let Some(phrase) = &app.phrase else {
        return page(cx, "Recovery phrase", [], []);
    };
    let words: Vec<_> = phrase.split(' ').enumerate().collect();
    // Two columns, each of which is read from top to bottom
    let columns = words.chunks(words.len().div_ceil(2)).map(|words| {
        col()
            .grow(1.0)
            .flex_basis(0.0)
            .gap(10.0)
            .children(words.iter().map(|(idx, word)| {
                row()
                    .gap(10.0)
                    .child(
                        text(format!("{}", idx + 1))
                            .font(BODY)
                            .color(FAINT)
                            .w(22.0),
                    )
                    .child(text((*word).to_owned()).font(STRONG).color(TEXT))
            }))
    });
    let body = [
        paragraph(
            "Write these words down, in order, and keep them where nobody \
             else finds them. They are all that it takes to spend your funds, \
             on any device.",
            DIM,
        ),
        card().child(row().w_full().gap(12.0).children(columns)),
        card()
            .child(fact("Created at block", app.snapshot.birthday.to_string())),
        small(
            "The block is not secret, and not required. It makes restoring \
             faster. Swaps that are not finished, and who received your \
             payments, exist only on this device.",
            FAINT,
        ),
    ];
    page(
        cx,
        "Recovery phrase",
        body,
        [
            primary("I wrote it down", |app, _| app.finish_backup()),
            secondary("Copy", |app, tx| app.copy_phrase(tx)),
        ],
    )
}

pub fn server(app: &App, cx: &Cx<App>, has_wallet: bool) -> El {
    let snapshot = &app.snapshot;
    let mut body = vec![
        labelled(
            "Address",
            None,
            field(
                "server",
                "Server address",
                "https://example.com",
                &app.server,
                |app| &mut app.server,
            ),
        ),
        small(
            "The server sends the same blocks to everybody, and this device \
             looks for your payments in them. It never learns your addresses \
             or your balance, but it sees your IP address, and when you send \
             a transaction. Swaps use other servers, which see your IP \
             address, too: nostr relays for offers, iroh relays for messages, \
             and the Ark server that your sats are with.",
            DIM,
        ),
    ];
    if has_wallet {
        let block = |height: Option<u32>| {
            height.map_or("Unknown".to_owned(), |height| height.to_string())
        };
        let mut facts = card()
            .child(fact("Best block", block(snapshot.target)))
            .child(fact("Scanned up to", block(snapshot.height)));
        if let Some(network) = &snapshot.network {
            facts = facts.child(fact("Network", network.clone()));
        }
        if let Some(slot) = snapshot.slot {
            facts = facts.child(fact("Drivechain slot", slot.to_string()));
        }
        body.push(facts);
    }
    body.extend(app.error.as_ref().map(error));
    let mut actions = Vec::new();
    if let Some(busy) = app.busy {
        actions.push(working(busy));
    } else {
        actions.push(primary("Connect", |app, _| app.change_server()));
        if has_wallet {
            actions.push(secondary("Scan all blocks again", |app, _| {
                app.rescan()
            }));
        }
    }
    page(cx, "Server", body, actions)
}

pub fn about(app: &App, cx: &Cx<App>) -> El {
    let body = [
        col()
            .w_full()
            .items_center()
            .gap(12.0)
            .py(20.0)
            .child(icons::icon(&icons::LOGO, 72.0, VERDIGRIS))
            .child(text("Dark Scruple").font(TITLE).color(TEXT))
            .child(
                text(concat!("Version ", env!("CARGO_PKG_VERSION")))
                    .font(SMALL)
                    .color(DIM),
            ),
        paragraph(
            "A light wallet for dark scruple, the private sidechain of \
             scruple. Keys, scanning and proofs stay on this device.",
            DIM,
        ),
        paragraph("It follows the example of Zodl, the wallet for Zcash.", DIM),
        paragraph(
            "Nobody has audited it, or the swaps, so do not use it for more \
             than you can afford to lose.",
            DIM,
        ),
        el(),
    ];
    page(
        cx,
        "About",
        body.into_iter().chain(app.error.as_ref().map(error)),
        [],
    )
}

pub fn delete(app: &App, cx: &Cx<App>) -> El {
    let mut body = vec![paragraph(
        "This removes the wallet and its recovery phrase from this device. \
         The funds remain, but only the recovery phrase can bring them back.",
        TEXT,
    )];
    if !app.settings.backed_up {
        body.push(error(
            "You have not backed up the recovery phrase. If you go on, the \
             funds in this wallet are lost for good.",
        ));
    }
    if app.market.is_swapping() {
        body.push(error(
            "A swap is not finished. Only this device can finish it, or get \
             the coins back, so what is in the swap would be lost. The \
             recovery phrase does not help.",
        ));
    }
    body.extend(app.error.as_ref().map(error));
    let actions = match app.busy {
        Some(busy) => vec![working(busy)],
        None => vec![
            dangerous("Delete the wallet", |app, tx| {
                app.confirm_presence(tx, "Delete the wallet", |app| {
                    app.delete_wallet()
                })
            }),
            secondary("Keep it", |app, _| app.back()),
        ],
    };
    page(cx, "Delete the wallet", body, actions)
}
