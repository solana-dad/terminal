//! The window: the shell around the app's rooms. While the vault is
//! shut, or not made yet, none of what follows: the vault's door, and the
//! title bar's frame over it (`lock.rs`).
//!
//! - **Title bar** (38px, drawn here): the sidebar toggle, the tab's back
//!   and forward, at the sidebar's right edge (at the left when it is shut); then the tabs, each a page, as a
//!   browser has them (`tabs.rs`); Windows' caption buttons at the right.
//!   Ctrl+K brings the New tab and its search (`pages/new_tab.rs`).
//! - **Sidebar**: two tabs, the tokens of every wallet summed and the
//!   wallets of the vault, those ticked being those that trade, each with
//!   its quick buy and sell on a token's desk (`sidebar.rs`).
//! - **Page**, the tab's: the New tab, Monitor, Discover, Perpetuals,
//!   Portfolio, a token's desk, a perp's desk, Settings (`pages/`).
//! - Over the page, a wallet opened from anywhere, as a dialog
//!   (`pages/wallet.rs`), and over it the send, burn and receive dialog
//!   (`transfer.rs`).
//! - Over everything, while the device waits for an answer, its review
//!   (`review.rs`), and the swaps' and perp orders' outcomes as toasts.
//!
//! Every 150 ms the view reads the engine (the link, the device, the tape
//! of the page on screen) and draws again when any of it changed, else once
//! a second for the ages on screen; the pages read their data from the
//! engine's cache as they draw. The title bar, the sidebar, Monitor's
//! columns and the parts of a market's desk are drawn as parts of their own
//! (`section.rs`), and the charts are kept as drawn until they change: a
//! hover, a scroll or the crosshair draws one part again, not the window.

use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use dad_desktop_engine::dad_vault::{Device, View};
use dad_desktop_engine::{Engine, Link, PlanView, Status};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit::component::{h_flex, v_flex, InteractiveElementExt as _};

use crate::fps::{self, Badge, FpsMeter};
use crate::logos::Logos;
use crate::nav::Page;
use crate::order;
use crate::pages::monitor::Monitor;
use crate::pages::monitor_filter::{bound_inputs, BOUNDS};
use crate::pages::new_tab::NewTabPage;
use crate::pages::portfolio::Portfolio;
use crate::pages::settings::SettingsTab;
use crate::pages::token::TokenDesk;
use crate::pages::discover::Discover;
use crate::prefs::{Prefs, Recent, SIDEBAR_MAX, SIDEBAR_MIN};
use crate::section::Section;
use crate::sidebar::SidebarState;
use crate::tabs::Tabs;
use crate::theme::{self, Pal, Palette};
use crate::tracker::Tracker;
use crate::perp_trade::{PerpFields, PerpTrade};
use crate::trade::Trade;
use crate::ui;
use crate::zoom::{self, px};
use crate::assets;

/// How often the view reads the engine, and draws if it changed.
const TICK: Duration = Duration::from_millis(150);
/// The longest the view goes undrawn: an age on screen ("12s") moves.
const REDRAW_EVERY: Duration = Duration::from_secs(1);
/// The device hears of the trader at most this often.
const TOUCH_EVERY: Duration = Duration::from_secs(2);
pub const TITLEBAR: f32 = 38.;
/// The width of Windows' caption buttons, together.
const CAPTIONS: f32 = if cfg!(windows) { 108. } else { 0. };
/// The room macOS' traffic lights (at x 14, `main.rs`) take at the left.
const TRAFFIC_LIGHTS: f32 = if cfg!(target_os = "macos") { 70. } else { 0. };
/// The width of the ping badge, fixed so the title bar does not shift as the
/// number changes.
const PING_W: f32 = fps::WIDTH;
/// Where the ping badge sits: at the right on a Mac, in the corner Windows
/// gives its caption buttons; at the left elsewhere.
const PING_AT_RIGHT: bool = cfg!(target_os = "macos");
/// How long a toast stays; one of several lines, twice as long.
const TOAST_FOR: Duration = Duration::from_secs(8);

pub struct Toast {
    pub text: SharedString,
    pub color: Hsla,
    pub link: Option<String>,
    pub at: Instant,
}

pub struct Desk {
    pub engine: Engine,
    pub device: Device,
    pub prefs: Prefs,
    /// A wallet open over the page, by its address (`pages/wallet.rs`).
    pub wallet: Option<String>,
    pub password: Entity<InputState>,
    pub confirm: Entity<InputState>,
    pub secret: Entity<InputState>,
    pub label: Entity<InputState>,
    /// The name typed over a wallet's own in the portfolio's list.
    pub rename: Entity<InputState>,
    /// The name asked by the add-a-wallet dialog (`add_wallet.rs`).
    pub add_name: Entity<InputState>,
    pub amount: Entity<InputState>,
    pub old_password: Entity<InputState>,
    pub new_password: Entity<InputState>,
    /// Settings' fields: the priority fee, the wallet file.
    pub fee: Entity<InputState>,
    /// Settings › Connection: a solana.dad key (empty: free), an RPC of the
    /// trader's own (empty: none).
    pub dad_key: Entity<InputState>,
    pub own_rpc: Entity<InputState>,
    /// Settings › Signing's caps: the most a swap may bid, the most
    /// slippage it may allow.
    pub fee_cap: Entity<InputState>,
    pub slippage_cap: Entity<InputState>,
    /// The order panel's slippage, in percent.
    pub slippage: Entity<InputState>,
    /// The order panels' quick amounts while they are edited, and which
    /// (`order.rs`).
    pub preset_fields: [Entity<InputState>; order::QUICK],
    pub preset_edit: Option<order::PresetTarget>,
    pub vault_file: Entity<InputState>,
    /// The section Settings shows.
    pub settings_tab: SettingsTab,
    /// Settings' search, over every row of every section.
    pub settings_find: Entity<InputState>,
    /// The New tab's search (Ctrl K) and its field (`pages/new_tab.rs`).
    pub new_tab: NewTabPage,
    pub new_tab_find: Entity<InputState>,
    pub status: Status,
    /// What the key's plan sells, as learned so far.
    pub plan: PlanView,
    pub dev: View,
    /// A swap's "Don't ask again", ticked: kept on its approval.
    pub review_skip: bool,
    pub sidebar: SidebarState,
    pub monitor: Monitor,
    pub logos: Logos,
    /// Monitor's column searches, one a column.
    pub monitor_find: [Entity<InputState>; 3],
    /// Monitor's filters' bounds, typed: a row of fields a column.
    pub monitor_bounds: [[Entity<InputState>; BOUNDS]; 3],
    pub discover: Discover,
    /// Discover's search, over every token it can find.
    pub discover_find: Entity<InputState>,
    /// The token feed's wallet filter, typed in the Transactions tab.
    pub token_find: Entity<InputState>,
    pub token: TokenDesk,
    /// The tabs of the title bar, each a page with its history; the page
    /// on screen is the tab's on screen (`Desk::page`).
    pub tabs: Tabs,
    pub perps: crate::pages::perps::Perps,
    pub portfolio: Portfolio,
    pub trade: Trade,
    /// The perp desk's order panel, and its fields.
    pub perp_trade: PerpTrade,
    pub perp_fields: PerpFields,
    /// The wallets the Tracker follows: what they did (`tracker.rs`).
    pub tracker: Tracker,
    /// The Tracker's add row: an address, a name.
    pub track_address: Entity<InputState>,
    pub track_name: Entity<InputState>,
    /// Why the last wallet typed was not tracked.
    pub tracker_error: Option<String>,
    /// The window is the one in front: the system's notifications wait.
    pub active: bool,
    pub toasts: Vec<Toast>,
    resizing: bool,
    last_touch: Instant,
    /// The engine's changes at the last tick.
    seen: u64,
    /// When the tick last had everything drawn again.
    redrawn: Instant,
    /// The window's parts drawn on their own, by key.
    pub sections: HashMap<&'static str, Entity<Section>>,
    pub dark: Option<bool>,
    /// The window's size, in its own pixels: how far it holds the zoom.
    viewport: Size<Pixels>,
    /// The vault shut since the lock's door last drew (`lock.rs`).
    pub just_shut: bool,
    /// The title bar's frame counter, drawn while its badge shows it.
    fps: Entity<FpsMeter>,
    /// The Monitor's strips, drawn over its columns.
    pub strips: Entity<crate::carousel::Strips>,
    _tick: Task<()>,
    _subs: Vec<Subscription>,
}

impl Desk {
    pub fn new(
        engine: Engine,
        device: Device,
        prefs: Prefs,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = |window: &mut Window, cx: &mut Context<Self>, placeholder: &str, masked: bool| {
            let placeholder = placeholder.to_string();
            cx.new(|cx| InputState::new(window, cx).masked(masked).placeholder(placeholder))
        };
        let password = input(window, cx, "Password", true);
        let confirm = input(window, cx, "Again", true);
        let secret = input(window, cx, "Private key", true);
        let label = input(window, cx, "Name", false);
        let rename = input(window, cx, "Name", false);
        let add_name = input(window, cx, "e.g. Trading", false);
        let amount = input(window, cx, "0.0", false);
        let old_password = input(window, cx, "Current password", true);
        let new_password = input(window, cx, "New password, 8 or more", true);
        let fee = input(window, cx, "0.00002", false);
        let dad_key = input(window, cx, "Empty: solana.dad free", true);
        let own_rpc = input(window, cx, "https://… (optional)", false);
        let fee_cap = input(window, cx, "0.01", false);
        let slippage_cap = input(window, cx, "50", false);
        let slippage = input(window, cx, "10", false);
        let preset_fields: [Entity<InputState>; order::QUICK] = std::array::from_fn(|_| input(window, cx, "0.1", false));
        let platform_vault = dad_desktop_engine::dad_vault::device::default_path();
        let vault_file = input(window, cx, &platform_vault.display().to_string(), false);
        let monitor_find = [0; 3].map(|_| input(window, cx, "Search...", false));
        let discover_find = input(window, cx, "Search or paste an address", false);
        let token_find = input(window, cx, "Wallet address", false);
        let settings_find = input(window, cx, "Search settings", false);
        let new_tab_find = input(window, cx, "Search pages, settings, wallets, actions, or paste an address", false);

        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(&settings_find, window, |_, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        }));
        subs.push(cx.subscribe_in(&new_tab_find, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => this.new_tab_typed(cx),
            InputEvent::PressEnter { secondary, .. } => this.new_tab_enter(*secondary, window, cx),
            _ => {}
        }));
        for (i, f) in monitor_find.iter().enumerate() {
            subs.push(cx.subscribe_in(f, window, move |this, _, ev: &InputEvent, _, cx| match ev {
                InputEvent::Change => cx.notify(),
                InputEvent::Blur if this.monitor.col_w[i] < crate::pages::monitor::MONITOR_SEARCH_INLINE_MIN => {
                    this.monitor.search_open[i] = false;
                    cx.notify();
                }
                _ => {}
            }));
        }
        subs.push(cx.subscribe_in(&discover_find, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter { .. } => this.discover_open_first(window, cx),
            _ => {}
        }));
        subs.push(cx.subscribe_in(&token_find, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => this.token_filter_from_find(window, cx),
            // Left empty, the field gives way to the icon again.
            InputEvent::Blur if this.token_find.read(cx).value().trim().is_empty() => {
                this.token.search_open = false;
                cx.notify();
            }
            _ => {}
        }));
        let perp_fields = PerpFields::new(window, cx, &mut subs);
        let monitor_bounds = bound_inputs(&prefs.monitor_filters, window, cx);
        for (i, column) in monitor_bounds.iter().enumerate() {
            for (b, f) in column.iter().enumerate() {
                subs.push(cx.subscribe_in(f, window, move |this, _, ev: &InputEvent, _, cx| match ev {
                    InputEvent::Change => this.monitor_bound_typed(i, b, cx),
                    InputEvent::Blur | InputEvent::PressEnter { .. } => this.prefs.save(),
                    _ => {}
                }));
            }
        }
        // A wallet's name typed in the portfolio is kept on Enter, or when
        // the trader leaves the field.
        subs.push(cx.subscribe_in(&rename, window, |this, _, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.finish_rename(window, cx);
            }
        }));
        // The add-a-wallet dialog adds on Enter, from either field.
        for f in [&secret, &add_name] {
            subs.push(cx.subscribe_in(f, window, |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.submit_add(window, cx);
                }
            }));
        }
        subs.push(cx.subscribe_in(&password, window, |this, _, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.vault_enter(window, cx);
            }
        }));
        subs.push(cx.subscribe_in(&confirm, window, |this, _, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.vault_enter(window, cx);
            }
        }));
        // The fee is kept on Enter, or when the trader leaves the field.
        subs.push(cx.subscribe_in(&fee, window, |this, _, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.save_connection(window, cx);
            }
        }));
        // The key and the RPC, the same way.
        for f in [&dad_key, &own_rpc] {
            subs.push(cx.subscribe_in(f, window, |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    this.save_dad(window, cx);
                }
            }));
        }
        // The signer's caps, the same way.
        for f in [&fee_cap, &slippage_cap] {
            subs.push(cx.subscribe_in(f, window, |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    this.save_caps(window, cx);
                }
            }));
        }
        subs.push(cx.subscribe_in(&slippage, window, |this, _, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.save_slippage(window, cx);
            }
        }));
        for (i, f) in preset_fields.iter().enumerate() {
            subs.push(cx.subscribe_in(f, window, move |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    this.commit_preset(i, window, cx);
                }
            }));
        }
        // Another wallet file restarts the app: on Enter only, and a field
        // left without one shows the file kept.
        subs.push(cx.subscribe_in(&vault_file, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { .. } => this.save_vault(window, cx),
            InputEvent::Blur => this.show_settings(window, cx),
            _ => {}
        }));
        subs.push(cx.observe_window_appearance(window, |this, window, cx| {
            this.apply_theme(window, cx);
        }));
        // Back from another app, maybe with an address copied there: `+`
        // may open it (`tabs.rs`).
        subs.push(cx.observe_window_activation(window, |this, window, cx| {
            this.active = window.is_window_active();
            if this.active {
                this.read_clip(cx);
            }
        }));
        // What the Tracker heard since its last write is not lost at quit.
        subs.push(cx.on_app_quit(|this, _| {
            this.tracker.save();
            async {}
        }));
        let (track_address, track_name) = crate::pages::tracker::inputs(window, cx);
        for f in [&track_address, &track_name] {
            subs.push(cx.subscribe_in(f, window, |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.track_typed(window, cx);
                }
            }));
        }
        subs.push(cx.observe_window_bounds(window, |this, window, cx| {
            this.viewport = window.viewport_size();
            this.fit_zoom(cx);
        }));

        let tick = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(TICK).await;
            if this.update(cx, |v, cx| v.tick(cx)).is_err() {
                break;
            }
        });
        let dev = device.view();
        let mut desk = Desk {
            engine,
            device,
            prefs,
            wallet: None,
            password,
            confirm,
            secret,
            label,
            rename,
            add_name,
            amount,
            old_password,
            new_password,
            fee,
            dad_key,
            own_rpc,
            fee_cap,
            slippage_cap,
            slippage,
            preset_fields,
            preset_edit: None,
            vault_file,
            settings_tab: SettingsTab::default(),
            settings_find,
            new_tab: NewTabPage::default(),
            new_tab_find,
            status: Status::default(),
            plan: PlanView::default(),
            dev,
            review_skip: false,
            sidebar: SidebarState::default(),
            monitor: Monitor::default(),
            logos: Logos::default(),
            monitor_find,
            monitor_bounds,
            discover: Discover::default(),
            discover_find,
            token_find,
            token: TokenDesk::default(),
            tabs: Tabs::default(),
            perps: Default::default(),
            portfolio: Portfolio::default(),
            trade: Trade::new(),
            perp_trade: PerpTrade::default(),
            perp_fields,
            tracker: Tracker::load(),
            track_address,
            track_name,
            tracker_error: None,
            active: window.is_window_active(),
            toasts: Vec::new(),
            resizing: false,
            last_touch: Instant::now(),
            seen: 0,
            redrawn: Instant::now(),
            sections: HashMap::new(),
            dark: None,
            viewport: window.viewport_size(),
            just_shut: true,
            fps: cx.new(|_| FpsMeter::new()),
            strips: cx.new(|_| crate::carousel::Strips::default()),
            _tick: tick,
            _subs: subs,
        };
        desk.trade.slippage_bps = desk.prefs.slippage_bps;
        // The tabs kept, on the New tab: there is nothing to enter.
        desk.tabs = Tabs::restore(&desk.prefs.tabs);
        // The zoom's actions are the app's, so their keys work with nothing
        // focused; the desk keeps the zoom in the prefs.
        let zoom_to = |step: fn(f32) -> f32| {
            let desk = cx.entity().downgrade();
            move |cx: &mut App| {
                let _ = desk.update(cx, |d, cx| d.zoom(step(zoom::get()), cx));
            }
        };
        let (bigger, smaller, reset) = (zoom_to(|z| zoom::next(z, 1)), zoom_to(|z| zoom::next(z, -1)), zoom_to(|_| 1.));
        let app: &mut App = cx;
        app.on_action(move |_: &zoom::In, cx| bigger(cx));
        app.on_action(move |_: &zoom::Out, cx| smaller(cx));
        app.on_action(move |_: &zoom::Reset, cx| reset(cx));
        crate::tabs::on_actions(cx.entity().downgrade(), window.window_handle(), cx);
        desk.fit_zoom(cx);
        desk.show_settings(window, cx);
        desk.apply_theme(window, cx);
        desk.read_clip(cx);
        desk
    }

    pub fn apply_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dark = self.prefs.appearance.is_dark(window);
        if self.dark != Some(dark) {
            self.dark = Some(dark);
            theme::apply(dark, cx);
            window.refresh();
        }
    }

    /// The zoom the trader picked (Ctrl + / Ctrl − / Ctrl 0), kept for the
    /// next run: a step up the window does not hold is not taken.
    fn zoom(&mut self, to: f32, cx: &mut Context<Self>) {
        if to > zoom::get() && to > zoom::fit(self.viewport) + 0.001 {
            return;
        }
        if to != self.prefs.zoom {
            self.prefs.zoom = to;
            self.prefs.save();
        }
        self.fit_zoom(cx);
    }

    /// The picked zoom as far as the window holds it. Every view draws
    /// again when it changes, at the new size.
    fn fit_zoom(&mut self, cx: &mut Context<Self>) {
        let z = self.prefs.zoom.min(zoom::fit(self.viewport));
        if (z - zoom::get()).abs() < 0.001 {
            return;
        }
        zoom::set(z);
        if let Some(dark) = self.dark {
            theme::apply(dark, cx);
        }
        cx.refresh_windows();
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        // Read before the tape is: an event after it is a change next tick.
        let seen = self.engine.changes();
        let mut changed = std::mem::replace(&mut self.seen, seen) != seen;
        let status = self.engine.status();
        let plan = self.engine.plan();
        changed |= status != self.status || plan != self.plan;
        self.status = status;
        self.plan = plan;
        let was_unlocked = self.dev.unlocked;
        let dev = self.device.view();
        changed |= dev.changes != self.dev.changes;
        self.dev = dev;
        if was_unlocked && !self.dev.unlocked {
            self.sidebar = SidebarState::default();
            self.close_add(cx);
            self.wallet = None;
            self.just_shut = true;
        }
        if !was_unlocked && self.dev.unlocked && *self.page() == Page::NewTab {
            self.new_tab.focus = true;
        }
        self.add_answered(cx);
        // Swaps the trader chose not to review are approved as they come: the
        // signer has already refused one past its caps. A send and a perp
        // order are always shown.
        if !self.prefs.ask_review {
            if let Some(r) = self.dev.review.as_ref().filter(|r| !r.always_asks()) {
                self.device.decide(r.id, true);
            }
        }
        // The balances of the wallets on screen, streamed while unlocked.
        let wallets: Vec<String> = if self.dev.unlocked {
            self.dev.wallets.iter().map(|w| w.address.clone()).collect()
        } else {
            Vec::new()
        };
        self.engine.follow_wallets(&wallets);
        // The logos no page drew for a while are let go.
        for img in self.logos.evict() {
            img.remove_asset(cx);
        }
        let toasts = self.toasts.len();
        self.toasts.retain(|t| t.at.elapsed() < if t.text.len() > 80 { 2 * TOAST_FOR } else { TOAST_FOR });
        changed |= self.toasts.len() != toasts;
        // The tabs' caps, whatever the page.
        changed |= self.tabs.tick(&self.engine);
        // The tracked wallets' tape and catch-up, whatever the page.
        changed |= self.tracker_tick(cx);
        // The Monitor's columns alone show what the chain's trades moved.
        let mut columns = false;
        match self.page().clone() {
            Page::Monitor => {
                // The chain's trades move no change of the engine's: those
                // of the tokens on screen do.
                columns = self.monitor.tick(&self.engine);
            }
            Page::Discover => {
                self.engine.watch(&[]);
                // Likewise: the trades of the tokens on the board.
                changed |= self.discover.tick(&self.engine);
            }
            Page::Token(mint) => {
                self.token.tick(&self.engine, &mint);
                changed |= self.trade_tick(&mint, cx);
                self.token_chart_tick(&mint, cx);
                // A trade just heard dims its row, a tick at a time.
                changed |= self.token.lit();
            }
            Page::Perp(id) => {
                self.perps.tick(&self.engine, &id);
                self.perp_chart_tick(cx);
            }
            _ => self.engine.watch(&[]),
        }
        changed |= self.trade_progress();
        changed |= self.perp_progress();
        changed |= self.transfer_progress();
        // A review counts its seconds down: none skipped.
        changed |= self.dev.review.is_some();
        if changed || self.redrawn.elapsed() >= REDRAW_EVERY {
            self.redrawn = Instant::now();
            self.monitor.gen += 1;
            cx.notify();
        } else if columns {
            // The rest of the window stays as it was drawn.
            self.monitor.gen += 1;
            self.redraw_parts(&["monitor-0", "monitor-1", "monitor-2"], cx);
        }
    }

    /// The trader is here: the device's lock time starts again.
    fn touch(&mut self) {
        if self.last_touch.elapsed() >= TOUCH_EVERY {
            self.last_touch = Instant::now();
            self.device.touch();
        }
    }

    // ------------------------------------------------------------ navigation

    /// Opens `page` where it goes: its tab, else the tab on screen
    /// (`tabs.rs`).
    pub fn go(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        // A page opened from a wallet's dialog shows over it.
        self.close_wallet(cx);
        let moved = self.tabs.go(page);
        self.tabs_moved(moved, window, cx);
    }

    /// Opens `page` in a tab behind the one on screen, which stays.
    pub fn go_behind(&mut self, page: Page, cx: &mut Context<Self>) {
        if self.tabs.go_behind(page) {
            self.keep_tabs();
            cx.notify();
        }
    }

    /// Opens `page` behind the one on screen or where it goes, as a click
    /// asked (`Opens`).
    pub fn go_to(&mut self, page: Page, behind: bool, window: &mut Window, cx: &mut Context<Self>) {
        if behind {
            self.go_behind(page, cx);
        } else {
            self.go(page, window, cx);
        }
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let moved = self.tabs.back();
        self.tabs_moved(moved, window, cx);
    }

    fn forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let moved = self.tabs.forward();
        self.tabs_moved(moved, window, cx);
    }

    /// A page came on screen, opened or its tab picked: what it starts from.
    pub fn entered(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Left under the pointer, a column holds still till the pointer
        // moves over it again.
        self.monitor.hovered = [false; 3];
        self.discover.hovered = false;
        self.wallet = None;
        if self.preset_edit.is_some() {
            self.edit_presets(None, window, cx);
        }
        match self.page().clone() {
            Page::Token(mint) => {
                if self.token.mint != mint {
                    self.token = TokenDesk::open(mint);
                    self.trade.reset();
                    self.amount.update(cx, |s, cx| s.set_value("", window, cx));
                    self.token_find.update(cx, |s, cx| s.set_value("", window, cx));
                }
                self.token.resume();
            }
            Page::Perp(id) => self.perps.open(id),
            Page::NewTab => self.new_tab.focus = true,
            _ => {}
        }
        cx.notify();
    }

    pub fn remember(&mut self, r: Recent) {
        self.prefs.remember(r);
    }

    pub fn toast(&mut self, text: impl Into<SharedString>, color: Hsla, link: Option<String>) {
        self.toasts.push(Toast {
            text: text.into(),
            color,
            link,
            at: Instant::now(),
        });
        if self.toasts.len() > 3 {
            self.toasts.remove(0);
        }
    }

    // ------------------------------------------------------------ title bar

    /// The title bar, as a part of its own (`section.rs`): drawn with the
    /// desk, its hovers its own.
    fn titlebar_part(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.titlebar(window, cx).into_any_element()
    }

    fn titlebar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.pal();
        let sidebar_w = self.sidebar_width();
        // The ping badge leads the title bar (on a Mac it is at the right,
        // where Windows has its close button); shut, it pushes the tools
        // and the tabs right.
        let shut = if self.prefs.sidebar_open || PING_AT_RIGHT { 0. } else { PING_W + 8. };
        let right_pad = 6. + CAPTIONS + if PING_AT_RIGHT { PING_W + 10. } else { 0. };
        let left_pad = (sidebar_w + 16.).max(104. + TRAFFIC_LIGHTS + shut);
        let tab = self.tabs.current();
        let (can_back, can_forward) = (tab.can_back(), tab.can_forward());

        let open = self.prefs.sidebar_open;
        // Sidebar open: the tools sit at its right edge; shut, at the left.
        let cluster = h_flex()
            .absolute()
            .top_0()
            .left_0()
            .h(px(TITLEBAR))
            .pt(px(4.))
            .items_center()
            .when(open, |d| d.w(px(sidebar_w)).justify_end().pr(px(8.)))
            .when(!open, |d| d.pl(px(10. + TRAFFIC_LIGHTS + shut)))
            .child(
                ui::tool("sidebar", "panel-left", if self.prefs.sidebar_open { "Hide the sidebar" } else { "Show the sidebar" }, &p, true)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.prefs.sidebar_open = !this.prefs.sidebar_open;
                        this.prefs.save();
                        cx.notify();
                    })),
            )
            .child(
                h_flex()
                    .ml(px(8.))
                    .gap(px(2.))
                    .child(
                        ui::tool("back", "arrow-left", "Back", &p, can_back)
                            .on_click(cx.listener(|this, _, window, cx| this.back(window, cx))),
                    )
                    .child(
                        ui::tool("forward", "arrow-right", "Forward", &p, can_forward)
                            .on_click(cx.listener(|this, _, window, cx| this.forward(window, cx))),
                    ),
            );

        let header = h_flex()
            .absolute()
            .top_0()
            .left(px(left_pad))
            .right(px(right_pad))
            .h(px(TITLEBAR))
            .pt(px(4.))
            .gap(px(6.))
            .items_center()
            .child(self.tab_strip(cx));

        titlebar_frame(window, &p).child(self.ping_badge(&p)).child(cluster).child(header)
    }

    /// The server's ping, as a small pill at the title bar's side: a dot
    /// tinted by how fast it answers, and the milliseconds. The socket's
    /// ping and pong, every few seconds (`engine.rs`).
    fn ping_badge(&self, p: &Palette) -> impl IntoElement {
        let place = h_flex().absolute().top_0().h(px(TITLEBAR)).pt(px(4.)).items_center();
        let place = if PING_AT_RIGHT { place.right(px(10.)) } else { place.left(px(10. + TRAFFIC_LIGHTS)) };
        match self.prefs.badge {
            // Its own view: drawn only here, it asks for the frames it counts.
            Badge::Fps => place.child(self.fps.clone()),
            Badge::Ping => {
                let host = self.engine.host();
                let (color, word, about) = match (&self.status.link, self.status.ping_ms) {
                    (Link::Down(_), _) => (p.danger, "Offline".to_string(), "The connection is down".to_string()),
                    (Link::Polled, _) => (
                        p.muted,
                        "Free".to_string(),
                        "solana.dad free: one call a second, no live feeds. A solana.dad key streams everything.".to_string(),
                    ),
                    (Link::Connecting, _) | (_, None) => (p.warning, "···".to_string(), "Connecting".to_string()),
                    (Link::Live, Some(ms)) => {
                        let color = match ms {
                            0..=120 => p.success,
                            121..=300 => p.warning,
                            _ => p.danger,
                        };
                        (color, format!("{ms} ms"), "Round trip to the server".to_string())
                    }
                };
                place.child(fps::pill(color, word, format!("{host}\n{about}"), p))
            }
        }
    }

    pub fn sidebar_width(&self) -> f32 {
        if self.prefs.sidebar_open {
            self.prefs.sidebar_width
        } else {
            0.
        }
    }

    fn toasts_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.pal();
        let mut col = v_flex()
            .absolute()
            .bottom(px(16.))
            .left_0()
            .right_0()
            .items_center()
            .gap(px(6.));
        for (i, t) in self.toasts.iter().enumerate() {
            let link = t.link.clone();
            col = col.child(
                h_flex()
                    .id(("toast", i))
                    .max_w(px(520.))
                    .min_h(px(36.))
                    .py(px(8.))
                    .pl(px(12.))
                    .pr(px(14.))
                    .gap(px(10.))
                    .items_center()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(p.border_strong)
                    .bg(p.overlay)
                    .shadow(vec![BoxShadow {
                        color: hsla(0., 0., 0., if p.dark { 0.45 } else { 0.12 }),
                        offset: point(px(0.), px(8.)),
                        blur_radius: px(20.),
                        spread_radius: px(-4.),
                        inset: false,
                    }])
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text)
                    .occlude()
                    .child(ui::dot(t.color))
                    .child(div().min_w_0().line_clamp(5).child(t.text.clone()))
                    .when_some(link, |d, url| {
                        let (muted, text, edge) = (p.muted, p.text, p.hairline(0.16));
                        d.cursor_pointer()
                            .group("toast-link")
                            .hover(move |s| s.border_color(edge))
                            .child(
                                ui::icon("external-link")
                                    .size(px(13.))
                                    .text_color(muted)
                                    .group_hover("toast-link", move |s| s.text_color(text)),
                            )
                            .on_click(move |_, _, cx| cx.open_url(&url))
                    }),
            );
        }
        col
    }
}

/// The title bar without its tools: the drag region, under everything that
/// takes a click, and Windows' caption buttons. The lock's title bar whole.
pub fn titlebar_frame(window: &Window, p: &Palette) -> Stateful<Div> {
    let drag = div()
        .id("drag")
        .absolute()
        .size_full()
        .window_control_area(WindowControlArea::Drag);
    // Windows hit-tests the drag area itself; macOS and Linux leave the move
    // to the app (`app_owns_titlebar_drag`), and macOS' double click follows
    // the user's Dock setting (zoom or minimize).
    let drag = if cfg!(windows) {
        drag.on_double_click(|_, window, _| window.zoom_window())
    } else {
        drag.on_mouse_down(MouseButton::Left, |ev, window, _| {
            if ev.click_count < 2 {
                window.start_window_move();
            } else if cfg!(target_os = "macos") {
                window.titlebar_double_click();
            } else {
                window.zoom_window();
            }
        })
    };
    div()
        .id("titlebar")
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .h(px(TITLEBAR))
        .child(drag)
        .when(cfg!(windows), |d| d.child(captions(window, p)))
}

/// Windows' caption buttons, drawn as Windows draws them (Segoe Fluent Icons)
/// and handed to the system by area, so Snap Layouts work.
fn captions(window: &Window, p: &Palette) -> impl IntoElement {
    let max_glyph = if window.is_maximized() { "\u{e923}" } else { "\u{e922}" };
    let button = |id: &'static str, glyph: &'static str, area: WindowControlArea, close: bool| {
        let hover_bg = if close { rgb(0xe81123).into() } else { p.hover };
        let hover_fg = if close { white() } else { p.text };
        div()
            .id(id)
            .w(px(36.))
            .h(px(TITLEBAR))
            .flex()
            .items_center()
            .justify_center()
            .font_family("Segoe Fluent Icons")
            .text_size(px(10.))
            .text_color(p.text)
            .occlude()
            .window_control_area(area)
            .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
            .child(glyph)
    };
    h_flex()
        .absolute()
        .top_0()
        .right_0()
        .h(px(TITLEBAR))
        .child(button("min", "\u{e921}", WindowControlArea::Min, false))
        .child(button("max", max_glyph, WindowControlArea::Max, false))
        .child(button("close", "\u{e8bb}", WindowControlArea::Close, true))
}

pub fn is_pubkey(s: &str) -> bool {
    (32..=44).contains(&s.len())
        && s.chars().all(|c| c.is_ascii_alphanumeric() && !matches!(c, '0' | 'O' | 'I' | 'l'))
}

impl Render for Desk {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.dev.unlocked {
            return self.lock_view(window, cx).into_any_element();
        }
        self.count_deferred(window, cx);
        let p = cx.pal();
        let sidebar_w = self.sidebar_width();
        let review = self.dev.review.clone().filter(|r| self.prefs.ask_review || r.always_asks());
        let titlebar = self.part("titlebar", Desk::titlebar_part, cx);
        let body = self.page_view(window, cx);
        let wallet = self.wallet.clone().map(|a| self.wallet_dialog(&a, cx).into_any_element());
        let transfer = self.transfer_open().then(|| self.transfer_dialog(cx).into_any_element());
        self.add_forget(window, cx);
        let add = self.add_open().then(|| self.add_wallet_dialog(cx).into_any_element());
        div()
            .id("desk")
            .size_full()
            .relative()
            .bg(p.shell)
            .text_color(p.text)
            .font_family(assets::SANS)
            .text_size(px(14.))
            .capture_any_mouse_down(cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                this.touch();
                // A mouse's own back and forward, as a browser takes them.
                match ev.button {
                    MouseButton::Navigate(NavigationDirection::Back) => this.back(window, cx),
                    MouseButton::Navigate(NavigationDirection::Forward) => this.forward(window, cx),
                    _ => {}
                }
            }))
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                this.touch();
                let k = &ev.keystroke;
                if k.modifiers.control && k.key == "k" && this.dev.review.is_none() {
                    this.find_anything(window, cx);
                    cx.stop_propagation();
                    return;
                }
                if k.modifiers.control && k.key == "f" && *this.page() == Page::Settings {
                    this.settings_find.update(cx, |s, cx| s.focus(window, cx));
                    cx.stop_propagation();
                    return;
                }
                if k.key == "escape" && this.dev.review.is_none() {
                    if this.sidebar.menu.take().is_some() {
                        cx.notify();
                        cx.stop_propagation();
                    } else if this.add_open() {
                        this.close_add(cx);
                        cx.stop_propagation();
                    } else if this.transfer_open() {
                        this.close_transfer(cx);
                        cx.stop_propagation();
                    } else if this.wallet.is_some() {
                        this.close_wallet(cx);
                        cx.stop_propagation();
                    } else if *this.page() == Page::NewTab && this.new_tab_clear(window, cx) {
                        cx.stop_propagation();
                    }
                }
            }))
            .when(self.resizing, |d| {
                d.cursor_col_resize()
                    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                        let w = zoom::logical(ev.position.x);
                        this.prefs.sidebar_width = w.clamp(SIDEBAR_MIN, SIDEBAR_MAX);
                        cx.notify();
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.resizing = false;
                            this.prefs.save();
                            cx.notify();
                        }),
                    )
            })
            .child(
                h_flex()
                    .size_full()
                    .when(sidebar_w > 0., |d| {
                        let style = StyleRefinement::default().w(px(sidebar_w)).h_full().flex_none();
                        d.child(self.section("sidebar", style, Desk::sidebar_section, cx))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .pt(px(TITLEBAR))
                            .child(body),
                    ),
            )
            .when(sidebar_w > 0., |d| {
                d.child(
                    div()
                        .id("seam")
                        .group("seam")
                        .absolute()
                        .top(px(TITLEBAR))
                        .bottom_0()
                        .left(px(sidebar_w - 10.))
                        .w(px(20.))
                        .cursor_col_resize()
                        // The sidebar's edge, brighter while it can be dragged.
                        .child({
                            let line = p.border_strong;
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left(px(9.))
                                .w(px(2.))
                                .when(self.resizing, |d| d.bg(line))
                                .when(!self.resizing, |d| d.group_hover("seam", move |s| s.bg(line)))
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.resizing = true;
                                cx.notify();
                            }),
                        ),
                )
            })
            .child(titlebar)
            .children(wallet)
            .children(transfer)
            .children(add)
            .child(self.toasts_view(cx))
            .when_some(review, |d, r| d.child(self.review_dialog(&r, cx)))
            .into_any_element()
    }
}

/// A click handler that calls a method of the desk with a value.
pub fn pick<T: 'static>(
    cx: &mut Context<Desk>,
    f: impl Fn(&mut Desk, &T, &mut Window, &mut Context<Desk>) + 'static,
) -> ui::OnPick<T> {
    let listener = cx.listener(move |this, v: &T, window, cx| f(this, v, window, cx));
    Rc::new(listener)
}

/// An element clicked as a browser's link.
pub trait Opens {
    /// `open` is told whether its page goes in a tab behind the one on
    /// screen (a Ctrl-click, the middle button) or where it goes (`tabs.rs`).
    fn opens(self, cx: &mut Context<Desk>, open: impl Fn(&mut Desk, bool, &mut Window, &mut Context<Desk>) + 'static) -> Self;
}

impl Opens for Stateful<Div> {
    fn opens(self, cx: &mut Context<Desk>, open: impl Fn(&mut Desk, bool, &mut Window, &mut Context<Desk>) + 'static) -> Self {
        let open = Rc::new(open);
        let middle = open.clone();
        self.on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| open(this, ev.modifiers().control, window, cx)))
            .on_aux_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                if ev.is_middle_click() {
                    middle(this, true, window, cx);
                }
            }))
    }
}
