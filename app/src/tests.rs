//! Draws every screen without a window, and uses some of them.

use rune::{Env, Key, KeyEvent, Mods, Runtime};

use crate::{
    demo::SCENES,
    screens,
    state::{App, Phase, Screen},
};

const PHONE: (f32, f32) = (360.0, 720.0);

fn scene(name: &str) -> Runtime<App> {
    let (_, set_up) = SCENES
        .iter()
        .find(|(scene, _)| *scene == name)
        .expect("no such scene");
    let mut app = App::new();
    set_up(&mut app);
    let mut runtime =
        Runtime::new(app, screens::view, PHONE, Env::new(true, 2.0));
    runtime.set_safe_area([30.0, 0.0, 20.0, 0.0]);
    runtime.frame(0.0);
    runtime.frame(1.0);
    runtime
}

fn tap(runtime: &mut Runtime<App>, key: &str) {
    let (x, y) = runtime.find(key).unwrap_or_else(|| panic!("no `{key}`"));
    assert!(
        (0.0..PHONE.0).contains(&x) && (0.0..PHONE.1).contains(&y),
        "`{key}` is outside of the screen, at {x}, {y}"
    );
    runtime.pointer_down(x, y);
    runtime.pointer_up(x, y);
    runtime.frame(2.0);
    runtime.frame(3.0);
}

#[test]
fn all_scenes_can_be_drawn() {
    for (name, _) in SCENES {
        println!("{name}");
        scene(name);
    }
}

#[test]
fn buttons_open_screens() {
    for (key, screen) in [
        ("Receive", Screen::Receive),
        ("Send", Screen::Pay),
        #[cfg(feature = "swap")]
        ("Swap", Screen::Market),
        #[cfg(feature = "swap")]
        ("Sats", Screen::Sats),
        ("More", Screen::More),
        ("See all", Screen::Activity),
    ] {
        let mut runtime = scene("home");
        tap(&mut runtime, key);
        assert_eq!(runtime.state.screen(), Some(&screen));
        tap(&mut runtime, "Back");
        assert_eq!(runtime.state.screen(), None);
    }
}

#[test]
fn balances_can_be_hidden() {
    let mut runtime = scene("home");
    tap(&mut runtime, "Hide balances");
    assert!(runtime.state.settings.hide_balances);
    tap(&mut runtime, "Show balances");
    assert!(!runtime.state.settings.hide_balances);
}

#[test]
fn payments_are_checked() {
    let mut runtime = scene("send");
    for (address, amount, problem) in [
        ("", "1", "Enter an address"),
        ("nonsense", "1", "This is not a dark scruple address"),
        (include_str!("demo-address.txt"), "", "Enter an amount"),
        (include_str!("demo-address.txt"), "0", "Enter an amount"),
        (include_str!("demo-address.txt"), "x", "The amount is"),
    ] {
        runtime.state.pay.address = rune::TextEdit::new(address);
        runtime.state.pay.amount = rune::TextEdit::new(amount);
        tap(&mut runtime, "Review");
        let error = runtime.state.error.clone().unwrap_or_default();
        assert!(error.starts_with(problem), "{address} {amount}: {error}");
    }
    tap(&mut runtime, "Max");
    assert_eq!(runtime.state.pay.amount.text, "12.51233067");
}

#[cfg(feature = "swap")]
#[test]
fn offers_can_be_looked_at() {
    let mut runtime = scene("market");
    let offer = runtime.state.market.offers[0].clone();
    tap(&mut runtime, &offer.pubkey);
    assert_eq!(runtime.state.screen(), Some(&Screen::Take(offer)));
    assert!(runtime.find("Buy").is_some());
    // Taken by somebody else in the meantime
    assert!(scene("take-gone").find("Buy").is_none());
}

#[cfg(feature = "swap")]
#[test]
fn offers_are_checked() {
    let mut runtime = scene("new-offer");
    for (coins, sats, problem) in [
        ("", "1", "Enter an amount"),
        ("0", "1", "Enter an amount"),
        ("1", "", "Enter a whole number"),
        ("1", "0", "Enter a whole number"),
        ("1", "1.5", "Enter a whole number"),
    ] {
        runtime.state.swap.coins = rune::TextEdit::new(coins);
        runtime.state.swap.sats = rune::TextEdit::new(sats);
        tap(&mut runtime, "Publish the offer");
        let error = runtime.state.error.clone().unwrap_or_default();
        assert!(error.starts_with(problem), "{coins} {sats}: {error}");
    }
    tap(&mut runtime, "Buy coins");
    assert_eq!(runtime.state.swap.side, dsw_swap::Side::Buy);
}

#[test]
fn back_leaves_one_screen_at_a_time() {
    let mut runtime = rune::App::new(crate::spec())
        .headless_runtime(PHONE, Env::new(true, 2.0));
    runtime.state = App::new();
    runtime.state.phase = Phase::Welcome;
    runtime.state.open(Screen::Restore);
    runtime.frame(0.0);
    let escape = || KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    };
    runtime.key(escape());
    runtime.frame(1.0);
    assert_eq!(runtime.state.screen(), None);
}

#[test]
fn wrong_phrases_are_explained() {
    let runtime = scene("restore");
    let error = runtime.state.error.clone().unwrap();
    assert!(error.contains("abillity"), "{error}");
}
