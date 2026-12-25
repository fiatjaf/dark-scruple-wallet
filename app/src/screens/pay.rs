//! Payments

use dsw_core::{Amount, TICKER, engine::Submission};
use rune::{ClipboardContent, Cx, El, TextEdit, Tx, col, el, row, text};

use crate::{
    format::coins,
    icons,
    state::{App, Screen},
    theme::*,
    widgets::*,
};

fn paste(_: &mut App, tx: &mut Tx) {
    tx.read_clipboard(|app: &mut App, content: &ClipboardContent, _| {
        app.pay.address = TextEdit::new(content.text().trim());
        app.error = None;
    });
}

pub fn form(app: &App, cx: &Cx<App>) -> El {
    let max = app.snapshot.max_payment;
    let mut body = vec![
        labelled(
            "To",
            Some(link("Paste", paste)),
            field(
                "to",
                "To",
                "Dark scruple address",
                &app.pay.address,
                |app| &mut app.pay.address,
            ),
        ),
        labelled(
            &format!("Amount in {TICKER}"),
            Some(link("Max", |app, _| app.pay_max())),
            field("amount", "Amount", "0", &app.pay.amount, |app| {
                &mut app.pay.amount
            })
            .input_mode(rune::InputMode::Decimal),
        ),
        small(format!("Up to {} {TICKER}", app.amount(max)), FAINT),
    ];
    if app.snapshot.balance.total > app.snapshot.balance.spendable {
        body.push(small(
            "Some of your balance needs a few more confirmations before it \
             can be spent.",
            FAINT,
        ));
    }
    body.extend(app.error.as_ref().map(error));
    let action = match app.busy {
        Some(busy) => working(busy),
        None => primary("Review", |app, _| app.review_payment()),
    };
    page(cx, "Send", body, [action])
}

fn headline(label: &str, amount: Amount) -> El {
    col()
        .w_full()
        .items_center()
        .gap(6.0)
        .py(18.0)
        .child(text(label.to_owned()).font(BODY).color(DIM))
        .child(text(coins(amount)).font(TITLE).color(TEXT))
}

pub fn review(app: &App, cx: &Cx<App>) -> El {
    let pay = &app.pay;
    let address = pay.address.text.trim();
    let total = pay
        .amount_value
        .checked_add(pay.fee)
        .unwrap_or(pay.amount_value);
    let facts = card()
        .child(fact("Address", address))
        .child(fact("Fee", coins(pay.fee)))
        .child(fact("Total", coins(total)));
    let mut body = vec![headline("You pay", pay.amount_value), facts];
    body.extend(app.error.as_ref().map(error));
    let action = match app.busy {
        Some(_) => working("Creating the proof, a few seconds"),
        None => primary("Send", |app, tx| {
            app.confirm_presence(tx, "Confirm the payment", |app| {
                app.send_payment()
            })
        }),
    };
    page(cx, "Confirm the payment", body, [action])
}

pub fn sent(app: &App, cx: &Cx<App>) -> El {
    let submission = app.pay.sent.map(|(_, submission)| submission);
    let (title, detail) = match submission {
        Some(Submission::Queued) => (
            "Not sent yet",
            "The server cannot be reached. The wallet will send the \
             transaction as soon as it can, while it is open.",
        ),
        _ => ("Sent", "It will be confirmed in a minute or so."),
    };
    let is_queued = submission == Some(Submission::Queued);
    let (icon, front, back) = if is_queued {
        (&icons::WARNING, RUST, RUST_DEEP)
    } else {
        (&icons::CHECK, VERDIGRIS, VERDIGRIS_DEEP)
    };
    let txid = app.pay.sent.map(|(txid, _)| txid.to_string());
    let mut actions = col()
        .w_full()
        .gap(10.0)
        .px(EDGE)
        .pb(20.0)
        .child(primary("Done", |app, _| app.back()));
    if let Some(txid) = txid {
        actions = actions.child(secondary("Details", move |app, _| {
            app.screens.clear();
            app.open(Screen::Detail(txid.clone()));
        }));
    }
    frame(cx)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .center()
                .gap(12.0)
                .px(EDGE)
                .child(
                    el().size(88.0, 88.0)
                        .center()
                        .radius(44.0)
                        .fill(back)
                        .child(icons::icon(icon, 44.0, front)),
                )
                .child(row().h(8.0))
                .child(
                    text(coins(app.pay.amount_value)).font(TITLE).color(TEXT),
                )
                .child(text(title).font(HEADING).color(TEXT))
                .child(text(detail).font(BODY).color(DIM).wrap().max_w(320.0)),
        )
        .child(actions)
}
