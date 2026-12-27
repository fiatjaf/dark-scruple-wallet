//! What the app knows, and what it can do. Whatever blocks runs on another
//! thread, and returns as a job for the thread of the user interface.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::Duration,
};

use anyhow::Context as _;
use dsw_core::{
    Amount, ShieldedAddress, Txid,
    client::Birthday,
    engine::{Activity, Engine, Snapshot, Submission, unix_time},
    keys::{self, Keys},
    settings::{Settings, normalize_server},
    wallet::Order,
};
#[cfg(feature = "swap")]
use dsw_swap::{Offer, Side, Summary, Swaps};
use rune::{TextEdit, Tx, UserPresenceError, UserPresenceOptions, Waker};

use crate::{
    format::parse_birthday,
    vault::{self, Phrase},
};

pub const APP_ID: &str = "dark-scruple-wallet";

/// How long a copied recovery phrase stays in the clipboard
const PHRASE_IN_CLIPBOARD: Duration = Duration::from_secs(60);
const TOAST_SECONDS: f64 = 2.5;

type Job = Box<dyn FnOnce(&mut App) + Send>;

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    /// Looking for a recovery phrase
    Loading,
    /// There is no wallet
    Welcome,
    Open,
    /// There is a wallet, but it cannot be opened
    Broken(String),
}

/// Screens above the first one
#[derive(Clone, Debug, PartialEq)]
pub enum Screen {
    Restore,
    Activity,
    Detail(String),
    Receive,
    Pay,
    Review,
    Sent,
    #[cfg(feature = "swap")]
    Market,
    #[cfg(feature = "swap")]
    NewOffer,
    #[cfg(feature = "swap")]
    /// Taking the offer of somebody else
    Take(Offer),
    #[cfg(feature = "swap")]
    Swap(String),
    #[cfg(feature = "swap")]
    Sats,
    #[cfg(feature = "swap")]
    ReceiveSats,
    #[cfg(feature = "swap")]
    SendSats,
    More,
    Server,
    Phrase,
    About,
    Delete,
}

#[derive(Default)]
pub struct PayForm {
    pub address: TextEdit,
    pub amount: TextEdit,
    pub order: Order,
    pub amount_value: Amount,
    pub fee: Amount,
    pub sent: Option<(Txid, Submission)>,
}

/// Swaps, and the sats that they are paid with
#[cfg(feature = "swap")]
pub struct SwapForm {
    pub side: Side,
    pub coins: TextEdit,
    pub sats: TextEdit,
    /// What to pay with sats
    pub payment: TextEdit,
    /// An invoice, or an address
    pub to_show: Option<String>,
}

#[cfg(feature = "swap")]
impl Default for SwapForm {
    fn default() -> Self {
        Self {
            side: Side::Sell,
            coins: TextEdit::new(""),
            sats: TextEdit::new(""),
            payment: TextEdit::new(""),
            to_show: None,
        }
    }
}

/// What works on an open wallet
struct Wallet {
    engine: Arc<Engine>,
    #[cfg(feature = "swap")]
    swaps: Arc<Swaps>,
}

pub struct App {
    /// `None` when showing made-up data
    pub dir: Option<PathBuf>,
    pub settings: Settings,
    pub phase: Phase,
    pub screens: Vec<Screen>,
    pub engine: Option<Arc<Engine>>,
    pub snapshot: Arc<Snapshot>,
    #[cfg(feature = "swap")]
    pub swaps: Option<Arc<Swaps>>,
    #[cfg(feature = "swap")]
    pub market: Arc<dsw_swap::Snapshot>,
    /// What the user is waiting for
    pub busy: Option<&'static str>,
    pub error: Option<String>,
    pub toast: Option<(String, Option<f64>)>,
    pub pay: PayForm,
    #[cfg(feature = "swap")]
    pub swap: SwapForm,
    #[cfg(feature = "swap")]
    /// Why the last swap did not start
    pub swap_error: Option<String>,
    pub restore_phrase: TextEdit,
    pub restore_birthday: TextEdit,
    pub server: TextEdit,
    /// While it is shown
    pub phrase: Option<Phrase>,
    /// Could not be stored safely, so the user has to decide
    pub unsaved: Option<(Phrase, Option<Birthday>, bool)>,
    waker: Option<Waker>,
    jobs: (mpsc::Sender<Job>, mpsc::Receiver<Job>),
}

fn data_dir() -> Option<PathBuf> {
    rune::dirs::AppDirs::new(APP_ID).map(|dirs| dirs.data().to_owned())
}

/// Open the wallet, or create it from a phrase that is new to this device
fn open_wallet(
    dir: &Path,
    phrase: &Phrase,
    settings: &Settings,
    is_new: bool,
    waker: Option<Waker>,
) -> anyhow::Result<Wallet> {
    let wallet_dir = dir.join("wallet");
    // Data of a wallet whose phrase is gone. Do not delete it, though.
    if is_new && wallet_dir.exists() {
        let old = dir.join(format!("wallet-old-{}", unix_time()));
        std::fs::rename(&wallet_dir, old)?;
    }
    let wake = move || {
        if let Some(waker) = &waker {
            waker();
        }
    };
    let engine = Arc::new(Engine::start(
        &wallet_dir,
        Keys::from_phrase(phrase)?,
        &settings.server,
        settings.birthday.unwrap_or(Birthday::Height(0)),
        wake.clone(),
    )?);
    #[cfg(feature = "swap")]
    let swaps = Swaps::start(engine.clone(), &wallet_dir, phrase, wake)
        .inspect_err(|_| engine.shutdown())?;
    Ok(Wallet {
        engine,
        #[cfg(feature = "swap")]
        swaps: Arc::new(swaps),
    })
}

fn parse_coins(input: &str) -> anyhow::Result<Amount> {
    let input = input.trim().replace(',', ".");
    anyhow::ensure!(!input.is_empty(), "Enter an amount");
    let amount: Amount = input
        .parse()
        .map_err(|err| anyhow::anyhow!("The amount is {err}"))?;
    anyhow::ensure!(amount > Amount::ZERO, "Enter an amount");
    Ok(amount)
}

#[cfg(feature = "swap")]
fn parse_sats(input: &str) -> anyhow::Result<u64> {
    let digits = input.trim().replace([',', ' '], "");
    digits
        .parse()
        .ok()
        .filter(|sats| *sats > 0)
        .context("Enter a whole number of sats")
}

impl App {
    pub fn new() -> Self {
        Self {
            dir: None,
            settings: Settings::default(),
            phase: Phase::Loading,
            screens: Vec::new(),
            engine: None,
            snapshot: Arc::default(),
            #[cfg(feature = "swap")]
            swaps: None,
            #[cfg(feature = "swap")]
            market: Arc::default(),
            busy: None,
            error: None,
            toast: None,
            pay: PayForm::default(),
            #[cfg(feature = "swap")]
            swap: SwapForm::default(),
            #[cfg(feature = "swap")]
            swap_error: None,
            restore_phrase: TextEdit::new(""),
            restore_birthday: TextEdit::new(""),
            server: TextEdit::new(""),
            phrase: None,
            unsaved: None,
            waker: None,
            jobs: mpsc::channel(),
        }
    }

    /// Called once there is a window
    pub fn setup(&mut self, waker: Waker) {
        self.waker = Some(waker);
        // Scenes start with another phase
        if self.phase == Phase::Loading {
            self.load();
        }
    }

    pub fn load(&mut self) {
        let Some(dir) = self.dir.clone().or_else(data_dir) else {
            self.phase =
                Phase::Broken("There is no place for the wallet".to_owned());
            return;
        };
        self.dir = Some(dir.clone());
        self.phase = Phase::Loading;
        let waker = self.waker.clone();
        self.spawn(
            move || {
                let settings = Settings::load(&dir)?;
                let wallet = match vault::load(&dir)? {
                    Some(phrase) => Some(open_wallet(
                        &dir, &phrase, &settings, false, waker,
                    )?),
                    None => None,
                };
                Ok((settings, wallet))
            },
            |app, result: anyhow::Result<_>| match result {
                Ok((settings, wallet)) => {
                    app.settings = settings;
                    app.opened(wallet);
                }
                Err(err) => app.phase = Phase::Broken(format!("{err:#}")),
            },
        );
    }

    fn opened(&mut self, wallet: Option<Wallet>) {
        self.phase = match &wallet {
            Some(_) => Phase::Open,
            None => Phase::Welcome,
        };
        #[cfg(feature = "swap")]
        {
            self.swaps = wallet.as_ref().map(|wallet| wallet.swaps.clone());
        }
        self.engine = wallet.map(|wallet| wallet.engine);
        self.refresh();
    }

    fn refresh(&mut self) -> bool {
        let Some(engine) = &self.engine else {
            return false;
        };
        let snapshot = engine.snapshot();
        #[cfg_attr(not(feature = "swap"), allow(unused_mut))]
        let mut is_new = !Arc::ptr_eq(&snapshot, &self.snapshot);
        self.snapshot = snapshot;
        #[cfg(feature = "swap")]
        if let Some(swaps) = &self.swaps {
            let market = swaps.snapshot();
            is_new |= !Arc::ptr_eq(&market, &self.market);
            self.market = market;
        }
        is_new
    }

    /// Called before every frame. Returns whether anything changed.
    pub fn poll(&mut self, now: f64, tx: &mut Tx) -> bool {
        let mut changed = self.refresh();
        while let Ok(job) = self.jobs.1.try_recv() {
            job(self);
            changed = true;
        }
        if let Some((_, until)) = &mut self.toast {
            let until = *until.get_or_insert(now + TOAST_SECONDS);
            if now >= until {
                self.toast = None;
                changed = true;
            } else {
                tx.wake_at(until);
            }
        }
        changed
    }

    /// Run `work` on another thread, then `done` on this one
    fn spawn<T: Send + 'static>(
        &mut self,
        work: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut App, T) + Send + 'static,
    ) {
        let jobs = self.jobs.0.clone();
        let waker = self.waker.clone();
        let spawned = rune::task::spawn("wallet", move || {
            let result = work();
            let _closed = jobs.send(Box::new(move |app| done(app, result)));
            if let Some(waker) = waker {
                waker();
            }
        });
        if let Err(err) = spawned {
            self.busy = None;
            self.error = Some(err.to_string());
        }
    }

    /// Like [`Self::spawn`], but the user waits for it, and sees any error
    fn run<T: Send + 'static>(
        &mut self,
        what: &'static str,
        work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
        done: impl FnOnce(&mut App, T) + Send + 'static,
    ) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some(what);
        self.error = None;
        self.spawn(work, |app, result| {
            app.busy = None;
            match result {
                Ok(value) => done(app, value),
                Err(err) => app.error = Some(format!("{err:#}")),
            }
        });
    }

    pub fn screen(&self) -> Option<&Screen> {
        self.screens.last()
    }

    pub fn open(&mut self, screen: Screen) {
        self.error = None;
        self.screens.push(screen);
    }

    pub fn back(&mut self) {
        // Its result would appear on another screen
        if self.busy.is_some() {
            return;
        }
        self.error = None;
        self.unsaved = None;
        match self.screens.pop() {
            Some(Screen::Phrase) => self.phrase = None,
            Some(Screen::Restore) => self.restore_phrase = TextEdit::new(""),
            Some(Screen::Sent) => self.screens.clear(),
            _ => (),
        }
    }

    pub fn toast(&mut self, message: &str) {
        self.toast = Some((message.to_owned(), None));
    }

    pub fn copy(&mut self, tx: &mut Tx, value: &str) {
        tx.copy(value);
        self.toast("Copied");
    }

    fn save_settings(&mut self) {
        if let Some(dir) = &self.dir
            && let Err(err) = self.settings.save(dir)
        {
            self.error = Some(format!("Failed to save the settings: {err:#}"));
        }
    }

    pub fn create_wallet(&mut self) {
        let birthday = Some(Birthday::Time(unix_time()));
        self.add_wallet(keys::generate_phrase(), birthday, false);
    }

    pub fn restore_wallet(&mut self) {
        let phrase = keys::normalize_phrase(&self.restore_phrase.text);
        if let Err(err) = Keys::from_phrase(&phrase) {
            let wrong = phrase.split(' ').find(|word| !keys::is_word(word));
            self.error = Some(match wrong {
                Some(word) if !word.is_empty() => {
                    format!("“{word}” is not a word of a recovery phrase")
                }
                _ => err.to_string(),
            });
            return;
        }
        match parse_birthday(&self.restore_birthday.text) {
            Ok(birthday) => self.add_wallet(phrase, birthday, true),
            Err(err) => self.error = Some(err.to_owned()),
        }
    }

    fn add_wallet(
        &mut self,
        phrase: Phrase,
        birthday: Option<Birthday>,
        backed_up: bool,
    ) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some("Creating the wallet");
        self.error = None;
        let stored = phrase.clone();
        self.spawn(
            move || vault::save(&stored),
            move |app, result| {
                app.busy = None;
                match result {
                    Ok(()) => app.start_wallet(phrase, birthday, backed_up),
                    Err(err) => {
                        app.error = Some(format!("{err:#}"));
                        app.unsaved = Some((phrase, birthday, backed_up));
                    }
                }
            },
        );
    }

    /// The user agreed to do without a credential store
    pub fn save_in_file(&mut self) {
        let Some((phrase, birthday, backed_up)) = self.unsaved.take() else {
            return;
        };
        let Some(dir) = &self.dir else { return };
        match vault::save_in_file(dir, &phrase) {
            Ok(()) => self.start_wallet(phrase, birthday, backed_up),
            Err(err) => self.error = Some(format!("{err:#}")),
        }
    }

    fn start_wallet(
        &mut self,
        phrase: Phrase,
        birthday: Option<Birthday>,
        backed_up: bool,
    ) {
        let Some(dir) = self.dir.clone() else { return };
        self.settings.birthday = birthday;
        self.settings.backed_up = backed_up;
        self.save_settings();
        let settings = self.settings.clone();
        let waker = self.waker.clone();
        self.run(
            "Creating the wallet",
            move || open_wallet(&dir, &phrase, &settings, true, waker),
            |app, wallet| {
                app.restore_phrase = TextEdit::new("");
                app.restore_birthday = TextEdit::new("");
                app.screens.clear();
                app.opened(Some(wallet));
            },
        );
    }

    pub fn delete_wallet(&mut self) {
        let Some(dir) = self.dir.clone() else { return };
        #[cfg(feature = "swap")]
        if self.market.negotiation.is_some() {
            self.error = Some("Wait, a swap is starting".to_owned());
            return;
        }
        let engine = self.engine.clone();
        #[cfg(feature = "swap")]
        // Stops them, as nobody else has them while the app is busy
        let swaps = self.swaps.take();
        self.run(
            "Deleting the wallet",
            move || {
                #[cfg(feature = "swap")]
                drop(swaps);
                if let Some(engine) = &engine {
                    engine.shutdown();
                }
                // If this fails, then the wallet can still be opened again
                vault::delete(&dir)?;
                let wallet_dir = dir.join("wallet");
                if wallet_dir.exists() {
                    std::fs::remove_dir_all(wallet_dir)?;
                }
                Ok(())
            },
            |app, ()| {
                app.engine = None;
                app.snapshot = Arc::default();
                app.settings = Settings {
                    server: app.settings.server.clone(),
                    ..Settings::default()
                };
                app.save_settings();
                #[cfg(feature = "swap")]
                {
                    app.market = Arc::default();
                    app.swap = SwapForm::default();
                    app.swap_error = None;
                }
                app.screens.clear();
                app.phase = Phase::Welcome;
            },
        );
    }

    /// Ask for a fingerprint or the like first, where that is possible
    pub fn confirm_presence(
        &mut self,
        tx: &mut Tx,
        reason: &str,
        then: impl FnOnce(&mut App) + 'static,
    ) {
        if !cfg!(target_os = "android") {
            return then(self);
        }
        tx.request_user_presence(
            UserPresenceOptions::new(reason),
            |app: &mut App, result, _| match result {
                // A phone without a lock has nothing to ask for
                Ok(())
                | Err(
                    UserPresenceError::NotEnrolled
                    | UserPresenceError::Unavailable,
                ) => then(app),
                Err(UserPresenceError::Cancelled) => (),
                Err(err) => app.error = Some(err.to_string()),
            },
        );
    }

    pub fn show_phrase(&mut self) {
        let Some(dir) = self.dir.clone() else { return };
        self.run(
            "Reading the recovery phrase",
            move || {
                vault::load(&dir)?
                    .ok_or(anyhow::anyhow!("The recovery phrase is gone"))
            },
            |app, phrase| {
                app.phrase = Some(phrase);
                app.open(Screen::Phrase);
            },
        );
    }

    pub fn copy_phrase(&mut self, tx: &mut Tx) {
        if let Some(phrase) = &self.phrase {
            tx.copy_secret(phrase.as_str(), PHRASE_IN_CLIPBOARD);
            self.toast("Copied for one minute");
        }
    }

    pub fn finish_backup(&mut self) {
        self.settings.backed_up = true;
        self.save_settings();
        self.back();
    }

    pub fn toggle_balances(&mut self) {
        self.settings.hide_balances ^= true;
        self.save_settings();
    }

    pub fn new_address(&mut self) {
        if let Some(engine) = self.engine.clone() {
            self.run(
                "Creating an address",
                move || engine.new_address(),
                |app, _| app.toast("Old addresses keep working"),
            );
        }
    }

    pub fn start_payment(&mut self, address: &str) {
        self.pay = PayForm {
            address: TextEdit::new(address),
            ..PayForm::default()
        };
        self.open(Screen::Pay);
    }

    /// Fill in everything that can be spent
    pub fn pay_max(&mut self) {
        let max = self.snapshot.max_payment;
        self.pay.amount = TextEdit::new(if max == Amount::ZERO {
            String::new()
        } else {
            max.to_string()
        });
        self.error = None;
    }

    fn parse_payment(&self) -> anyhow::Result<(ShieldedAddress, Amount)> {
        let address = self.pay.address.text.trim();
        anyhow::ensure!(!address.is_empty(), "Enter an address");
        let receiver = address
            .parse()
            .ok()
            .context("This is not a dark scruple address")?;
        Ok((receiver, parse_coins(&self.pay.amount.text)?))
    }

    pub fn review_payment(&mut self) {
        let payment = match self.parse_payment() {
            Ok(payment) => payment,
            Err(err) => {
                self.error = Some(err.to_string());
                return;
            }
        };
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let order = Order {
            payment: Some(payment),
            is_escrow: false,
        };
        let estimated = order.clone();
        self.run(
            "Checking",
            move || engine.estimate_fee(&estimated),
            move |app, fee| {
                app.pay.order = order;
                app.pay.amount_value = payment.1;
                app.pay.fee = fee;
                app.open(Screen::Review);
            },
        );
    }

    pub fn send_payment(&mut self) {
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let order = self.pay.order.clone();
        self.run(
            "Proving",
            move || engine.send(order),
            |app, sent| {
                app.pay.sent = Some(sent);
                app.open(Screen::Sent);
            },
        );
    }

    /// Raise the fee of a pending transaction, or cancel it
    pub fn replace(&mut self, txid: Txid, cancel: bool) {
        let Some(engine) = self.engine.clone() else {
            return;
        };
        self.run(
            "Proving",
            move || engine.replace(txid, cancel),
            move |app, _| {
                app.back();
                app.toast(if cancel {
                    "Cancelling the transaction"
                } else {
                    "Raised the fee"
                });
            },
        );
    }

    pub fn open_server(&mut self) {
        self.server = TextEdit::new(self.settings.server.clone());
        self.open(Screen::Server);
    }

    pub fn change_server(&mut self) {
        let url = match normalize_server(&self.server.text) {
            Ok(url) => url,
            Err(err) => {
                self.error = Some(err.to_string());
                return;
            }
        };
        // Before there is a wallet, there is nothing to compare it with
        let engine = self.engine.clone();
        self.run(
            "Connecting",
            move || {
                match engine {
                    Some(engine) => engine.set_server(&url)?,
                    None => {
                        dsw_core::client::Client::new(&url).info()?;
                    }
                }
                Ok(url)
            },
            |app, url| {
                app.settings.server = url;
                app.save_settings();
                app.back();
                app.toast("Connected");
            },
        );
    }

    pub fn rescan(&mut self) {
        if let Some(engine) = self.engine.clone() {
            self.run(
                "Starting over",
                move || engine.rescan(),
                |app, ()| {
                    app.screens.clear();
                },
            );
        }
    }

    pub fn retry(&mut self) {
        if let Some(engine) = &self.engine {
            engine.retry();
        }
    }
}

#[cfg(feature = "swap")]
impl App {
    /// What this wallet would give and get, as entered
    pub fn parse_offer(&self) -> anyhow::Result<(Amount, u64)> {
        let form = &self.swap;
        Ok((parse_coins(&form.coins.text)?, parse_sats(&form.sats.text)?))
    }

    pub fn make_offer(&mut self) {
        let (coins, sats) = match self.parse_offer() {
            Ok(offer) => offer,
            Err(err) => {
                self.error = Some(err.to_string());
                return;
            }
        };
        let Some(swaps) = self.swaps.clone() else {
            return;
        };
        let side = self.swap.side;
        self.run(
            "Publishing the offer",
            move || swaps.make_offer(side, coins.to_grains(), sats),
            |app, ()| app.back(),
        );
    }

    pub fn remove_offer(&mut self) {
        if let Some(swaps) = self.swaps.clone() {
            self.run(
                "Removing the offer",
                move || swaps.remove_offer(),
                |_, ()| (),
            );
        }
    }

    /// The user can do other things while both wallets sign
    pub fn take_offer(&mut self, offer: Offer) {
        let Some(swaps) = self.swaps.clone() else {
            return;
        };
        self.swap_error = None;
        self.back();
        self.spawn(
            move || {
                let result = swaps.take_offer(offer);
                drop(swaps);
                result
            },
            |app, result| match result {
                Ok(()) => app.toast("The swap has started"),
                Err(err) => {
                    app.swap_error = Some(format!("{err:#}"));
                    app.toast("The swap did not start");
                }
            },
        );
    }

    pub fn cancel_swap(&mut self, id: String) {
        if let Some(swaps) = self.swaps.clone() {
            self.run(
                "Asking the buyer",
                move || swaps.cancel(&id),
                |app, ()| app.toast("The buyer agreed"),
            );
        }
    }

    pub fn open_sats(&mut self, screen: Screen) {
        self.swap = SwapForm::default();
        self.open(screen);
    }

    pub fn create_invoice(&mut self) {
        let sats = match parse_sats(&self.swap.sats.text) {
            Ok(sats) => sats,
            Err(err) => {
                self.error = Some(err.to_string());
                return;
            }
        };
        if let Some(swaps) = self.swaps.clone() {
            self.run(
                "Creating an invoice",
                move || swaps.create_invoice(sats),
                |app, invoice| app.swap.to_show = Some(invoice),
            );
        }
    }

    pub fn show_ark_address(&mut self) {
        if let Some(swaps) = self.swaps.clone() {
            self.run(
                "Creating an address",
                move || swaps.ark_address(),
                |app, address| app.swap.to_show = Some(address),
            );
        }
    }

    pub fn send_sats(&mut self) {
        let payment = self.swap.payment.text.trim().to_owned();
        if payment.is_empty() {
            self.error = Some("Enter an invoice or an address".to_owned());
            return;
        }
        let sats = self.swap.sats.text.trim();
        let sats = match (!sats.is_empty()).then(|| parse_sats(sats)) {
            Some(Err(err)) => {
                self.error = Some(err.to_string());
                return;
            }
            Some(Ok(sats)) => Some(sats),
            None => None,
        };
        if let Some(swaps) = self.swaps.clone() {
            self.run(
                "Paying",
                move || swaps.send_sats(&payment, sats),
                |app, ()| {
                    app.back();
                    app.toast("Sent");
                },
            );
        }
    }

    pub fn swap(&self, id: &str) -> Option<&Summary> {
        self.market.swaps.iter().find(|swap| swap.id == id)
    }
}

impl App {
    pub fn activity(&self, id: &str) -> Option<&Activity> {
        self.snapshot.activity.iter().find(|entry| entry.id == id)
    }

    #[cfg(feature = "swap")]
    /// Sats, unless balances are hidden
    pub fn sats(&self, sats: u64) -> String {
        if self.settings.hide_balances {
            "•••••".to_owned()
        } else {
            crate::format::sats(sats)
        }
    }

    /// An amount, unless balances are hidden
    pub fn amount(&self, amount: Amount) -> String {
        if self.settings.hide_balances {
            "•••••".to_owned()
        } else {
            amount.to_string()
        }
    }
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}
