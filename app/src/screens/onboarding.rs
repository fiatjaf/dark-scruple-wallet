//! Before there is a wallet

use rune::{Cx, El, col, text, text_input};

use crate::{
    icons,
    state::{App, Screen},
    theme::*,
    widgets::*,
};

/// If the phrase could not be stored safely, offer to store it anyway
fn unsaved(app: &App) -> Option<El> {
    app.unsaved.as_ref()?;
    Some(
        card()
            .key("unsaved")
            .child(small(
                "This system has no working keyring. The wallet can keep its \
                 recovery phrase in a file instead. The file is not encrypted: \
                 whoever can read your files can take your funds.",
                DIM,
            ))
            .child(dangerous("Use a file anyway", |app, _| app.save_in_file())),
    )
}

pub fn welcome(app: &App, cx: &Cx<App>) -> El {
    let mut actions = col().w_full().gap(10.0).px(EDGE).pb(20.0);
    actions = actions
        .children(app.error.as_ref().map(error))
        .children(unsaved(app));
    actions = match app.busy {
        Some(busy) => actions.child(working(busy)),
        None => actions
            .child(primary("Create a new wallet", |app, _| app.create_wallet()))
            .child(secondary("Restore a wallet", |app, _| {
                app.open(Screen::Restore)
            }))
            .child(
                centered(link("Choose a server", |app, _| app.open_server()))
                    .pt(10.0),
            ),
    };
    frame(cx)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .center()
                .gap(14.0)
                .px(EDGE)
                .child(icons::icon(&icons::LOGO, 104.0, VERDIGRIS))
                .child(text("Dark Scruple").font(TITLE).color(TEXT))
                .child(text("Money that nobody watches").font(BODY).color(DIM)),
        )
        .child(actions)
}

pub fn broken(cx: &Cx<App>, err: &str) -> El {
    frame(cx).center().gap(18.0).px(EDGE).children([
        text("The wallet does not open").font(TITLE).color(TEXT),
        error(err),
        small(
            "If your keyring is locked, unlock it and try again. Your funds \
             are safe as long as you have the recovery phrase.",
            DIM,
        ),
        primary("Try again", |app, _| app.load()),
    ])
}

pub fn restore(app: &App, cx: &Cx<App>) -> El {
    // Keyboards suggest and learn words, even if asked not to, unless the field
    // is a secret like a password. The words stay visible to check them.
    let phrase = text_input(&app.restore_phrase, BODY)
        .secure()
        .revealed(true)
        .key("phrase")
        .label("Recovery phrase")
        .autocorrect(false)
        .autocapitalize(rune::Autocapitalize::None)
        .placeholder("abandon ability able …", FAINT)
        .color(TEXT)
        .w_full()
        .min_h(130.0)
        .padding(14.0)
        .radius(12.0)
        .fill(SURFACE)
        .border(1.0, LINE)
        .on_edit(|app: &mut App| &mut app.restore_phrase);
    let body = [
        paragraph(
            "Enter the 24 words of the recovery phrase, in order. Phrases of \
             the dark scruple node work as well.",
            DIM,
        ),
        labelled("Recovery phrase", None, phrase),
        labelled(
            "When was the wallet created? (optional)",
            None,
            field(
                "birthday",
                "Creation date or block height",
                "2026-12-24, or a block height",
                &app.restore_birthday,
                |app| &mut app.restore_birthday,
            ),
        ),
        small(
            "Older blocks are skipped, which saves time. If you are not sure, \
             choose an earlier date, or leave this empty.",
            FAINT,
        ),
    ];
    let body = body
        .into_iter()
        .chain(app.error.as_ref().map(error))
        .chain(unsaved(app));
    let action = match app.busy {
        Some(busy) => working(busy),
        None => primary("Restore", |app, _| app.restore_wallet()),
    };
    page(cx, "Restore a wallet", body, [action])
}
