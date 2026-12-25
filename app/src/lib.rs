//! A light wallet for dark scruple, for desktops and Android.

mod demo;
mod format;
mod icons;
mod screens;
mod state;
#[cfg(test)]
mod tests;
mod theme;
mod vault;
mod widgets;

use rune::{AppSpec, Key};
use state::App;

fn spec() -> AppSpec<App> {
    AppSpec {
        min_size: Some((360.0, 640.0)),
        scenes: demo::SCENES,
        setup: Some(App::setup),
        poll: Some(App::poll),
        on_key: Some(|app, event, _| {
            // Android's back button arrives as Escape
            let handles = event.key == Key::Escape && !app.screens.is_empty();
            if handles {
                app.back();
            }
            handles
        }),
        ..AppSpec::new("Dark Scruple", (420.0, 820.0), App::new, screens::view)
    }
}

pub fn start() {
    // Screenshots would keep the recovery phrase, and other apps could record it.
    rune::App::new(spec())
        .exclude_from_capture(
            cfg!(target_os = "android")
                && option_env!("DSW_ALLOW_SCREENSHOTS").is_none(),
        )
        .run();
}

#[cfg(target_os = "android")]
rune::android_main!(start);
