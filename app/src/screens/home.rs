//! Balance and activity

use dsw_core::{
    TICKER,
    engine::{Activity, Kind},
};
use rune::{Color, Cx, El, Icon, ScrollSpec, col, el, row, text};

use crate::{
    format::{ago, coins, date_time, short},
    icons,
    state::{App, Screen},
    theme::*,
    widgets::*,
};

const RECENT: usize = 5;

/// Something that the user should know, between the balance and the activity
struct Notice {
    icon: &'static Icon,
    title: String,
    detail: String,
    action: Option<(&'static str, fn(&mut App, &mut rune::Tx))>,
    colors: (Color, Color),
}

fn notice(app: &App) -> Option<Notice> {
    let snapshot = &app.snapshot;
    if let Some(err) = &snapshot.error {
        return Some(Notice {
            icon: &icons::WARNING,
            title: "Not connected".to_owned(),
            detail: err.clone(),
            action: Some(("Retry", |app, _| app.retry())),
            colors: (RUST_DEEP, RUST),
        });
    }
    if snapshot.is_catching_up() {
        return Some(Notice {
            icon: &icons::REFRESH,
            title: match snapshot.target {
                Some(_) => {
                    format!("Syncing, {:.0}%", snapshot.progress() * 100.0)
                }
                None => "Connecting".to_owned(),
            },
            detail: "Your balance may be out of date".to_owned(),
            action: None,
            colors: (VERDIGRIS_DEEP, VERDIGRIS),
        });
    }
    // An empty wallet has nothing to lose
    (!app.settings.backed_up && !snapshot.activity.is_empty()).then(|| Notice {
        icon: &icons::KEY,
        title: "Back up your wallet".to_owned(),
        detail:
            "Without its recovery phrase, your funds are lost with this device"
                .to_owned(),
        action: Some(("Back up", |app, tx| {
            app.confirm_presence(tx, "Show the recovery phrase", |app| {
                app.show_phrase()
            })
        })),
        colors: (RUST_DEEP, RUST),
    })
}

fn notice_row(notice: Notice) -> El {
    let mut strip = row()
        .key("notice")
        .role("status")
        .w_full()
        .px(EDGE)
        .py(14.0)
        .gap(12.0)
        .center_y()
        .child(icons::icon(notice.icon, 22.0, TEXT))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .child(text(notice.title).font(STRONG).color(TEXT).wrap())
                .child(
                    text(notice.detail)
                        .font(SMALL)
                        .color(TEXT.alpha(0.8))
                        .max_lines(2)
                        .wrap(),
                ),
        );
    if let Some((label, on_press)) = notice.action {
        strip = strip.child(
            row()
                .key(label)
                .role("button")
                .label(label)
                .focusable(true)
                .h(36.0)
                .px(16.0)
                .center()
                .radius(18.0)
                .fill(TEXT)
                .press_scale(0.96)
                .on_press(on_press)
                .child(text(label).font(STRONG).color(BG).a11y_hidden()),
        );
    }
    strip
}

fn big_button(
    icon: &'static Icon,
    label: &'static str,
    on_press: impl Fn(&mut App, &mut rune::Tx) + 'static,
) -> El {
    col()
        .key(label)
        .role("button")
        .label(label)
        .focusable(true)
        .grow(1.0)
        .flex_basis(0.0)
        .h(78.0)
        .center()
        .gap(8.0)
        .radius(18.0)
        .fill(SURFACE)
        .hover(SURFACE_HOVER)
        .press_scale(0.96)
        .on_press(on_press)
        .child(icons::icon(icon, 24.0, VERDIGRIS))
        .child(text(label).font(SMALL).color(TEXT).a11y_hidden())
}

pub fn home(app: &App, cx: &Cx<App>) -> El {
    let snapshot = &app.snapshot;
    let hidden = app.settings.hide_balances;
    let [top, right, bottom, left] = cx.safe_area();
    let mut title = row()
        .grow(1.0)
        .center_y()
        .gap(10.0)
        .pl(12.0)
        .child(icons::icon(&icons::LOGO, 26.0, VERDIGRIS))
        .child(text("Dark Scruple").font(HEADING).color(TEXT));
    if let Some(network) = &snapshot.network
        && network != "mainnet"
    {
        title = title.child(text(network.clone()).font(SMALL).color(RUST));
    }
    let bar = row()
        .key("bar")
        .w_full()
        .h(56.0)
        .center_y()
        .px(8.0)
        .child(title)
        .child(icon_button(
            if hidden { &icons::EYE_OFF } else { &icons::EYE },
            if hidden {
                "Show balances"
            } else {
                "Hide balances"
            },
            |app, _| app.toggle_balances(),
        ))
        .child(icon_button(&icons::MORE, "More", |app, _| {
            app.open(Screen::More)
        }));
    let balance = &snapshot.balance;
    let below = if balance.spendable == balance.total || hidden {
        String::new()
    } else {
        format!("{} can be spent now", coins(balance.spendable))
    };
    let balance = col()
        .w_full()
        .items_center()
        .gap(6.0)
        .pt(26.0)
        .pb(26.0)
        .child(
            row()
                .items_baseline()
                .gap(8.0)
                .child(
                    text(app.amount(balance.total))
                        .key("balance")
                        .font(HUGE)
                        .color(TEXT),
                )
                .child(text(TICKER).font(HEADING).color(DIM)),
        )
        .child(text(below).font(SMALL).color(DIM).h(18.0));
    let buttons = row()
        .w_full()
        .gap(10.0)
        .px(EDGE)
        .pb(22.0)
        .child(big_button(&icons::RECEIVE, "Receive", |app, _| {
            app.open(Screen::Receive)
        }))
        .child(big_button(&icons::SEND, "Send", |app, _| {
            app.start_payment("")
        }))
        .child(big_button(&icons::SWAP, "Swap", |app, _| {
            app.open(Screen::Market)
        }))
        .child(big_button(&icons::LIGHTNING, "Sats", |app, _| {
            app.open(Screen::Sats)
        }));
    let notice = notice(app);
    let colors = notice.as_ref().map(|notice| notice.colors);
    let panel = |corners: [f32; 4]| {
        let radii =
            corners.map(|radius| if colors.is_some() { radius } else { 0.0 });
        col().w_full().fill(BG).corners(radii)
    };
    let mut home = col().w_full().h_full().max_w(MAX_WIDTH).pr(right).pl(left);
    if let Some((from, to)) = colors {
        home = home.gradient(from, to);
    }
    home.child(el().key("status-bar").w_full().h(top).fill(BG))
        .child(
            panel([0.0, 0.0, 24.0, 24.0])
                .key("top")
                .child(bar)
                .child(balance)
                .child(buttons),
        )
        .children(notice.map(notice_row))
        .child(
            panel([24.0, 24.0, 0.0, 0.0])
                .key("bottom")
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .child(recent_activity(app).pb(bottom + 16.0)),
        )
}

fn recent_activity(app: &App) -> El {
    let activity = &app.snapshot.activity;
    let mut header = row()
        .w_full()
        .h(56.0)
        .px(EDGE)
        .center_y()
        .justify_between()
        .child(text("Activity").font(HEADING).color(TEXT).role("heading"));
    if activity.len() > RECENT {
        header =
            header.child(link("See all", |app, _| app.open(Screen::Activity)));
    }
    let list = col().w_full().px(8.0);
    let list = if activity.is_empty() {
        list.px(EDGE).pt(4.0).child(paragraph(
            "Nothing yet. Receive from somebody who has dark scruple, or \
             swap sats for it.",
            FAINT,
        ))
    } else {
        list.children(
            activity
                .iter()
                .take(RECENT)
                .map(|entry| entry_row(app, entry)),
        )
    };
    col()
        .key("activity")
        .w_full()
        .h_full()
        .scroll(ScrollSpec::default())
        .child(header)
        .child(list)
}

pub fn all_activity(app: &App, cx: &Cx<App>) -> El {
    // Enough for anyone to look through
    let rows = app
        .snapshot
        .activity
        .iter()
        .take(500)
        .map(|entry| entry_row(app, entry));
    page(cx, "Activity", [col().w_full().children(rows)], [])
}

fn title(entry: &Activity) -> &'static str {
    let is_pending = entry.height.is_none();
    match entry.kind {
        Kind::Received if is_pending => "Receiving",
        Kind::Received => "Received",
        Kind::Mined => "Mined",
        Kind::Sent if is_pending => "Sending",
        Kind::Sent => "Sent",
        Kind::ToSwap => "Put into a swap",
        Kind::FromSwap => "Received from a swap",
        Kind::ToSelf => "Returned to yourself",
    }
}

fn is_incoming(kind: Kind) -> bool {
    matches!(kind, Kind::Received | Kind::FromSwap | Kind::Mined)
}

fn signed(app: &App, entry: &Activity) -> String {
    let amount = app.amount(entry.amount);
    match entry.kind {
        Kind::ToSelf => entry
            .fee
            .map_or(String::new(), |fee| format!("−{}", app.amount(fee))),
        kind if is_incoming(kind) => format!("+{amount}"),
        _ => format!("−{amount}"),
    }
}

fn entry_row(app: &App, entry: &Activity) -> El {
    let icon = match entry.kind {
        Kind::Received => &icons::RECEIVE,
        Kind::Mined => &icons::PICKAXE,
        Kind::Sent => &icons::SEND,
        Kind::ToSwap | Kind::FromSwap => &icons::SWAP,
        Kind::ToSelf => &icons::REFRESH,
    };
    let time = entry.time.map_or("Pending".to_owned(), ago);
    let detail = match &entry.address {
        Some(address) => format!("{} · {time}", short(address)),
        None => time,
    };
    let id = entry.id.clone();
    let label = format!("{}, {}", title(entry), signed(app, entry));
    let incoming = is_incoming(entry.kind);
    row()
        .key(entry.id.clone())
        .role("button")
        .label(label)
        .focusable(true)
        .w_full()
        .h(66.0)
        .px(12.0)
        .gap(14.0)
        .center_y()
        .radius(14.0)
        .hover(SURFACE)
        .on_press(move |app: &mut App| app.open(Screen::Detail(id.clone())))
        .child(
            el().size(42.0, 42.0)
                .center()
                .radius(21.0)
                .fill(if incoming {
                    VERDIGRIS_DEEP
                } else {
                    SURFACE_HOVER
                })
                .child(icons::icon(
                    icon,
                    20.0,
                    if incoming { VERDIGRIS } else { TEXT },
                )),
        )
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .child(text(title(entry)).font(STRONG).color(TEXT))
                .child(text(detail).font(SMALL).color(DIM).max_lines(1)),
        )
        .child(text(signed(app, entry)).font(STRONG).color(if incoming {
            VERDIGRIS
        } else {
            TEXT
        }))
}

pub fn detail(app: &App, cx: &Cx<App>, id: &str) -> El {
    // A reorg can remove it at any time
    let Some(entry) = app.activity(id) else {
        return page(
            cx,
            "Transaction",
            [paragraph("This transaction does not exist any more.", DIM)],
            [],
        );
    };
    let status = match entry.height {
        None => "Waiting for a block".to_owned(),
        Some(_) if entry.confirmations < 4 => {
            format!("{} of 4 confirmations", entry.confirmations)
        }
        Some(height) => format!("Confirmed in block {height}"),
    };
    let mut facts = card().child(fact("Status", status));
    if let Some(time) = entry.time {
        facts = facts.child(fact("Time", date_time(time)));
    }
    if let Some(fee) = entry.fee {
        facts = facts.child(fact("Fee", coins(fee)));
    }
    if let Some(address) = &entry.address {
        facts = facts.child(fact("Address", address.clone()));
    }
    if let Some(txid) = entry.txid {
        facts = facts.child(fact("Transaction", txid.to_string()));
    }
    let mut body = vec![
        col()
            .w_full()
            .items_center()
            .gap(6.0)
            .py(18.0)
            .child(text(title(entry)).font(BODY).color(DIM))
            .child(
                text(format!("{} {TICKER}", signed(app, entry)))
                    .font(TITLE)
                    .color(TEXT),
            ),
        facts,
    ];
    if entry.kind == Kind::Sent && entry.address.is_none() {
        body.push(small(
            "Only the device that sent a payment knows who received it. The \
             blockchain does not tell.",
            FAINT,
        ));
    }
    body.extend(app.error.as_ref().map(error));
    let mut actions = Vec::new();
    if let Some(busy) = app.busy {
        actions.push(working(busy));
    } else if let Some(txid) = entry.txid.filter(|_| entry.replaceable) {
        actions.push(primary("Raise the fee", move |app, _| {
            app.replace(txid, false)
        }));
        if entry.kind != Kind::ToSelf {
            actions.push(secondary("Cancel the transaction", move |app, _| {
                app.replace(txid, true)
            }));
        }
    }
    page(cx, "Transaction", body, actions)
}
