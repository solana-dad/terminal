//! **Settings**, minimal and compact: a slim list of sections at the left,
//! and at the right flat groups of hairline-divided rows, each a title,
//! what it means in a line, and its control on the right.

use dad_desktop_engine::dad_vault::device::REVIEW_TTL;
use dad_desktop_engine::{Access, Connection, Lane, Link};
use gpui_kit::component::input::Input;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit::component::{h_flex, v_flex, Sizable as _};

use crate::prefs;
use crate::shell::{pick, Desk};
use crate::lock::MIN_PASSWORD;
use crate::sidebar::take;
use crate::fps::Badge;
use crate::theme::{Appearance, Pal, Palette};
use crate::ui::{self, Tone, TipExt as _};
use crate::fmt;
use crate::zoom::px;

/// A row's field: an input on a faint wash with a hairline, `w` wide, as
/// tall as the rows' buttons.
fn field(input: Input, w: f32, p: &Palette) -> Div {
    div()
        .w(px(w))
        .h(px(28.))
        .px(px(8.))
        .flex()
        .flex_none()
        .items_center()
        .rounded(px(6.))
        .bg(p.wash(0.04))
        .border_1()
        .border_color(p.border_strong)
        .child(div().flex_1().child(input.appearance(false).small()))
}

/// A value shown as it is, not a control: right-aligned words, tabular
/// figures.
fn value(text: impl Into<SharedString>, p: &Palette) -> Div {
    div()
        .flex_none()
        .text_size(px(13.))
        .font_features(ui::tabular())
        .text_color(p.body)
        .child(text.into())
}

impl Desk {
    /// The settings into their fields. A field that already shows its value
    /// is left alone, its caret with it.
    pub fn show_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let c = self.prefs.connection.clone();
        let vault = self.prefs.vault.as_ref().map(|v| v.display().to_string());
        for (input, value) in [
            (&self.fee, fmt::atoms_plain(c.priority_lamports, 9)),
            (&self.fee_cap, fmt::atoms_plain(self.prefs.max_fee_lamports, 9)),
            (&self.slippage_cap, (self.prefs.max_slippage_bps as f64 / 100.).to_string()),
            (&self.slippage, (self.trade.slippage_bps as f64 / 100.).to_string()),
            (&self.perp_fields.slippage, (self.perp_trade.slippage_bps as f64 / 100.).to_string()),
            (&self.vault_file, vault.unwrap_or_default()),
            (&self.dad_key, self.prefs.dad.key.clone().unwrap_or_default()),
            (&self.own_rpc, self.prefs.dad.rpc.clone().unwrap_or_default()),
        ] {
            if input.read(cx).value().as_ref() != value.as_str() {
                input.update(cx, |s, cx| s.set_value(value, window, cx));
            }
        }
    }

    /// The fee's field, kept and handed to the engine: the next swap's.
    pub fn save_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut c = self.prefs.connection.clone();
        let fee = self.fee.read(cx).value().trim().to_string();
        let zero = !fee.is_empty() && fee.chars().all(|c| c == '0' || c == '.');
        // A fee that does not read stays as it was.
        if let Some(l) = fmt::parse_amount(&fee, 9).or(zero.then_some(0)) {
            c.priority_lamports = l;
        }
        let c = prefs::clean(c, self.prefs.max_fee_lamports);
        if c != self.prefs.connection {
            self.prefs.connection = c.clone();
            self.prefs.save();
            self.engine.configure(c);
        }
        self.show_settings(window, cx);
        cx.notify();
    }

    /// The solana.dad key and the trader's RPC as typed: kept, and the
    /// engine connects again when they changed. What does not read is none.
    pub fn save_dad(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = Connection {
            key: Some(self.dad_key.read(cx).value().to_string()),
            rpc: Some(self.own_rpc.read(cx).value().to_string()),
            host: self.prefs.dad.host.clone(),
        };
        self.set_connection(typed, cx);
        self.show_settings(window, cx);
    }

    /// The signer's caps, kept and handed to the device: what is asked next
    /// is read against them. A value that does not read stays as it was; one
    /// out of bounds is held to them (`prefs::clean_policy`). The fee and the
    /// order panel's slippage follow a cap that went under them.
    pub fn save_caps(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fee = fmt::parse_amount(&self.fee_cap.read(cx).value(), 9).unwrap_or(self.prefs.max_fee_lamports);
        let slippage = prefs::parse_percent_bps(&self.slippage_cap.read(cx).value())
            .unwrap_or(self.prefs.max_slippage_bps as u32);
        let policy = prefs::clean_policy(fee, slippage);
        if policy != self.prefs.policy() {
            self.prefs.max_fee_lamports = policy.max_priority_lamports;
            self.prefs.max_slippage_bps = policy.max_slippage_bps;
            self.device.set_policy(policy);
            let c = prefs::clean(self.prefs.connection.clone(), policy.max_priority_lamports);
            if c != self.prefs.connection {
                self.prefs.connection = c.clone();
                self.engine.configure(c);
            }
            let cap = policy.max_slippage_bps as u32;
            self.prefs.slippage_bps = self.prefs.slippage_bps.min(cap);
            self.trade.slippage_bps = self.trade.slippage_bps.min(cap);
            self.perp_trade.slippage_bps = self.perp_trade.slippage_bps.min(cap);
            self.prefs.save();
        }
        self.show_settings(window, cx);
        cx.notify();
    }

    /// The wallet file's field, kept. The vault opens its file at start
    /// only, so another one starts the app again on its own.
    pub fn save_vault(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let vault = prefs::clean_vault(&self.vault_file.read(cx).value());
        if vault != self.prefs.vault {
            self.prefs.vault = vault;
            self.prefs.save();
        }
        self.show_settings(window, cx);
        if self.prefs.vault_path() != self.device.path() {
            self.restart(cx);
        }
        cx.notify();
    }

    /// The new process first, then this one quits. Nothing is lost but the
    /// vault's unlock: the settings are already written.
    fn restart(&mut self, cx: &mut Context<Self>) {
        let exe = std::env::current_exe();
        let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
        // Off the listener: on Windows a spawn pumps the message loop.
        cx.spawn(async move |this, cx| {
            match exe.and_then(|exe| std::process::Command::new(exe).args(args).spawn()) {
                Ok(_) => cx.update(|cx| cx.quit()),
                Err(e) => {
                    let _ = this.update(cx, |this, cx| {
                        let p = cx.pal();
                        this.toast(format!("Restart failed: {e}"), p.danger, None);
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }
}

/// Settings' sections: one page each, picked in the list at the left.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SettingsTab {
    #[default]
    Appearance,
    About,
    Vault,
    Signing,
    Connection,
    Plan,
}

/// Every setting by name, its section and the words it is found by: the
/// New tab's search lists them (`pages/new_tab.rs`).
pub const SETTINGS_INDEX: &[(&str, SettingsTab, &str)] = &[
    ("Theme", SettingsTab::Appearance, "dark light system appearance mode color"),
    ("Title bar badge", SettingsTab::Appearance, "ping fps frames latency"),
    ("Version", SettingsTab::About, "about platform build app"),
    ("Credits", SettingsTab::About, "geist lucide font icons license"),
    ("Lock now", SettingsTab::Vault, "vault lock unlocked status"),
    ("Wallet file", SettingsTab::Vault, "vault path file location restart"),
    ("Change password", SettingsTab::Vault, "password vault current new confirm"),
    ("Swaps only", SettingsTab::Signing, "signer policy refuse"),
    ("Review", SettingsTab::Signing, "approval ask confirm sign"),
    ("Fee cap", SettingsTab::Signing, "priority limit max signer"),
    ("Slippage cap", SettingsTab::Signing, "limit max signer"),
    ("Priority fee", SettingsTab::Signing, "fee tip land faster"),
    ("Preflight", SettingsTab::Signing, "simulate skip"),
    ("MEV protection", SettingsTab::Signing, "jito sandwich protected"),
    ("solana.dad key", SettingsTab::Connection, "api key paid plan free rpc.solana.dad account"),
    ("Your RPC", SettingsTab::Connection, "custom own node endpoint send transactions balances"),
    ("Link status", SettingsTab::Connection, "hub sync live offline free polled"),
    ("Book", SettingsTab::Connection, "pools route"),
    ("Access", SettingsTab::Plan, "plan check again"),
    ("Lanes", SettingsTab::Plan, "rate limit calls plan read heavy send"),
    ("Live tape", SettingsTab::Plan, "feed stream subscriptions"),
];

impl SettingsTab {
    /// The list's groups, in order.
    const GROUPS: [(&'static str, &'static [SettingsTab]); 3] = [
        ("General", &[SettingsTab::Appearance, SettingsTab::About]),
        ("Security", &[SettingsTab::Vault, SettingsTab::Signing]),
        ("Network", &[SettingsTab::Connection, SettingsTab::Plan]),
    ];

    const ALL: [SettingsTab; 6] = [
        SettingsTab::Appearance,
        SettingsTab::About,
        SettingsTab::Vault,
        SettingsTab::Signing,
        SettingsTab::Connection,
        SettingsTab::Plan,
    ];

    fn id(self) -> &'static str {
        match self {
            Self::Appearance => "settings-appearance",
            Self::About => "settings-about",
            Self::Vault => "settings-vault",
            Self::Signing => "settings-signing",
            Self::Connection => "settings-connection",
            Self::Plan => "settings-plan",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::About => "About",
            Self::Vault => "Vault",
            Self::Signing => "Signing",
            Self::Connection => "Connection",
            Self::Plan => "Plan",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Appearance => "sliders-horizontal",
            Self::About => "package",
            Self::Vault => "lock",
            Self::Signing => "shield-check",
            Self::Connection => "globe",
            Self::Plan => "key-round",
        }
    }

    fn blurb(self) -> &'static str {
        match self {
            Self::Appearance => "How the window looks.",
            Self::About => "This app, and what it is built with.",
            Self::Vault => "The encrypted file that holds your wallets.",
            Self::Signing => "What the signer accepts, and how orders are sent.",
            Self::Connection => "solana.dad, free or with your key, and your own RPC if you have one.",
            Self::Plan => "What solana.dad lets this connection call, as it answered.",
        }
    }
}

/// A row's unit, inside its field: `SOL`, `%`.
fn unit(text: &'static str, p: &Palette) -> Div {
    div().text_size(px(12.)).text_color(p.faint).child(text)
}

/// A group's rows as they are added, those the search keeps: a row is kept
/// when every word typed is in its title, what it says, its group's name or
/// its section's.
struct Rows {
    find: String,
    scope: String,
    title: &'static str,
    p: Palette,
    list: Div,
    n: usize,
}

impl Rows {
    fn new(find: &str, tab: SettingsTab, title: &'static str, p: &Palette) -> Rows {
        Rows {
            find: find.trim().to_lowercase(),
            scope: format!("{} {}", tab.label(), title).to_lowercase(),
            title,
            p: *p,
            list: v_flex(),
            n: 0,
        }
    }

    fn row(mut self, title: impl Into<SharedString>, desc: impl Into<SharedString>, control: impl IntoElement) -> Rows {
        let (title, desc): (SharedString, SharedString) = (title.into(), desc.into());
        let hay = format!("{} {} {}", title.to_lowercase(), desc.to_lowercase(), self.scope);
        if self.find.split_whitespace().all(|w| hay.contains(w)) {
            self.list = self.list.child(row(self.n == 0, title, desc, control, &self.p));
            self.n += 1;
        }
        self
    }

    /// The group, unless the search left none of its rows.
    fn done(self) -> Option<Div> {
        (self.n > 0).then(|| group(self.title, self.list, &self.p))
    }
}

/// A section's groups, unless the search left none.
fn stack(groups: impl IntoIterator<Item = Option<Div>>) -> Option<Div> {
    let groups: Vec<Div> = groups.into_iter().flatten().collect();
    (!groups.is_empty()).then(|| v_flex().gap(px(24.)).children(groups))
}

/// A row's action: `ui::button` at the scale's small size (28 tall).
fn small(button: Stateful<Div>) -> Stateful<Div> {
    button.h(px(28.)).px(px(10.)).text_size(px(12.5))
}

/// A row: its words at the left, its control at the right, a hairline
/// above every row but a group's first.
fn row(first: bool, title: impl Into<SharedString>, desc: impl Into<SharedString>, control: impl IntoElement, p: &Palette) -> Div {
    let desc: SharedString = desc.into();
    h_flex()
        .mx(px(16.))
        .py(px(10.))
        .min_h(px(56.))
        .gap(px(16.))
        .items_center()
        .when(!first, |d| d.border_t_1().border_color(p.border))
        .child(
            v_flex()
                .flex_1()
                .min_w(px(140.))
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(18.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text)
                        .child(title.into()),
                )
                .when(!desc.is_empty(), |d| {
                    d.child(div().text_size(px(12.)).line_height(px(16.)).text_color(p.muted).child(desc))
                }),
        )
        .child(control)
}

/// A group of a section: its name, sentence case, over a card of its rows.
fn group(title: &'static str, rows: Div, p: &Palette) -> Div {
    v_flex()
        .gap(px(8.))
        .child(ui::section_label(title, p).px(px(2.)))
        .child(ui::card(p).child(rows))
}

impl Desk {
    /// Another section. A field left by a click that took no focus has not
    /// said it is left: what it holds is kept first.
    pub fn open_settings_tab(&mut self, tab: SettingsTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_tab == tab {
            return;
        }
        self.save_connection(window, cx);
        self.save_caps(window, cx);
        self.settings_tab = tab;
        cx.notify();
    }

    /// The link's word and its color: the closed access first, then how far
    /// the hub, the pools and the markets are in sync.
    pub fn link_state(&self, p: &Palette) -> (String, Hsla) {
        match &self.status.link {
            _ if self.plan.access.closed() => (self.plan.access.label().to_lowercase(), p.danger),
            Link::Polled if self.status.hub => ("free".into(), p.success),
            Link::Polled => ("free, syncing".into(), p.warning),
            Link::Live if self.status.hub => (self.status.origin.clone().unwrap_or_else(|| "live".into()), p.success),
            Link::Live => ("syncing".into(), p.warning),
            Link::Connecting => ("connecting".into(), p.warning),
            Link::Down(_) => ("offline".into(), p.danger),
        }
    }

    /// A section's groups, those rows the search `q` keeps; `None` when it
    /// keeps none.
    fn settings_section(&mut self, tab: SettingsTab, q: &str, cx: &mut Context<Self>) -> Option<Div> {
        match tab {
            SettingsTab::Appearance => self.appearance_section(q, cx),
            SettingsTab::About => self.about_section(q, cx),
            SettingsTab::Vault => self.vault_section(q, cx),
            SettingsTab::Signing => self.signing_section(q, cx),
            SettingsTab::Connection => self.connection_section(q, cx),
            SettingsTab::Plan => self.plan_section(q, cx),
        }
    }

    pub fn settings_view(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.pal();
        let tab = self.settings_tab;
        let q = self.settings_find.read(cx).value().trim().to_string();
        let title = |text: SharedString, sub: SharedString| {
            v_flex()
                .gap(px(4.))
                .mb(px(24.))
                .child(
                    div()
                        .text_size(px(20.))
                        .line_height(px(26.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child(text),
                )
                .child(div().text_size(px(13.)).line_height(px(18.)).text_color(p.muted).child(sub))
        };

        // Searched: every section that keeps a row, one after the other.
        let (content, hits) = if q.is_empty() {
            let body = self.settings_section(tab, "", cx).unwrap_or_else(v_flex);
            (v_flex().child(title(tab.label().into(), tab.blurb().into())).child(body), None)
        } else {
            let mut hits = Vec::new();
            let mut found = v_flex().gap(px(28.));
            for t in SettingsTab::ALL {
                if let Some(body) = self.settings_section(t, &q, cx) {
                    hits.push(t);
                    found = found.child(
                        v_flex()
                            .gap(px(12.))
                            .child(
                                h_flex()
                                    .gap(px(8.))
                                    .items_center()
                                    .child(ui::icon(t.icon()).size(px(14.)).text_color(p.muted))
                                    .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(t.label())),
                            )
                            .child(body),
                    );
                }
            }
            let n = hits.len();
            let sub = match n {
                0 => "No setting matches.".to_string(),
                1 => "In 1 section.".to_string(),
                n => format!("In {n} sections."),
            };
            let content = v_flex()
                .child(title(format!("Results for \u{201c}{q}\u{201d}").into(), sub.into()))
                .when(n == 0, |d| d.child(ui::empty("search", "Nothing found", "Try another word: fee, password, theme, key...", &p)))
                .child(found);
            (content, Some(hits))
        };

        h_flex()
            .size_full()
            .child(self.settings_nav(hits.as_deref(), cx))
            .child(
                div().flex_1().min_w_0().h_full().child(
                    div().id(if q.is_empty() { tab.id() } else { "settings-results" }).size_full().overflow_y_scroll().child(
                        div().w_full().max_w(px(640.)).mx_auto().px(px(32.)).pt(px(28.)).pb(px(48.)).child(content),
                    ),
                ),
            )
    }

    /// The search field, over the list of sections.
    fn settings_search(&self, cx: &mut Context<Self>) -> Div {
        let p = cx.pal();
        let filled = !self.settings_find.read(cx).value().is_empty();
        h_flex()
            .h(px(28.))
            .mb(px(16.))
            .pl(px(8.))
            .pr(px(4.))
            .gap(px(6.))
            .items_center()
            .rounded(px(6.))
            .bg(p.wash(0.04))
            .border_1()
            .border_color(if filled { p.hairline(0.16) } else { p.border_strong })
            .child(ui::icon("search").size(px(13.)).text_color(if filled { p.muted } else { p.faint }))
            .child(div().flex_1().min_w_0().child(Input::new(&self.settings_find).appearance(false).small()))
            .when(filled, |d| {
                d.child(
                    div()
                        .id("settings-find-clear")
                        .size(px(18.))
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(|s| s.bg(p.hover))
                        .tip("Clear")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.settings_find.update(cx, |s, cx| s.set_value("", window, cx));
                            cx.notify();
                        }))
                        .child(ui::icon("x").size(px(12.)).text_color(p.muted)),
                )
            })
    }

    /// The search field, then the sections at the left, in their groups.
    /// Searched, those without a match are dimmed, and a click on one leaves
    /// the search for it.
    fn settings_nav(&self, hits: Option<&[SettingsTab]>, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = cx.pal();
        let (_, link) = self.link_state(&p);
        let mut nav = v_flex()
            .id("settings-nav")
            .w(px(200.))
            .h_full()
            .flex_none()
            .overflow_y_scroll()
            .px(px(10.))
            .pt(px(20.))
            .pb(px(12.))
            .border_r_1()
            .border_color(p.border)
            .child(self.settings_search(cx));
        // The groups carry no names here: a little room between them says it.
        for (i, (_, tabs)) in SettingsTab::GROUPS.iter().enumerate() {
            nav = nav.child(v_flex().gap(px(2.)).when(i > 0, |d| d.mt(px(14.))).children(tabs.iter().map(|&tab| {
                let on = hits.map_or(tab == self.settings_tab, |h| h.contains(&tab));
                let dim = hits.is_some_and(|h| !h.contains(&tab));
                let (hover, text) = (p.hover, p.text);
                h_flex()
                    .id(SharedString::from(format!("settings-tab-{}", tab.id())))
                    .h(px(28.))
                    .px(px(8.))
                    .gap(px(8.))
                    .items_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .occlude()
                    .when(on && hits.is_none(), |d| d.bg(p.selected).text_color(p.text))
                    .when(on && hits.is_some(), |d| d.text_color(p.text).hover(move |s| s.bg(hover)))
                    .when(!on, |d| d.text_color(p.muted).hover(move |s| s.bg(hover).text_color(text)))
                    .when(dim, |d| d.opacity(0.45))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.settings_find.update(cx, |s, cx| s.set_value("", window, cx));
                        this.open_settings_tab(tab, window, cx);
                        cx.notify();
                    }))
                    .child(ui::icon(tab.icon()).size(px(14.)).text_color(if on { p.text } else { p.muted }))
                    .child(div().flex_1().text_size(px(13.)).font_weight(FontWeight::MEDIUM).child(tab.label()))
                    .when(tab == SettingsTab::Connection, |d| d.child(ui::dot(link)))
            })));
        }
        nav
    }

    // ── General ─────────────────────────────────────────────────────────

    fn appearance_section(&mut self, q: &str, cx: &mut Context<Self>) -> Option<Div> {
        let p = cx.pal();
        let tab = SettingsTab::Appearance;
        let theme = Rows::new(q, tab, "Theme", &p).row(
            "Theme",
            "Dark, light, or as your system is set.",
            ui::segmented(
                "appearance",
                vec![
                    (Appearance::System, "System".into()),
                    (Appearance::Light, "Light".into()),
                    (Appearance::Dark, "Dark".into()),
                ],
                &self.prefs.appearance,
                &p,
                pick(cx, |this, a: &Appearance, window, cx| {
                    this.prefs.appearance = *a;
                    this.prefs.save();
                    this.apply_theme(window, cx);
                }),
            ),
        );
        let title_bar = Rows::new(q, tab, "Title bar", &p).row(
            "Badge",
            "The server's ping, or the frames the window draws a second: the screen's refresh rate at best.",
            ui::segmented(
                "badge",
                vec![(Badge::Ping, "Ping".into()), (Badge::Fps, "FPS".into())],
                &self.prefs.badge,
                &p,
                pick(cx, |this, b: &Badge, _, cx| {
                    this.prefs.badge = *b;
                    this.prefs.save();
                    cx.notify();
                }),
            ),
        );
        stack([theme.done(), title_bar.done()])
    }

    fn about_section(&mut self, q: &str, cx: &mut Context<Self>) -> Option<Div> {
        let p = cx.pal();
        let tab = SettingsTab::About;
        let app = Rows::new(q, tab, "Application", &p)
            .row(
                "terminal",
                "Trade, track and manage Solana wallets, with 0 platform fees. Everything runs on this computer; data from solana.dad.",
                h_flex()
                    .gap(px(10.))
                    .items_center()
                    .flex_none()
                    .child(img(crate::assets::brand()).size(px(20.)).flex_none())
                    .child(value(format!("Version {}", env!("CARGO_PKG_VERSION")), &p)),
            )
            .row("Platform", "What this build runs on.", value(fmt::capitalize(std::env::consts::OS), &p));
        let credits = Rows::new(q, tab, "Credits", &p)
            .row("Geist", "The typeface of the window.", ui::badge("OFL", &p))
            .row("Lucide", "The icons, redrawn at a 1.5 stroke.", ui::badge("ISC", &p));
        stack([app.done(), credits.done()])
    }

    // ── Security ────────────────────────────────────────────────────────

    /// The vault: open, or Settings would not show (`lock.rs`).
    fn vault_section(&mut self, q: &str, cx: &mut Context<Self>) -> Option<Div> {
        let p = cx.pal();
        let tab = SettingsTab::Vault;
        let old = self.old_password.read(cx).value();
        let new = self.new_password.read(cx).value();
        let again = self.confirm.read(cx).value();
        let ok = !old.is_empty() && new.chars().count() >= MIN_PASSWORD && new == again && !self.dev.busy;

        let status = Rows::new(q, tab, "Status", &p)
            .row(
                "Lock",
                "Locks by itself after 15 minutes away.",
                h_flex().gap(px(10.)).items_center().flex_none().child(ui::badge_tone("Unlocked", p.success)).child(
                    small(ui::button("lock-now", "Lock now", Tone::Outlined, &p, true))
                        .on_click(cx.listener(|this, _, _, _| this.device.lock())),
                ),
            )
            .row(
                "Wallet file",
                "Encrypted. Another one restarts the app.",
                div()
                    .id("vault-file")
                    .flex_none()
                    .tip(format!("{}\nEnter: restart with this file", self.vault_file.read(cx).value()))
                    .child(field(Input::new(&self.vault_file), 260., &p)),
            );

        let note = match (&self.dev.notice, &self.dev.error) {
            (Some(n), _) if n == "password changed" => "Changed.".to_string(),
            (_, Some(e)) if !self.dev.busy => fmt::first_line(e),
            _ => "Fill the three fields above.".to_string(),
        };
        let password = Rows::new(q, tab, "Password", &p)
            .row("Current password", "The one the vault opens with.", field(Input::new(&self.old_password), 200., &p))
            .row("New password", format!("{MIN_PASSWORD} characters or more."), field(Input::new(&self.new_password), 200., &p))
            .row("Confirm", "The new one, again.", field(Input::new(&self.confirm), 200., &p))
            .row(
                "Change password",
                note,
                small(ui::button("change-password", "Change password", Tone::Solid, &p, ok)).when(ok, |d| {
                    d.on_click(cx.listener(|this, _, window, cx| {
                        let old = take(&this.old_password, window, cx);
                        let new = take(&this.new_password, window, cx);
                        let _ = take(&this.confirm, window, cx);
                        this.device.change_password(old, new);
                    }))
                }),
            );

        stack([status.done(), password.done()])
    }

    /// What the signer signs, what it caps, and how it sends.
    fn signing_section(&mut self, q: &str, cx: &mut Context<Self>) -> Option<Div> {
        let p = cx.pal();
        let tab = SettingsTab::Signing;

        let approval = Rows::new(q, tab, "Approval", &p)
            .row(
                "Swaps only",
                "One swap of the swap program, paying this wallet. Anything else is refused.",
                ui::badge_tone("On", p.success),
            )
            .row(
                "Review",
                if self.prefs.ask_review {
                    format!(
                        "Every order waits for your approval, {}s at most: one review for all its wallets.",
                        REVIEW_TTL.as_secs()
                    )
                } else {
                    "Swaps sign and send at once, within the caps. Perp orders and sends still wait for your approval.".to_string()
                },
                ui::segmented(
                    "ask-review",
                    vec![(true, "Ask".into()), (false, "Don't ask".into())],
                    &self.prefs.ask_review,
                    &p,
                    pick(cx, |this, ask: &bool, _, cx| {
                        this.prefs.ask_review = *ask;
                        this.prefs.save();
                        cx.notify();
                    }),
                ),
            );

        let limits = Rows::new(q, tab, "Limits", &p)
            .row(
                "Fee cap",
                format!(
                    "The most a swap may bid in priority fee; the signer refuses more. Up to {}.",
                    fmt::sol(prefs::FEE_CAP_CEILING as f64 / 1e9)
                ),
                field(Input::new(&self.fee_cap).suffix(unit("SOL", &p)), 120., &p),
            )
            .row(
                "Slippage cap",
                format!(
                    "The most slippage a swap may allow; the signer refuses more. {}% to {}%.",
                    prefs::SLIPPAGE_CAP_FLOOR as f64 / 100.,
                    prefs::SLIPPAGE_CAP_CEILING / 100
                ),
                field(Input::new(&self.slippage_cap).suffix(unit("%", &p)), 120., &p),
            );

        let sending = Rows::new(q, tab, "Sending", &p)
            .row(
                "Priority fee",
                "What every swap bids to land sooner.",
                field(Input::new(&self.fee).suffix(unit("SOL", &p)), 120., &p),
            )
            .row(
                "Preflight",
                if self.prefs.connection.skip_preflight {
                    "Skipped: no simulation before sending. Faster, but a swap that would fail goes on chain and still pays its fee."
                } else {
                    "The node simulates each transaction before sending it, and refuses one that would fail."
                },
                ui::segmented(
                    "skip-preflight",
                    vec![(false, "Simulate".into()), (true, "Skip".into())],
                    &self.prefs.connection.skip_preflight,
                    &p,
                    pick(cx, |this, skip: &bool, _, cx| {
                        this.prefs.connection.skip_preflight = *skip;
                        this.prefs.save();
                        this.engine.configure(this.prefs.connection.clone());
                        cx.notify();
                    }),
                ),
            )
            .row(
                "MEV protection",
                if self.prefs.connection.mev_protection {
                    "On: sends take the protected path. Mainnet only; devnet and testnet refuse the send."
                } else {
                    "Off: sends take the standard path."
                },
                ui::segmented(
                    "mev-protection",
                    vec![(false, "Off".into()), (true, "On".into())],
                    &self.prefs.connection.mev_protection,
                    &p,
                    pick(cx, |this, on: &bool, _, cx| {
                        this.prefs.connection.mev_protection = *on;
                        this.prefs.save();
                        this.engine.configure(this.prefs.connection.clone());
                        cx.notify();
                    }),
                ),
            );

        stack([approval.done(), limits.done(), sending.done()])
    }

    // ── Network ─────────────────────────────────────────────────────────

    /// Where the data comes from: solana.dad free or with a key, and the
    /// trader's own RPC.
    fn connection_section(&mut self, q: &str, cx: &mut Context<Self>) -> Option<Div> {
        let p = cx.pal();
        let tab = SettingsTab::Connection;
        let (word, color) = self.link_state(&p);
        let detail = fmt::status_detail(&self.status);

        let free = self.prefs.dad.is_free();
        let tier = if free {
            "Free: one call a second, no live feeds. A key from solana.dad streams everything at your plan's rates."
        } else {
            "Your key: rpc.solana.dad, every stream, at your plan's rates. Clear it to use solana.dad for free."
        };
        let dad = Rows::new(q, tab, "solana.dad", &p)
            .row(
                "solana.dad key",
                tier,
                h_flex()
                    .gap(px(8.))
                    .items_center()
                    .flex_none()
                    .child(field(Input::new(&self.dad_key), 220., &p))
                    .child(small(ui::button("dad-get-key", "Get a key", Tone::Quiet, &p, true)).on_click(cx.listener(
                        |this, _, _, cx| this.open_link(dad_desktop_engine::connection::DASHBOARD, cx),
                    ))),
            )
            .row(
                "Your RPC",
                "Optional. Sends, their status, the blockhash, balances and accounts go to it; solana.dad's own methods never do. Enter to keep.",
                field(Input::new(&self.own_rpc), 260., &p),
            );

        let status = Rows::new(q, tab, "Status", &p)
            .row(
                "Link",
                "Hub, pools and markets in sync.",
                div().id("conn-link").flex_none().tip_list(detail).child(ui::badge_tone(word, color)),
            )
            .row(
                "Book",
                "Pools held for the local route.",
                value(
                    format!("{} pools · hub {}", fmt::count(self.status.pools as u64), if self.status.hub { "live" } else { "off" }),
                    &p,
                ),
            );

        stack([dad.done(), status.done()])
    }

    /// The connection's plan and anything the data plane has reported since.
    fn plan_section(&mut self, q: &str, cx: &mut Context<Self>) -> Option<Div> {
        let p = cx.pal();
        let tab = SettingsTab::Plan;
        let plan = &self.plan;
        // Not known yet: an outline, no meaning's color.
        let state = |id: SharedString, word: &str, color: Option<Hsla>, detail: String| {
            let badge = match color {
                Some(c) => ui::badge_tone(word.to_string(), c),
                None if word == "—" => ui::badge_outline("Not checked yet", &p),
                None => ui::badge(word.to_string(), &p),
            };
            div()
                .id(id)
                .flex_none()
                .when(!detail.is_empty(), |d| d.tip_list(detail))
                .child(badge)
        };
        let access_color = match plan.access {
            Access::Open => Some(p.success),
            Access::Unknown => None,
            _ => Some(p.danger),
        };
        let key = Rows::new(q, tab, "Status", &p).row(
            "Access",
            "Learned from the server's answers.",
            h_flex()
                .gap(px(10.))
                .items_center()
                .flex_none()
                .child(state("plan-access".into(), plan.access.label(), access_color, String::new()))
                .child(small(ui::button("plan-recheck", "Check again", Tone::Quiet, &p, true)).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.engine.recheck_plan();
                        this.plan = this.engine.plan();
                        cx.notify();
                    }),
                )),
        );

        // The lanes the window calls; tokens are DAD's, DAS is not asked.
        let mut lanes = Rows::new(q, tab, "Lanes", &p);
        for lane in [Lane::Dad, Lane::Read, Lane::Heavy, Lane::Send] {
            let s = plan.lane(lane);
            let (word, color) = match s.sold {
                _ if plan.access.closed() => ("Off", Some(p.danger)),
                Some(true) => ("On", Some(p.success)),
                Some(false) => ("Off", Some(p.danger)),
                None => ("—", None),
            };
            let mut detail: Vec<String> = Vec::new();
            if let Some(r) = s.rate() {
                detail.push(format!("about {} calls a second", fmt::num(r)));
            }
            if s.waits > 0 {
                detail.push(format!("told to wait {} times", s.waits));
            }
            lanes = lanes.row(
                lane.label(),
                fmt::capitalize(lane.axis()),
                state(SharedString::from(format!("plan-{}", lane.axis())), word, color, detail.join("\n")),
            );
        }

        let tape = &plan.tape;
        let mut caps = Vec::new();
        if let Some(n) = tape.filters {
            caps.push(format!("{n} mints, signers and markets a region"));
        }
        if let Some(n) = tape.subscriptions {
            caps.push(format!("{n} subscriptions a region"));
        }
        if let Some(n) = tape.connections {
            caps.push(format!("{n} connections"));
        }
        let (word, color) = match (&tape.refused, &self.status.link) {
            (Some(_), _) => ("Off", Some(p.danger)),
            (None, Link::Live) => ("On", Some(p.success)),
            _ => ("—", None),
        };
        let desc = tape.refused.clone().unwrap_or_else(|| "Trades, launches, migrations, fills".into());
        let live = Rows::new(q, tab, "Live feed", &p).row("Live tape", desc, state("plan-tape".into(), word, color, caps.join("\n")));

        stack([key.done(), lanes.done(), live.done()])
    }
}
