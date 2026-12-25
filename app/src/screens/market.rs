//! Swaps of coins and sats with other people

use dsw_core::{Amount, TICKER};
use dsw_swap::{FEE, Offer, Role, Side, Status, Summary};
use rune::{Cx, El, col, el, row, text};

use crate::{
    format::{ago, coins, date_time, price, sats},
    icons,
    state::{App, Screen},
    theme::*,
    widgets::*,
};

const KEEP_OPEN: &str = "Keep the app open until a swap is finished. If it stays closed for hours, \
     you can lose what you swap.";

fn amount(grains: u64) -> String {
    coins(Amount::from_grains(grains))
}

fn heading(label: &str) -> El {
    text(label.to_owned())
        .font(HEADING)
        .color(TEXT)
        .role("heading")
}

/// Something with two lines at the left, and an amount at the right
fn line(
    key: String,
    title: String,
    detail: String,
    value: String,
    on_press: impl Fn(&mut App) + 'static,
) -> El {
    row()
        .key(key)
        .role("button")
        .label(format!("{title}, {value}"))
        .focusable(true)
        .w_full()
        .min_h(64.0)
        .px(14.0)
        .py(10.0)
        .gap(12.0)
        .center_y()
        .radius(14.0)
        .fill(SURFACE)
        .hover(SURFACE_HOVER)
        .on_press(on_press)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .child(text(title).font(STRONG).color(TEXT).max_lines(1))
                .child(text(detail).font(SMALL).color(DIM).max_lines(1)),
        )
        .child(text(value).font(STRONG).color(TEXT))
        .child(icons::icon(&icons::NEXT, 16.0, FAINT))
}

fn section(label: &str, rows: impl IntoIterator<Item = El>) -> El {
    col().w_full().gap(8.0).child(heading(label)).children(rows)
}

fn offer_row(offer: &Offer) -> El {
    let title = match offer.side {
        Side::Sell => format!("Buy {}", amount(offer.grains)),
        Side::Buy => format!("Sell {}", amount(offer.grains)),
    };
    let to_take = offer.clone();
    line(
        offer.pubkey.clone(),
        title,
        price(offer.price()),
        sats(offer.sats),
        move |app| app.open(Screen::Take(to_take.clone())),
    )
}

fn own_offer(app: &App, offer: &Offer) -> El {
    let title = match offer.side {
        Side::Sell => format!("You sell {}", amount(offer.grains)),
        Side::Buy => format!("You buy {}", amount(offer.grains)),
    };
    let mut content = card()
        .key("own-offer")
        .child(fact(&title, sats(offer.sats)))
        .child(small(
            "Others see it for as long as this app is open. The swap starts \
             by itself when somebody takes it.",
            DIM,
        ));
    if app.busy.is_none() && app.market.negotiation.is_none() {
        content = content
            .child(link("Remove the offer", |app, _| app.remove_offer()));
    }
    content
}

pub fn market(app: &App, cx: &Cx<App>) -> El {
    let market = &app.market;
    let mut body = Vec::new();
    if let Some(negotiation) = &market.negotiation {
        body.push(working(negotiation.step));
    }
    body.extend(app.swap_error.as_ref().map(error));
    body.extend(app.error.as_ref().map(error));
    if let Some(err) = &market.market_error {
        body.push(error(format!("The market has a problem: {err}")));
    }
    if !market.swaps.is_empty() {
        let rows = market.swaps.iter().take(20).map(|swap| {
            let id = swap.id.clone();
            line(
                swap.id.clone(),
                status(swap).to_owned(),
                format!("{} · {}", summary(swap), ago(swap.created)),
                String::new(),
                move |app| app.open(Screen::Swap(id.clone())),
            )
        });
        body.push(section("Your swaps", rows));
    }
    if let Some(offer) = &market.own_offer {
        body.push(section("Your offer", [own_offer(app, offer)]));
    }
    let offers = if market.offers.is_empty() {
        let explain = if market.is_online {
            "There are no offers now. Make one, and leave the app open."
        } else {
            "Connecting to the market…"
        };
        section("Offers", [paragraph(explain, DIM)])
    } else {
        section("Offers", market.offers.iter().take(200).map(offer_row))
    };
    body.push(offers);
    body.push(small(KEEP_OPEN, FAINT));
    let action = match app.busy {
        Some(busy) => working(busy),
        None => primary("Make an offer", |app, _| {
            app.open_sats(Screen::NewOffer);
        }),
    };
    page(cx, "Swap", body, [action])
}

fn choice(label: &str, side: Side, chosen: Side) -> El {
    let is_chosen = side == chosen;
    row()
        .key(label.to_owned())
        .role("button")
        .label(if is_chosen {
            format!("{label}, chosen")
        } else {
            label.to_owned()
        })
        .focusable(true)
        .grow(1.0)
        .flex_basis(0.0)
        .h(44.0)
        .center()
        .radius(12.0)
        .fill(if is_chosen { VERDIGRIS_DEEP } else { SURFACE })
        .on_press(move |app: &mut App| app.swap.side = side)
        .child(
            text(label.to_owned())
                .font(STRONG)
                .color(if is_chosen { TEXT } else { DIM })
                .a11y_hidden(),
        )
}

pub fn new_offer(app: &App, cx: &Cx<App>) -> El {
    let form = &app.swap;
    let price = app
        .parse_offer()
        .map(|(coins, sats)| {
            price(sats as f64 / (coins.to_grains() as f64 / 1e8))
        })
        .unwrap_or("Enter both amounts to see the price".to_owned());
    let lightning = app.market.lightning.unwrap_or_default();
    let have = match form.side {
        Side::Sell => {
            format!(
                "You have {} {TICKER} that can be spent. Fees are {}.",
                app.amount(app.snapshot.balance.spendable),
                amount(2 * FEE.to_grains()),
            )
        }
        Side::Buy => format!(
            "You have {}. Paying costs a small fee on top.",
            app.sats(lightning.available)
        ),
    };
    let mut body = vec![
        row()
            .w_full()
            .gap(10.0)
            .child(choice("Sell coins", Side::Sell, form.side))
            .child(choice("Buy coins", Side::Buy, form.side)),
        labelled(
            &format!("Amount in {TICKER}"),
            None,
            field("coins", "Amount of coins", "0", &form.coins, |app| {
                &mut app.swap.coins
            })
            .input_mode(rune::InputMode::Decimal),
        ),
        labelled(
            "For how many sats",
            None,
            field("sats", "Amount of sats", "0", &form.sats, |app| {
                &mut app.swap.sats
            })
            .input_mode(rune::InputMode::Decimal),
        ),
        small(price, DIM),
        small(have, FAINT),
        small(
            "The amounts of offers are public. Somebody can take the whole \
             offer, but not a part of it.",
            FAINT,
        ),
    ];
    if app.market.own_offer.is_some() {
        body.push(small("This replaces your other offer.", RUST));
    }
    body.extend(app.error.as_ref().map(error));
    let action = match app.busy {
        Some(busy) => working(busy),
        None => primary("Publish the offer", |app, tx| {
            app.confirm_presence(tx, "Publish the offer", |app| {
                app.make_offer()
            })
        }),
    };
    page(cx, "Make an offer", body, [action])
}

fn headline(label: &str, value: String) -> El {
    col()
        .w_full()
        .items_center()
        .gap(6.0)
        .py(18.0)
        .child(text(label.to_owned()).font(BODY).color(DIM))
        .child(text(value).font(TITLE).color(TEXT))
}

pub fn take(app: &App, cx: &Cx<App>, offer: &Offer) -> El {
    // The maker sells, so whoever takes it buys
    let is_buying = offer.side == Side::Sell;
    let (label, give) = if is_buying {
        ("Buy", sats(offer.sats))
    } else {
        ("Sell", amount(offer.grains))
    };
    let get = if is_buying {
        amount(offer.grains)
    } else {
        sats(offer.sats)
    };
    let fees = if is_buying {
        "A small Lightning fee".to_owned()
    } else {
        amount(2 * FEE.to_grains())
    };
    let mut body = vec![
        headline("You get", get),
        card()
            .child(fact("You pay", give))
            .child(fact("Price", price(offer.price())))
            .child(fact("Fees", fees)),
        paragraph(
            "The coins go into an escrow that needs both wallets, and are \
             paid out when the Lightning payment arrives. If it never does, \
             they go back to the seller after some hours.",
            DIM,
        ),
        small(KEEP_OPEN, RUST),
    ];
    let is_gone = !app.market.offers.contains(offer);
    if is_gone {
        body.push(error("The offer is gone."));
    }
    body.extend(app.error.as_ref().map(error));
    let action = if is_gone {
        secondary("Look at others", |app, _| app.back())
    } else if app.market.negotiation.is_some() {
        working("Another swap is starting")
    } else {
        let offer = offer.clone();
        primary(label, move |app, tx| {
            let offer = offer.clone();
            app.confirm_presence(tx, "Confirm the swap", move |app| {
                app.take_offer(offer)
            })
        })
    };
    page(cx, "Take an offer", body, [action])
}

fn summary(swap: &Summary) -> String {
    let (coins, sats) = (amount(swap.grains), sats(swap.sats));
    match swap.role {
        Role::Seller => format!("{coins} for {sats}"),
        Role::Buyer => format!("{sats} for {coins}"),
    }
}

fn status(swap: &Summary) -> &'static str {
    match swap.status {
        Status::Funding => "Paying the escrow",
        Status::Funded => "Waiting for the sats",
        Status::Paid => "Sold",
        Status::Refunding => "Getting the coins back",
        Status::Refunded => "The coins came back",
        Status::Aborted => "Did not start",
        Status::Waiting => "Waiting for the escrow",
        Status::Paying => "Paying the sats",
        Status::Claiming => "Getting the coins",
        Status::Done => "Bought",
        Status::Failed => "The payment failed",
        Status::Expired => "The seller did not pay in time",
        Status::Released => "The seller cancelled",
    }
}

fn explanation(swap: &Summary) -> &'static str {
    match swap.status {
        Status::Funding => "Your coins go into the escrow with the next block.",
        Status::Funded => {
            "The buyer pays once the escrow has a few confirmations. If they \
             never do, your coins come back by themselves after the timeout."
        }
        Status::Paid => "You were paid over Lightning.",
        Status::Refunding => "The transaction waits for a block.",
        Status::Refunded => "Nobody paid, so you got the escrow back.",
        Status::Aborted => {
            "The escrow could not be paid in time. Your coins were not spent."
        }
        Status::Waiting => {
            "Your wallet pays by itself once the escrow has a few \
             confirmations."
        }
        Status::Paying => "The Lightning payment is on its way.",
        Status::Claiming => {
            "You paid, and the coins arrive with the next block. Do not close \
             the app before that."
        }
        Status::Done => "The coins are yours.",
        Status::Failed | Status::Expired | Status::Released => {
            "You did not spend anything."
        }
    }
}

pub fn swap(app: &App, cx: &Cx<App>, id: &str) -> El {
    let Some(swap) = app.swap(id) else {
        return page(cx, "Swap", [], []);
    };
    let (give, get) = match swap.role {
        Role::Seller => (amount(swap.grains), sats(swap.sats)),
        Role::Buyer => (sats(swap.sats), amount(swap.grains)),
    };
    let mut facts = card()
        .child(fact("You give", give))
        .child(fact("You get", get))
        .child(fact("Started", date_time(swap.created)));
    if !swap.status.is_final() {
        let blocks = app
            .snapshot
            .height
            .map(|height| swap.timeout.saturating_sub(height));
        facts = facts.child(fact(
            "Timeout",
            match blocks {
                Some(blocks) => format!("in {blocks} blocks"),
                None => format!("at block {}", swap.timeout),
            },
        ));
    }
    if let Some(funding) = &swap.funding {
        facts = facts.child(fact("Into the escrow", funding.to_string()));
    }
    if let Some(last) = &swap.last {
        facts = facts.child(fact("Out of the escrow", last.to_string()));
    }
    let mut body = vec![
        col()
            .w_full()
            .items_center()
            .gap(6.0)
            .py(14.0)
            .child(text(status(swap)).font(TITLE).color(TEXT)),
        paragraph(explanation(swap), DIM),
        facts,
        el(),
    ];
    if let Some(err) = &swap.error {
        body.push(error(format!("{err}. The wallet keeps trying.")));
    }
    if !swap.status.is_final() {
        body.push(small(KEEP_OPEN, RUST));
    }
    body.extend(app.error.as_ref().map(error));
    let action = match app.busy {
        Some(busy) => Some(working(busy)),
        None if swap.status == Status::Funded => {
            let id = swap.id.clone();
            Some(secondary("Ask the buyer to cancel", move |app, _| {
                app.cancel_swap(id.clone())
            }))
        }
        None => None,
    };
    page(cx, "Swap", body, action)
}
