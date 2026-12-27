//! What each screen shows

mod home;
mod manage;
#[cfg(feature = "swap")]
mod market;
mod onboarding;
mod pay;
mod receive;
#[cfg(feature = "swap")]
mod sats;

use rune::{Cx, El, col, el, row, text};

use crate::{
    icons,
    state::{App, Phase, Screen},
    theme::*,
    widgets::{fade, spinner},
};

pub fn view(app: &App, cx: &mut Cx<App>) -> El {
    let (key, content) = match (&app.phase, app.screen()) {
        (Phase::Loading, _) => ("loading".to_owned(), loading()),
        (Phase::Broken(err), _) => {
            ("broken".to_owned(), onboarding::broken(cx, err))
        }
        (phase, Some(screen)) => (
            format!("{}-{screen:?}", app.screens.len()),
            match screen {
                Screen::Restore => onboarding::restore(app, cx),
                Screen::Activity => home::all_activity(app, cx),
                Screen::Detail(id) => home::detail(app, cx, id),
                Screen::Receive => receive::receive(app, cx),
                Screen::Pay => pay::form(app, cx),
                Screen::Review => pay::review(app, cx),
                Screen::Sent => pay::sent(app, cx),
                #[cfg(feature = "swap")]
                Screen::Market => market::market(app, cx),
                #[cfg(feature = "swap")]
                Screen::NewOffer => market::new_offer(app, cx),
                #[cfg(feature = "swap")]
                Screen::Take(offer) => market::take(app, cx, offer),
                #[cfg(feature = "swap")]
                Screen::Swap(id) => market::swap(app, cx, id),
                #[cfg(feature = "swap")]
                Screen::Sats => sats::sats(app, cx),
                #[cfg(feature = "swap")]
                Screen::ReceiveSats => sats::receive(app, cx),
                #[cfg(feature = "swap")]
                Screen::SendSats => sats::send(app, cx),
                Screen::More => manage::more(app, cx),
                Screen::Server => {
                    manage::server(app, cx, *phase == Phase::Open)
                }
                Screen::Phrase => manage::phrase(app, cx),
                Screen::About => manage::about(app, cx),
                Screen::Delete => manage::delete(app, cx),
            },
        ),
        (Phase::Welcome, None) => {
            ("welcome".to_owned(), onboarding::welcome(app, cx))
        }
        (Phase::Open, None) => ("home".to_owned(), home::home(app, cx)),
    };
    let (transition, motion) = fade();
    let screen = col()
        .key(key)
        .w_full()
        .h_full()
        .items_center()
        .child(content)
        .transition(transition)
        .transition_motion(
            motion,
            rune::Curve::tween(0.0, rune::Easing::EASE_OUT),
        );
    let mut root = el().w_full().h_full().fill(BG).child(screen);
    if let Some((message, _)) = &app.toast {
        root = root.child(toast(cx, message));
    }
    root
}

fn loading() -> El {
    col()
        .w_full()
        .h_full()
        .center()
        .gap(20.0)
        .child(icons::icon(&icons::LOGO, 72.0, VERDIGRIS))
        .child(spinner(20.0, DIM))
}

fn toast(cx: &Cx<App>, message: &str) -> El {
    let bottom = cx.safe_area()[2].max(cx.keyboard_inset()) + 96.0;
    row()
        .key("toast-layer")
        .pin(Some(0.0), None, Some(0.0), Some(bottom))
        .justify_center()
        .child(
            row()
                .key("toast")
                .role("status")
                .h(40.0)
                .px(18.0)
                .center()
                .radius(20.0)
                .fill(TEXT)
                .transition(fade().0)
                .child(text(message.to_owned()).font(STRONG).color(BG)),
        )
}
