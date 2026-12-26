//! **Tracker**: any wallet followed, the trader's or anyone's, and what it
//! does: its swaps, its perp fills and liquidations (Jupiter Perps,
//! GMTrade), its launches. One tape holds them all (`signerSubscribe`),
//! read at every tick whatever the page, so a toast, and with the window in
//! the background a notification of the system, says each action as it
//! comes (`tracker.rs` paces them). What happened while the app was closed
//! or the socket down is asked of DAD once the tape is held, and told in one
//! line.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use dad_desktop_engine::api::{Answer, Row};
use dad_desktop_engine::{Link, Query, Tape};
use gpui_kit::component::input::InputState;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::nav::Page;
use crate::pages::column;
use crate::prefs::Tracked;
use crate::shell::{is_pubkey, Desk, Opens as _};
use crate::sidebar::field;
use crate::theme::{Pal, Palette};
use crate::tracker::{active, now_ms, Activity, Alert, Catching, What, SETTLE};
use crate::ui::{self, Size, Tone, TipExt as _};
use crate::zoom::px;
use crate::{fmt, notify};

/// The floors a wallet's trades are told from, in USD; a click goes to the
/// next.
const FLOORS: [f64; 4] = [0., 100., 1_000., 10_000.];
/// Actions drawn in the feed; the rest stay kept.
const SHOWN: usize = 100;
/// Tokens named in one ask.
const NAMES: usize = 50;

fn floor_label(usd: f64) -> String {
    if usd <= 0. {
        "Any size".into()
    } else {
        format!("≥ {}", fmt::usd(usd)).replace(".00", "")
    }
}

impl Desk {
    /// The wallets heard: not muted, something of them told; sorted, so
    /// their tape keeps its key.
    fn tracker_heard(&self) -> Vec<String> {
        let mut heard: Vec<String> = self.prefs.tracked.iter().filter(|t| active(t)).map(|t| t.address.clone()).collect();
        heard.sort();
        heard.dedup();
        heard
    }

    /// The wallets' tape and their catch-up, whatever the page: whether
    /// something changed on screen.
    pub fn tracker_tick(&mut self, cx: &mut Context<Self>) -> bool {
        let on_page = *self.page() == Page::Tracker;
        let tracked = self.prefs.tracked.clone();
        let heard = self.tracker_heard();
        let mut changed = false;
        if on_page && self.tracker.unread > 0 {
            self.tracker.read_all();
            changed = true;
        }
        if heard.is_empty() {
            self.tracker.tape = None;
        } else {
            let tape = Tape::Wallets(heard.clone());
            let (after, since) = match &self.tracker.tape {
                Some((key, seq, at)) if *key == heard => (*seq, *at),
                _ => (0, Instant::now()),
            };
            let (events, seq) = self.engine.tape(&tape, after);
            self.tracker.tape = Some((heard.clone(), seq, since));
            let (new, heard_some) = self.tracker.hear(&events, &tracked, on_page);
            changed |= heard_some;
            self.tracker_alert(new, cx);
            let live = self.status.link == Link::Live && self.engine.tape_refusal(&tape).is_none();
            if !live {
                self.tracker.uncover();
            }
            // Asked once the tape is on the socket: nothing falls between.
            if live && since.elapsed() >= SETTLE && !self.tracker.is_running() {
                let due = self.tracker.due(&heard);
                if !due.is_empty() {
                    let asks = self.tracker.asks(&due, &tracked);
                    let rx = self.engine.catch_up(asks.clone());
                    self.tracker.start(rx, asks);
                    changed = true;
                }
            }
        }
        self.tracker.follow(&heard, now_ms());
        if let Some(found) = self.tracker.finished(&tracked, on_page) {
            changed = true;
            self.tracker_summary(&found, cx);
        }
        self.tracker.save_soon();
        changed
    }

    /// Each action as it comes, as a toast, and while the window is in the
    /// background as the system's notification.
    fn tracker_alert(&mut self, new: Vec<Activity>, cx: &mut Context<Self>) {
        if new.is_empty() {
            return;
        }
        let p = cx.pal();
        let os = self.prefs.notify_os && !self.active;
        for alert in self.tracker.alerts(new, Instant::now()) {
            match alert {
                Alert::One(a) => {
                    let who = self.tracked_name(&a.wallet);
                    let says = self.tracker_says(&a, self.market_title(&a.what, None));
                    let color = tone(&a.what, &p);
                    let link = (!a.signature.is_empty()).then(|| format!("https://solscan.io/tx/{}", a.signature));
                    self.toast(format!("{who}: {says}"), color, link);
                    if os {
                        notify::show(who, says);
                    }
                }
                Alert::More(n) => {
                    let text = format!("{n} more tracked action{}", if n == 1 { "" } else { "s" });
                    self.toast(text.clone(), p.muted, None);
                    if os {
                        notify::show("Tracker".into(), text);
                    }
                }
            }
        }
    }

    /// What a catch-up found, in one line.
    fn tracker_summary(&mut self, found: &[Activity], cx: &mut Context<Self>) {
        let Catching::Done { found: n, wallets, .. } = self.tracker.catching.clone() else { return };
        if found.is_empty() {
            return;
        }
        let text = format!(
            "Tracker: {n} action{} from {wallets} wallet{} while away",
            if n == 1 { "" } else { "s" },
            if wallets == 1 { "" } else { "s" },
        );
        self.toast(text.clone(), cx.pal().accent, None);
        if self.prefs.notify_os && !self.active {
            notify::show("Tracker".into(), text);
        }
    }

    /// A tracked wallet as the window names it: the name it was given, the
    /// vault's, else its address cut short.
    pub fn tracked_name(&self, address: &str) -> String {
        self.prefs
            .tracked
            .iter()
            .find(|t| t.address == address && !t.name.is_empty())
            .map(|t| t.name.clone())
            .or_else(|| self.own_label(address))
            .unwrap_or_else(|| fmt::short_key(address, 4, 4))
    }

    pub fn is_tracked(&self, address: &str) -> bool {
        self.prefs.tracked.iter().any(|t| t.address == address)
    }

    /// Follow `address` from now on.
    pub fn track(&mut self, address: &str, name: &str) -> Result<(), String> {
        let address = address.trim();
        if !is_pubkey(address) {
            return Err("Not a wallet address".into());
        }
        if self.is_tracked(address) {
            return Err("Already tracked".into());
        }
        if let Some(cap) = self.plan.tape.filters {
            if self.tracker_heard().len() >= cap {
                return Err(format!("The plan's tape holds {cap} wallets at most"));
            }
        }
        self.prefs.tracked.push(Tracked {
            address: address.to_string(),
            name: name.trim().to_string(),
            ..Tracked::default()
        });
        self.prefs.save();
        self.tracker.added(address);
        Ok(())
    }

    pub fn untrack(&mut self, address: &str) {
        self.prefs.tracked.retain(|t| t.address != address);
        self.prefs.save();
        self.tracker.removed(address);
    }

    /// The add row's fields, tracked: cleared once it is.
    pub fn track_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let address = self.track_address.read(cx).value().to_string();
        let name = self.track_name.read(cx).value().to_string();
        match self.track(&address, &name) {
            Ok(()) => {
                self.tracker_error = None;
                for f in [&self.track_address, &self.track_name] {
                    f.update(cx, |s, cx| s.set_value("", window, cx));
                }
            }
            Err(why) => self.tracker_error = Some(why),
        }
        cx.notify();
    }

    fn edit_tracked(&mut self, address: &str, f: impl FnOnce(&mut Tracked)) {
        if let Some(t) = self.prefs.tracked.iter_mut().find(|t| t.address == address) {
            f(t);
            self.prefs.save();
        }
    }

    /// A perp market as the catalog has it, by its pubkey or the id its
    /// events carry.
    fn perp_row(&self, market: &str) -> Option<Row> {
        match self.engine.query(&Query::Perps, Duration::from_secs(300)).value.as_deref() {
            Some(Answer::Markets(rows)) => rows
                .iter()
                .find(|r| r.id == market || r.market.as_ref().and_then(|m| m.market_id.as_deref()) == Some(market))
                .cloned(),
            _ => None,
        }
    }

    /// Tokens' tickers, else their names, as DAD has them: one ask for all.
    fn mint_symbols(&self, mints: Vec<String>) -> HashMap<String, String> {
        if mints.is_empty() {
            return HashMap::new();
        }
        match self.engine.query(&Query::Names(mints), Duration::from_secs(600)).value.as_deref() {
            Some(Answer::Markets(rows)) => rows
                .iter()
                .filter_map(|r| Some((r.id.clone(), r.symbol().or(r.name())?.to_string())))
                .collect(),
            _ => HashMap::new(),
        }
    }

    /// What an action is called: a token's ticker, a perp's symbol.
    /// `names`: the tickers asked already, else this one's is.
    fn market_title(&self, what: &What, names: Option<&HashMap<String, String>>) -> String {
        match what {
            What::Deploy { mint, name, symbol, .. } => {
                if !symbol.is_empty() {
                    symbol.clone()
                } else if !name.is_empty() {
                    name.clone()
                } else {
                    fmt::short_key(mint, 4, 4)
                }
            }
            What::Trade { mint, .. } => {
                let found = match names {
                    Some(names) => names.get(mint).cloned(),
                    None => self.mint_symbols(vec![mint.clone()]).remove(mint),
                };
                found.unwrap_or_else(|| fmt::short_key(mint, 4, 4))
            }
            What::Perp { market, .. } | What::Liquidation { market, .. } => self
                .perp_row(market)
                .and_then(|r| r.market.and_then(|m| m.symbol))
                .unwrap_or_else(|| fmt::short_key(market, 4, 4)),
        }
    }

    /// An action in a few words, its market called `title`.
    fn tracker_says(&self, a: &Activity, title: String) -> String {
        let worth = a.usd.map(|u| format!(" · {}", fmt::usd(u))).unwrap_or_default();
        match &a.what {
            What::Trade { buy, sol, .. } => {
                let sol = if *sol > 0. { format!(" · {}", fmt::sol(*sol)) } else { String::new() };
                format!("{} {title}{sol}{worth}", if *buy { "Bought" } else { "Sold" })
            }
            What::Perp { long, action, pnl_usd, .. } => {
                let action = action.as_deref().map(|a| format!(" · {}", fmt::capitalize(a))).unwrap_or_default();
                let pnl = pnl_usd.map(|v| format!(" · PnL {}", fmt::usd_signed(v, true))).unwrap_or_default();
                format!("{} {title}{action}{worth}{pnl}", if *long { "Long" } else { "Short" })
            }
            What::Liquidation { .. } => format!("Liquidated on {title}{worth}"),
            What::Deploy { name, platform, .. } => {
                let name = if name.is_empty() || *name == title { String::new() } else { format!(" ({name})") };
                let on = if platform.is_empty() { String::new() } else { format!(" on {platform}") };
                format!("Launched {title}{name}{on}")
            }
        }
    }

    /// The page an action opens: its token's desk, or its perp's.
    fn tracker_page(&self, what: &What) -> Page {
        match what {
            What::Trade { mint, .. } | What::Deploy { mint, .. } => Page::Token(mint.clone()),
            What::Perp { market, .. } | What::Liquidation { market, .. } => {
                Page::Perp(self.perp_row(market).map_or_else(|| market.clone(), |r| r.id))
            }
        }
    }

    pub fn tracker_view(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.pal();
        let heard = self.tracker_heard();
        let status = self.tracker_status(&heard, &p, cx);
        let add = self.tracker_add(&p, cx);
        let wallets = self.tracker_wallets(&p, cx);
        let feed = self.tracker_feed(&p, cx);
        column(
            "tracker",
            880.,
            v_flex()
                .child(v_flex().gap(px(8.)).child(status).child(add))
                .child(
                    v_flex()
                        .mt(px(28.))
                        .gap(px(8.))
                        .child(section_head("Wallets", self.prefs.tracked.len(), &p))
                        .child(wallets),
                )
                .child(
                    v_flex()
                        .mt(px(28.))
                        .gap(px(8.))
                        .child(section_head("Activity", self.tracker.feed.len().min(SHOWN), &p))
                        .child(feed),
                ),
        )
    }

    /// The tape's state, the catch-up's, and the page's tools.
    fn tracker_status(&self, heard: &[String], p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let refusal = (!heard.is_empty())
            .then(|| self.engine.tape_refusal(&Tape::Wallets(heard.to_vec())))
            .flatten();
        let live: AnyElement = match (&refusal, &self.status.link) {
            (Some(why), _) => ui::live_off("tracker-live", why.clone(), p).into_any_element(),
            _ if heard.is_empty() => status_word(p.faint, "No wallet heard", p).into_any_element(),
            (None, Link::Live) => status_word(p.accent, "Live", p).into_any_element(),
            (None, Link::Connecting) => status_word(p.warning, "Connecting", p).into_any_element(),
            (None, Link::Down(_)) => status_word(p.danger, "Offline", p).into_any_element(),
            (None, Link::Polled) => ui::live_off("tracker-live", dad_desktop_engine::FREE_NO_TAPE.to_string(), p).into_any_element(),
        };
        let cap = self.plan.tape.filters.map(|c| format!("{} of {c} on the plan's tape", heard.len()));
        let catching: Option<(String, Hsla)> = match &self.tracker.catching {
            Catching::Idle => None,
            Catching::Running => Some(("Catching up from DAD…".into(), p.muted)),
            Catching::Done { failed, .. } if !failed.is_empty() => Some((
                format!("Catch-up failed: {}", fmt::first_line(&failed[0].1)),
                p.danger,
            )),
            Catching::Done { found: 0, truncated, .. } if truncated.is_empty() => {
                Some(("Up to date: nothing missed".into(), p.muted))
            }
            Catching::Done { found, truncated, .. } => {
                let more = if truncated.is_empty() { "" } else { ", some too old to recover" };
                Some((format!("{found} missed action{} recovered{more}", if *found == 1 { "" } else { "s" }), p.muted))
            }
        };
        let failed = matches!(&self.tracker.catching, Catching::Done { failed, .. } if !failed.is_empty());
        let os = self.prefs.notify_os;
        let hover = p.hover;
        h_flex()
            .px(px(8.))
            .gap(px(12.))
            .items_center()
            .flex_wrap()
            .child(live)
            .when_some(cap, |d, c| d.child(div().text_size(px(12.)).text_color(p.faint).child(c)))
            .when_some(catching, |d, (text, color)| {
                d.child(div().text_size(px(12.)).text_color(color).child(text))
            })
            .when(failed, |d| {
                d.child(
                    ui::button_icon("tracker-retry", "refresh-cw", "Retry", Tone::Outlined, Size::Xs, p, true)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.tracker.retry();
                            cx.notify();
                        })),
                )
            })
            .child(div().flex_1())
            .child(
                h_flex()
                    .id("tracker-os")
                    .h(px(28.))
                    .px(px(8.))
                    .rounded(px(6.))
                    .gap(px(8.))
                    .items_center()
                    .cursor_pointer()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if os { p.text } else { p.muted })
                    .hover(|s| s.bg(hover))
                    .tip("Each action as the system's notification while the window is in the background")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.prefs.notify_os = !this.prefs.notify_os;
                        this.prefs.save();
                        cx.notify();
                    }))
                    .child(ui::check(os, p))
                    .child("Notifications"),
            )
            .child(
                ui::button_sized("tracker-read", "Mark read", Tone::Quiet, Size::Sm, p, self.tracker.unread > 0)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.tracker.read_all();
                        cx.notify();
                    })),
            )
            .child(
                ui::button_sized("tracker-clear", "Clear", Tone::Quiet, Size::Sm, p, !self.tracker.feed.is_empty())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.tracker.clear();
                        this.tracker.save();
                        cx.notify();
                    })),
            )
    }

    /// The fields that add a wallet.
    fn tracker_add(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap(px(6.))
            .child(
                h_flex()
                    .gap(px(8.))
                    .items_center()
                    .child(div().flex_1().child(field(&self.track_address, p)))
                    .child(div().w(px(180.)).child(field(&self.track_name, p)))
                    .child(
                        ui::button_icon("tracker-add", "plus", "Track", Tone::Solid, Size::Md, p, true)
                            .on_click(cx.listener(|this, _, window, cx| this.track_typed(window, cx))),
                    ),
            )
            .when_some(self.tracker_error.clone(), |d, why| {
                d.child(
                    h_flex()
                        .px(px(2.))
                        .gap(px(6.))
                        .items_center()
                        .child(ui::icon("circle-alert").size(px(13.)).text_color(p.danger))
                        .child(ui::field_hint(why, Some(p.danger), p)),
                )
            })
    }

    /// The wallets followed, each with what is told of it.
    fn tracker_wallets(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        if self.prefs.tracked.is_empty() {
            return ui::card(p)
                .child(ui::empty(
                    "crosshair",
                    "No wallet tracked",
                    "Paste an address above, or press Track on any wallet's page. Its trades, perp fills and launches show here.",
                    p,
                ))
                .into_any_element();
        }
        let (truncated, failed) = match &self.tracker.catching {
            Catching::Done { truncated, failed, .. } => (truncated.clone(), failed.clone()),
            _ => (Vec::new(), Vec::new()),
        };
        let mut card = ui::card(p);
        for (i, t) in self.prefs.tracked.iter().enumerate() {
            let address = t.address.clone();
            // What is told of it: a toggle chip each, a tick when on.
            let chip = |id: &'static str, label: &'static str, on: bool, cx: &mut Context<Self>, f: fn(&mut Tracked)| {
                let address = address.clone();
                toggle_chip((id, i), label, on, p)
                    .tip(if on { format!("{label}: told\nclick to leave them out") } else { format!("{label}: left out\nclick to tell them") })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.edit_tracked(&address, f);
                        cx.notify();
                    }))
            };
            let note = if let Some((_, why)) = failed.iter().find(|(w, _)| *w == t.address) {
                Some((format!("Catch-up failed: {}", fmt::first_line(why)), p.danger))
            } else if truncated.contains(&t.address) {
                Some(("Some actions were too old to recover".to_string(), p.warning))
            } else {
                None
            };
            let floor = t.min_usd;
            let next = FLOORS.iter().copied().find(|f| *f > floor).unwrap_or(0.);
            let muted = t.muted;
            let (a1, a2, a3) = (address.clone(), address.clone(), address.clone());
            card = card.child(
                ui::card_row(i == 0, p)
                    .opacity(if muted { 0.55 } else { 1. })
                    .child(ui::avatar(&t.address, &self.tracked_name(&t.address), 28., p))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(120.))
                            .gap(px(2.))
                            .child(
                                div()
                                    .id(("tracked-name", i))
                                    .truncate()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text)
                                    .cursor_pointer()
                                    .hover(|s| s.underline())
                                    .tip(format!("{}\nclick: open the wallet", t.address))
                                    .on_click(cx.listener(move |this, _, _, cx| this.open_wallet(a1.clone(), cx)))
                                    .child(self.tracked_name(&t.address)),
                            )
                            .child(
                                div().id(("tracked-addr", i)).flex().child(ui::copy_key("tracked-key", &t.address, 6, p)),
                            )
                            .when_some(note, |d, (text, color)| {
                                d.child(div().text_size(px(11.5)).text_color(color).child(text))
                            }),
                    )
                    .child(
                        h_flex()
                            .gap(px(4.))
                            .items_center()
                            .child(chip("tracked-trades", "Trades", t.trades, cx, |t| t.trades = !t.trades))
                            .child(chip("tracked-perps", "Perps", t.perps, cx, |t| t.perps = !t.perps))
                            .child(chip("tracked-deploys", "Launches", t.deploys, cx, |t| t.deploys = !t.deploys))
                            .child(div().mx(px(4.)).child(ui::vseparator(16., p)))
                            .child(
                                ui::button_sized(("tracked-floor", i), floor_label(floor), Tone::Quiet, Size::Xs, p, true)
                                    .min_w(px(72.))
                                    .font_features(ui::tabular())
                                    .tip("Trades and fills worth less are left out; click for the next floor")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.edit_tracked(&a2, |t| t.min_usd = next);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                ui::tool(("tracked-mute", i), if muted { "eye-off" } else { "eye" }, if muted { "Hear it again" } else { "Mute" }, p, true)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.edit_tracked(&a3, |t| t.muted = !t.muted);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                ui::tool(("tracked-remove", i), "trash", "Stop tracking", p, true).on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.untrack(&address);
                                        cx.notify();
                                    },
                                )),
                            ),
                    ),
            );
        }
        card.into_any_element()
    }

    /// What the wallets did, newest first.
    fn tracker_feed(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        if self.tracker.feed.is_empty() {
            let sub = if self.prefs.tracked.is_empty() {
                "Track a wallet above: what it does shows here, live and while you were away."
            } else {
                "Their actions show here as they happen."
            };
            return ui::card(p).child(ui::empty("activity", "Nothing yet", sub, p)).into_any_element();
        }
        let mut mints: Vec<String> = self
            .tracker
            .feed
            .iter()
            .take(SHOWN)
            .filter(|a| matches!(a.what, What::Trade { .. }))
            .map(|a| a.what.market().to_string())
            .collect();
        mints.sort();
        mints.dedup();
        mints.truncate(NAMES);
        let names = self.mint_symbols(mints);
        let mut card = ui::card(p);
        for (i, a) in self.tracker.feed.iter().take(SHOWN).enumerate() {
            let title = self.market_title(&a.what, Some(&names));
            let page = self.tracker_page(&a.what);
            let logo = match &page {
                Page::Perp(market) => self.perp_logo(market, &title, 32., p),
                _ => self.token_logo(a.what.market(), &title, 32., p),
            };
            let url = format!("https://solscan.io/tx/{}", a.signature);
            let has_tx = !a.signature.is_empty();
            let hover = p.hover;
            let sub = format!("{} · {}", self.tracked_name(&a.wallet), ago_words(a.time));
            let says = self.tracker_says(a, title);
            // The verb in the action's color, the rest in the text's.
            let (verb, rest) = says.split_once(' ').map_or((says.clone(), String::new()), |(v, r)| (v.to_string(), r.to_string()));
            card = card.child(
                h_flex()
                    .id(("tracker-act", i))
                    .px(px(16.))
                    .py(px(10.))
                    .gap(px(12.))
                    .items_center()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .when(i > 0, |d| d.border_t_1().border_color(p.border.opacity(0.6)))
                    .child(div().flex_none().child(logo))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .gap(px(5.))
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .font_features(ui::tabular())
                                    .child(div().flex_none().text_color(verb_color(&a.what, p)).child(verb))
                                    .child(div().min_w_0().truncate().text_color(p.text).child(rest)),
                            )
                            .child(div().truncate().text_size(px(12.)).text_color(p.muted).child(sub)),
                    )
                    .when(a.missed, |d| d.child(ui::badge_outline("While away", p)))
                    .child(ui::badge(kind_label(&a.what), p))
                    .child(div().w(px(24.)).flex_none().when(has_tx, |d| {
                        d.child(
                            ui::tool(("tracker-tx", i), "external-link", "Open the transaction on Solscan", p, true).on_click(
                                move |_, _, cx| {
                                    cx.stop_propagation();
                                    cx.open_url(&url);
                                },
                            ),
                        )
                    }))
                    .opens(cx, move |this, behind, window, cx| this.go_to(page.clone(), behind, window, cx)),
            );
        }
        card.into_any_element()
    }
}

/// How long ago, in words: `just now`, `5m ago`.
fn ago_words(ms: i64) -> String {
    match fmt::ago(ms).as_str() {
        "now" => "just now".into(),
        a if a == fmt::NONE => a.into(),
        a => format!("{a} ago"),
    }
}

/// A section's name, and how many it holds when it holds any.
fn section_head(text: &'static str, n: usize, p: &Palette) -> Div {
    h_flex()
        .gap(px(6.))
        .items_center()
        .child(ui::section_label(text, p).px(px(2.)))
        .when(n > 0, |d| d.child(ui::count_chip(n.to_string(), false, p)))
}

/// A choice that is on or off by itself: a 4px chip, a tick and the text
/// color when on, a hairline and the muted color when off.
fn toggle_chip(id: impl Into<ElementId>, label: &'static str, on: bool, p: &Palette) -> Stateful<Div> {
    let (hover, text) = (p.hover, p.text);
    h_flex()
        .id(id)
        .h(px(24.))
        .px(px(8.))
        .gap(px(4.))
        .items_center()
        .flex_none()
        .rounded(px(4.))
        .border_1()
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .when(on, |d| d.bg(p.selected).border_color(p.border_strong).text_color(p.text))
        .when(!on, |d| d.border_color(p.border).text_color(p.faint).hover(move |s| s.bg(hover).text_color(text)))
        .when(on, |d| d.child(ui::icon("check").size(px(11.)).text_color(p.muted)))
        .child(label)
}

/// The color of an action's verb: up for a buy or a long, down for a sale,
/// a short or a liquidation; a launch in the text's.
fn verb_color(what: &What, p: &Palette) -> Hsla {
    match what {
        What::Deploy { .. } => p.text,
        w if w.up() => p.up(),
        _ => p.down(),
    }
}

fn status_word(color: Hsla, word: &'static str, p: &Palette) -> Div {
    h_flex()
        .flex_none()
        .gap(px(6.))
        .items_center()
        .text_size(px(12.))
        .text_color(p.muted)
        .child(ui::dot(color))
        .child(word)
}

/// An action's color: up for a buy, a long or a launch.
fn tone(what: &What, p: &Palette) -> Hsla {
    match what {
        What::Deploy { .. } => p.accent,
        w if w.up() => p.up(),
        _ => p.down(),
    }
}

fn kind_label(what: &What) -> &'static str {
    match what {
        What::Trade { .. } => "Swap",
        What::Perp { .. } => "Perp",
        What::Liquidation { .. } => "Liquidation",
        What::Deploy { .. } => "Launch",
    }
}

/// The add row's fields, made with the desk.
pub fn inputs(window: &mut Window, cx: &mut Context<Desk>) -> (Entity<InputState>, Entity<InputState>) {
    let address = cx.new(|cx| InputState::new(window, cx).placeholder("Wallet address to track"));
    let name = cx.new(|cx| InputState::new(window, cx).placeholder("Name (optional)"));
    (address, name)
}
