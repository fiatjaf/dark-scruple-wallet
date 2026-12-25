//! Addresses

use rune::{Cx, El, Share, row, text};

use crate::{icons, state::App, theme::*, widgets::*};

pub fn address_card(address: &str) -> El {
    let to_copy = address.to_owned();
    let to_share = address.to_owned();
    let round = |icon, label: &str| {
        row()
            .key(label.to_owned())
            .role("button")
            .label(label.to_owned())
            .focusable(true)
            .grow(1.0)
            .flex_basis(0.0)
            .h(46.0)
            .center()
            .gap(8.0)
            .radius(23.0)
            .fill(SURFACE_HOVER)
            .press_scale(0.97)
            .child(icons::icon(icon, 18.0, TEXT))
            .child(
                text(label.to_owned())
                    .font(STRONG)
                    .color(TEXT)
                    .a11y_hidden(),
            )
    };
    let mut buttons =
        row()
            .w_full()
            .gap(10.0)
            .child(round(&icons::COPY, "Copy").on_press(
                move |app: &mut App, tx: &mut rune::Tx| app.copy(tx, &to_copy),
            ));
    if cfg!(target_os = "android") {
        buttons = buttons.child(round(&icons::SHARE, "Share").on_press(
            move |_: &mut App, tx: &mut rune::Tx| {
                let share = Share::new().text(to_share.clone());
                tx.share(share, "Share", |_: &mut App, _, _| ());
            },
        ));
    }
    card()
        .key("address-card")
        .items_center()
        .gap(18.0)
        .child(qr(address))
        .child(
            text(address.to_owned())
                .key("address")
                .font(MONO)
                .color(TEXT)
                .wrap_anywhere()
                .w_full()
                .selectable(true),
        )
        .child(buttons)
}

pub fn receive(app: &App, cx: &Cx<App>) -> El {
    let body = [
        address_card(&app.snapshot.address),
        small(
            "Payments to this address are private. You can give everybody \
             another address, so that they cannot tell that they pay the same \
             wallet.",
            DIM,
        ),
    ];
    let action = match app.busy {
        Some(busy) => working(busy),
        None => secondary("Use another address", |app, _| app.new_address()),
    };
    page(
        cx,
        "Receive",
        body.into_iter().chain(app.error.as_ref().map(error)),
        [action],
    )
}
