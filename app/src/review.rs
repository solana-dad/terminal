//! The device's screen: what the signer read in the transactions, before it
//! signs, over the whole window as a hardware wallet takes over the eyes.
//! Every number here is the device's reading of the bytes (the `swap`
//! instruction's claims), not the quote that asked for it: if the two
//! disagree, the bytes are what the chain will run. An order of several
//! wallets is one review: their sums, then each wallet's swap, and one
//! approval for them all. A perp order is shown as its venue instruction
//! says it: the action, the collateral, the size, the trigger, the keeper's
//! fee. A send or a burn has a screen of its own (`transfer.rs`).

use dad_desktop_engine::dad_vault::device::REVIEW_TTL;
use dad_desktop_engine::dad_vault::{PerpAction, PerpOrder, PerpSide, Review, Summary};
use dad_desktop_engine::{Address, USDC, USDT, WSOL};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit::component::{h_flex, v_flex};

use crate::shell::Desk;
use crate::theme::Pal;
use crate::ui::{self, Tone, TipExt as _};
use crate::fmt;
use crate::zoom::px;

impl Desk {
    /// A side of the swap: SOL for the wallet's lamports and for wSOL.
    pub fn amount_of(&self, mint: Option<&str>, atoms: u64) -> String {
        let mint: Option<Address> = mint.and_then(|m| m.parse().ok());
        match mint {
            None => format!("{} SOL", fmt::atoms(atoms, 9)),
            Some(m) if m == WSOL => format!("{} SOL", fmt::atoms(atoms, 9)),
            Some(m) => match self.engine.decimals(&m).or_else(|| (m == USDC || m == USDT).then_some(6)) {
                Some(d) => format!("{} {}", fmt::atoms(atoms, d), self.mint_label(&m)),
                None => format!("{atoms} atoms of {}", fmt::short(&m)),
            },
        }
    }

    pub fn mint_label(&self, mint: &Address) -> String {
        if *mint == USDC {
            return "USDC".into();
        }
        if *mint == USDT {
            return "USDT".into();
        }
        self.engine.symbol(mint).unwrap_or_else(|| fmt::short(mint))
    }

    pub fn review_dialog(&self, r: &Review, cx: &mut Context<Self>) -> AnyElement {
        if let Some(out) = &r.send {
            return self.send_review(r, out, cx);
        }
        let p = cx.pal();
        let swaps = &r.swaps;
        let n = swaps.len();
        let first = &swaps[0];
        let left = REVIEW_TTL.saturating_sub(r.asked.elapsed()).as_secs();
        // The sums, when every swap spends and receives the same mints: the
        // orders of this window always do.
        let alike = swaps
            .iter()
            .all(|s| s.spend_mint == first.spend_mint && s.receive_mint == first.receive_mint);
        let sum = |f: fn(&Summary) -> u64| swaps.iter().map(f).fold(0u64, u64::saturating_add);
        let (spend_min, spend_max) = (sum(|s| s.spend_min), sum(|s| s.spend_max));
        let pay = if spend_min == spend_max {
            self.amount_of(first.spend_mint.as_deref(), spend_max)
        } else {
            format!("≤ {}", self.amount_of(first.spend_mint.as_deref(), spend_max))
        };
        let pay_tip = if spend_min == spend_max {
            "Exactly this.".to_string()
        } else if first.perp.is_some() {
            "At most this, for exactly the collateral.".to_string()
        } else {
            format!(
                "At least {}, at most {}: the most adds the rent the venues may charge.",
                self.amount_of(first.spend_mint.as_deref(), spend_min),
                self.amount_of(first.spend_mint.as_deref(), spend_max)
            )
        };
        let receive = self.amount_of(first.receive_mint.as_deref(), sum(|s| s.receive_at_least));
        let priority = sum(|s| s.priority_lamports);
        let creates: u32 = swaps.iter().map(|s| s.creates).sum();
        let fee = format!("{} SOL", fmt::atoms(priority, 9));
        let fee_tip = format!(
            "Priority fee{}, plus 5,000 lamports per signature{}",
            if n > 1 { ", of every swap" } else { "" },
            if creates > 0 {
                format!("; {creates} new account(s), rent mostly returned on close")
            } else {
                String::new()
            }
        );
        let venues = if swaps.iter().all(|s| s.venues == first.venues) {
            first.venues.join(" → ")
        } else {
            "Several routes".into()
        };
        let slippage = if swaps.iter().all(|s| s.slippage_bps == first.slippage_bps) {
            format!("{}%", first.slippage_bps as f64 / 100.0)
        } else {
            "Several".into()
        };
        let id = r.id;
        let perp = first.perp.clone();
        let text_hover = p.text;
        let row = |name: &'static str, value: String, tip_text: String, strong: bool| {
            h_flex()
                .id(name)
                .justify_between()
                .gap(px(12.))
                .py(px(8.))
                .border_t_1()
                .border_color(p.border)
                .font_features(ui::tabular())
                .tip(tip_text)
                .child(div().flex_none().text_color(p.muted).child(name))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(if strong { p.text } else { p.body })
                        .when(strong, |d| d.font_weight(FontWeight::MEDIUM))
                        .child(value),
                )
        };
        let wallet_of = |s: &Summary| {
            format!(
                "{} · {}",
                self.own_label(&s.wallet).unwrap_or_default(),
                fmt::short_str(&s.wallet)
            )
        };
        let title = match (n > 1, perp.is_some()) {
            (true, true) => format!("Review · {n} perp orders"),
            (true, false) => format!("Review · {n} swaps"),
            (false, true) => "Review · perp order".into(),
            (false, false) => "Review".into(),
        };
        let mut sheet = review_sheet(if n > 1 { 400. } else { 360. }, title, left, &p);
        if let Some(o) = &perp {
            sheet = self.perp_rows(sheet, swaps, o, &pay, &pay_tip, &row);
        } else if alike {
            sheet = sheet
                .child(row(if n > 1 { "Pay, together" } else { "Pay" }, pay, pay_tip, true))
                .child(row(
                    if n > 1 { "Receive, together" } else { "Receive" },
                    format!("≥ {receive}"),
                    "The least the wallets receive, or each transaction fails.".into(),
                    true,
                ));
        }
        if perp.is_none() {
            sheet = sheet
                .child(row("Via", venues, format!("{:?} transaction", first.version), false))
                .child(row(
                    "Slippage",
                    slippage,
                    "The most the program lets the route pay under the quote.".into(),
                    false,
                ));
        }
        sheet = sheet.child(row("Fee", fee, fee_tip, false));
        if n == 1 {
            sheet = sheet.child(row("Wallet", wallet_of(first), first.wallet.clone(), false));
        } else {
            // Each wallet's swap, as the device read it.
            let mut list = v_flex();
            for (i, s) in swaps.iter().enumerate() {
                let pay = self.amount_of(s.spend_mint.as_deref(), s.spend_max);
                let receive = self.amount_of(s.receive_mint.as_deref(), s.receive_at_least);
                let what = match &s.perp {
                    Some(o) if s.spend_max > 0 => format!("{} · {pay}", perp_label(o)),
                    Some(o) if o.size_usd_e6 > 0 => format!("{} · {}", perp_label(o), fmt::usd(o.size_usd_e6 as f64 / 1e6)),
                    Some(o) => perp_label(o),
                    None => format!("{pay} → ≥ {receive}"),
                };
                // Two orders of one wallet: which position each is on.
                let two = swaps.iter().filter(|o| o.wallet == s.wallet).count() > 1;
                let what = match s.perp.as_ref().and_then(|o| o.position.as_deref()).filter(|_| two) {
                    Some(position) => format!("{what} · {}", fmt::short_str(position)),
                    None => what,
                };
                list = list.child(
                    h_flex()
                        .id(("review-swap", i))
                        .justify_between()
                        .gap(px(12.))
                        .py(px(6.))
                        .tip(s.wallet.clone())
                        .child(div().min_w_0().truncate().text_color(p.text).child(wallet_of(s)))
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(12.))
                                .font_features(ui::tabular())
                                .text_color(p.muted)
                                .child(what),
                        ),
                );
            }
            sheet = sheet.child(
                v_flex()
                    .pt(px(8.))
                    .border_t_1()
                    .border_color(p.border)
                    .child(div().pb(px(2.)).text_color(p.muted).child(format!("{n} wallets")))
                    .child(div().id("review-swaps").max_h(px(200.)).overflow_y_scroll().child(list)),
            );
        }
        sheet = sheet
            .child(
                div()
                    .pt(px(4.))
                    .text_size(px(11.5))
                    .text_color(p.faint)
                    .child("Read from the transactions by the vault, not from the quote."),
            )
            .child(
                h_flex()
                    .id("review-skip")
                    .gap(px(8.))
                    .pt(px(12.))
                    .items_center()
                    .cursor_pointer()
                    .text_size(px(12.))
                    .text_color(p.muted)
                    .hover(move |s| s.text_color(text_hover))
                    .tip("Orders sign and send at once, still within the caps. Settings › Signing asks again.")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.review_skip = !this.review_skip;
                        cx.notify();
                    }))
                    .child(ui::check(self.review_skip, &p))
                    .child("Don't ask again"),
            )
            .child(
                h_flex()
                    .gap(px(8.))
                    .pt(px(12.))
                    .child(
                        ui::button_sized("reject", "Reject", Tone::Outlined, ui::Size::Lg, &p, true)
                            .flex_1()
                            .on_click(cx.listener(move |this, _, _, _| {
                                this.review_skip = false;
                                this.device.decide(id, false);
                            })),
                    )
                    .child(
                        ui::button_sized("approve", if n > 1 { format!("Approve {n}") } else { "Approve".into() }, Tone::Solid, ui::Size::Lg, &p, true)
                            .flex_1()
                            .on_click(cx.listener(move |this, _, _, _| {
                                // "Don't ask again" holds from this approval on.
                                if std::mem::take(&mut this.review_skip) {
                                    this.prefs.ask_review = false;
                                    this.prefs.save();
                                }
                                this.device.decide(id, true);
                            })),
                    ),
            );
        review_scrim(sheet, &p)
    }

    /// A perp order's rows: its venue instruction as the device read it.
    /// Several wallets' orders are of one ticket: their sums.
    fn perp_rows(
        &self,
        mut sheet: Div,
        swaps: &[Summary],
        o: &PerpOrder,
        pay: &str,
        pay_tip: &str,
        row: &dyn Fn(&'static str, String, String, bool) -> Stateful<Div>,
    ) -> Div {
        let n = swaps.len();
        let sum = |f: fn(&PerpOrder) -> u64| {
            swaps.iter().filter_map(|s| s.perp.as_ref()).map(f).fold(0u64, u64::saturating_add)
        };
        let together = if n > 1 { ", together" } else { "" };
        sheet = sheet
            .child(row("Order", perp_label(o), format!("{} · {:?} transaction", o.venue.name(), swaps[0].version), true))
            .child(row("Venue", swaps[0].venues.join(" → "), "The venue's program; a keeper executes the order after it lands.".into(), false));
        if let Some(position) = o.position.as_deref().filter(|_| n == 1 && !o.action.takes_collateral()) {
            sheet = sheet.child(row("Position", fmt::short_str(position), position.to_string(), false));
        }
        let first = &swaps[0];
        if first.spend_max > 0 {
            let name: &'static str = if n > 1 { "Pay, together" } else { "Pay" };
            sheet = sheet.child(row(name, pay.to_string(), pay_tip.to_string(), true));
            // Funded: the swap buys the collateral the order takes.
            if first.receive_mint.is_some() {
                let collateral = self.amount_of(o.mint.as_deref(), sum(|o| o.collateral_atoms));
                sheet = sheet.child(row(
                    "Collateral",
                    collateral,
                    "What the swap buys and the order takes, exactly.".into(),
                    false,
                ));
            }
        }
        let size = sum(|o| o.size_usd_e6);
        if o.entire {
            sheet = sheet.child(row("Size", "All of the position".into(), "Closes the whole position.".into(), true));
        } else if size > 0 {
            sheet = sheet.child(row(
                "Size",
                fmt::usd(size as f64 / 1e6),
                format!("The size the order {}{together}", if o.action.takes_collateral() { "opens" } else { "closes" }),
                true,
            ));
        }
        let out_usd = sum(|o| o.collateral_usd_e6);
        if out_usd > 0 {
            sheet = sheet.child(row("Collateral out", fmt::usd(out_usd as f64 / 1e6), "Taken out of the position.".into(), false));
        } else if !o.action.takes_collateral() && o.collateral_atoms > 0 {
            sheet = sheet.child(row(
                "Collateral out",
                self.amount_of(o.mint.as_deref(), sum(|o| o.collateral_atoms)),
                "Taken out of the position.".into(),
                false,
            ));
        }
        if let Some(t) = o.trigger_price_e6 {
            let at = match o.trigger_above {
                Some(true) => format!("≥ {}", fmt::price(t as f64 / 1e6)),
                Some(false) => format!("≤ {}", fmt::price(t as f64 / 1e6)),
                None => fmt::price(t as f64 / 1e6),
            };
            sheet = sheet.child(row("Trigger", at, "The keeper closes once the oracle's price crosses it.".into(), false));
        }
        if let Some(l) = o.price_limit_e6.filter(|l| *l > 0) {
            sheet = sheet.child(row(
                "Worst price",
                fmt::price(l as f64 / 1e6),
                "The keeper fills at the oracle's price, and not past this.".into(),
                false,
            ));
        }
        let keeper = sum(|o| o.execution_lamports);
        if keeper > 0 {
            sheet = sheet.child(row(
                "Keeper fee",
                format!("≤ {} SOL", fmt::atoms(keeper, 9)),
                "Held by the order for its execution: what the keeper does not use comes back.".into(),
                false,
            ));
        }
        sheet
    }
}

/// **A review's sheet**, `width` wide: its title by the shield, and the
/// seconds left to decide ([`countdown`]); its rows go in after.
pub(crate) fn review_sheet(width: f32, title: impl Into<SharedString>, left: u64, p: &crate::theme::Palette) -> Div {
    v_flex()
        .w(px(width))
        .p(px(20.))
        .gap(px(4.))
        .rounded(px(12.))
        .border_1()
        .border_color(p.border_strong)
        .bg(p.overlay)
        .shadow(ui::dialog_shadow(p))
        .text_size(px(13.))
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .pb(px(8.))
                .child(
                    h_flex()
                        .gap(px(8.))
                        .items_center()
                        .child(ui::icon("shield-check").size(px(16.)).text_color(p.accent))
                        .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(title.into())),
                )
                .child(countdown(left, p)),
        )
}

/// A review's sheet over the window, the desk dimmed under it. Pinned to
/// the window's corner: the desk is not a flex box, and an absolute child
/// without insets sits where the flow would put it, under the page, out
/// of the window.
pub(crate) fn review_scrim(sheet: Div, p: &crate::theme::Palette) -> AnyElement {
    div()
        .id("review-scrim")
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .bg(hsla(0., 0., 0., if p.dark { 0.35 } else { 0.19 }))
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .child(sheet)
        .into_any_element()
}

/// How long the review stays open: a clock and the seconds left, in the
/// warning color in its last ten.
pub fn countdown(left: u64, p: &crate::theme::Palette) -> Div {
    let color = if left <= 10 { p.warning } else { p.muted };
    h_flex()
        .flex_none()
        .h(px(22.))
        .px(px(7.))
        .gap(px(5.))
        .items_center()
        .rounded(px(4.))
        .bg(if left <= 10 { p.warning.opacity(0.10) } else { p.wash(0.05) })
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .font_features(ui::tabular())
        .text_color(color)
        .child(ui::icon("clock").size(px(12.)).text_color(color))
        .child(format!("{left}s"))
}

/// What a perp order does, in words.
pub fn perp_label(o: &PerpOrder) -> String {
    let side = match o.side {
        Some(PerpSide::Long) => " long",
        Some(PerpSide::Short) => " short",
        None => "",
    };
    match o.action {
        PerpAction::Increase => format!("Open{side}"),
        PerpAction::LimitIncrease => format!("Limit{side}"),
        PerpAction::AddCollateral => "Add collateral".into(),
        PerpAction::Decrease if o.entire => format!("Close{side}"),
        PerpAction::Decrease => format!("Reduce{side}"),
        PerpAction::RemoveCollateral => "Remove collateral".into(),
        PerpAction::Trigger => match o.trigger_above {
            Some(true) => "Close above a price".into(),
            Some(false) => "Close below a price".into(),
            None => "Trigger close".into(),
        },
        PerpAction::TakeProfit => format!("Take profit{side}"),
        PerpAction::StopLoss => format!("Stop loss{side}"),
        PerpAction::Update => "Move an order".into(),
        PerpAction::Cancel => "Cancel an order".into(),
    }
}
