//! The order panel of a perp's desk, on `buildPerp`, for every wallet the
//! sidebar ticked; laid out as the token's (`order.rs`). The collateral is
//! each wallet's, in dollars, and the size is the collateral times the
//! leverage; a quick collateral fills the field, the order still waits for
//! the button. The click asks the server to
//! build one transaction per wallet (the collateral, and the swap that pays
//! for it in SOL or USDC, travel with the order); the device reads each one
//! and shows them in one review, and once it is approved they are sent
//! together. What lands is an order: a keeper executes it at the venue's
//! oracle, and its fill comes on the market's tape.
//!
//! The wallets' positions are added up from their fills on the market, each
//! by its account: a close, a take-profit or a stop-loss names it to the
//! server, which reads it on chain and says when it is not there. GMTrade
//! keeps one per collateral, so a wallet can have two on one side: each has
//! its row, its close and its triggers.
//! The limits and triggers placed here rest on the venue until they fill
//! or are cancelled, and are listed for a cancel while the window is open.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use dad_desktop_engine::api::{Answer, Trade};
use dad_desktop_engine::perp::price_taken;
use dad_desktop_engine::{Address, Lane, PerpAsk, PerpOp, PerpSide, PerpWatch, Placed, Progress, Query, Trigger, USDC, WSOL};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit::component::{h_flex, v_flex, Sizable as _};

use crate::order::{self, PresetTarget};
use crate::prefs;
use crate::shell::{pick, Desk};
use crate::theme::{Pal, Palette};
use crate::ui::{self, Tone, TipExt as _};
use crate::fmt;
use crate::zoom::px;

const LEVERAGES: [f64; 5] = [2., 5., 10., 20., 50.];
/// A Jupiter request can be closed this long after it lands.
const JUPITER_CANCEL_AFTER: Duration = Duration::from_secs(45);
/// How often a wallet's fills on the market are read again.
const FILLS_EVERY: Duration = Duration::from_secs(15);
/// The fills a position is added up from.
const FILLS: u32 = 200;

/// At the mark, or at a price (GMTrade).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Market,
    Limit,
}

/// What the collateral is paid with: swapped into it in the same
/// transaction when it is another token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pay {
    Sol,
    Usdc,
}

impl Pay {
    fn mint(self) -> String {
        match self {
            Pay::Sol => "SOL".into(),
            Pay::Usdc => USDC.to_string(),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Pay::Sol => "SOL",
            Pay::Usdc => "USDC",
        }
    }

    /// The mint the wallets pay from.
    fn address(self) -> Address {
        match self {
            Pay::Sol => WSOL,
            Pay::Usdc => USDC,
        }
    }

    fn decimals(self) -> u8 {
        match self {
            Pay::Sol => 9,
            Pay::Usdc => 6,
        }
    }

    fn other(self) -> Pay {
        match self {
            Pay::Sol => Pay::Usdc,
            Pay::Usdc => Pay::Sol,
        }
    }
}

fn side_label(s: PerpSide) -> &'static str {
    match s {
        PerpSide::Long => "Long",
        PerpSide::Short => "Short",
    }
}

/// A wallet's order on its way.
pub struct Sending {
    pub wallet: String,
    /// What it does, in words: "Open long", "Close 50%".
    pub what: String,
    op: PerpOp,
    side: PerpSide,
    market: String,
    /// On Jupiter Perps, whose requests are taken back only after a while.
    jupiter: bool,
    watch: PerpWatch,
    pub progress: Progress,
    pub placed: Option<Placed>,
}

/// An order placed here that rests on the venue: a limit, a trigger.
#[derive(Debug, Clone)]
pub struct Resting {
    pub wallet: String,
    pub market: String,
    pub side: PerpSide,
    pub order: String,
    pub what: String,
    pub jupiter: bool,
    pub at: Instant,
}

/// A wallet's position on the market, as its fills add up.
#[derive(Debug, Clone, PartialEq)]
pub struct Position {
    pub wallet: String,
    /// Its account, when the fills name it.
    pub account: Option<String>,
    pub side: PerpSide,
    pub size_usd: f64,
    /// The size-weighted price of its opens and adds.
    pub entry: f64,
}

/// The ticket's fields.
pub struct PerpFields {
    pub collateral: Entity<InputState>,
    pub price: Entity<InputState>,
    pub take_profit: Entity<InputState>,
    pub stop_loss: Entity<InputState>,
    /// The slippage, in percent: kept on Enter or on leaving it.
    pub slippage: Entity<InputState>,
}

impl PerpFields {
    /// The fields, and the desk drawn again as one is typed in: the size
    /// under them follows.
    pub fn new(window: &mut Window, cx: &mut Context<Desk>, subs: &mut Vec<Subscription>) -> PerpFields {
        let mut input = |placeholder: &str| {
            let placeholder = placeholder.to_string();
            let f = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
            subs.push(cx.subscribe_in(&f, window, |_, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            }));
            f
        };
        let (collateral, price) = (input("0.00"), input("0.00"));
        let (take_profit, stop_loss) = (input("Take profit"), input("Stop loss"));
        let slippage = input("1");
        subs.push(cx.subscribe_in(&slippage, window, |this, _, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.save_perp_slippage(window, cx);
            }
        }));
        PerpFields { collateral, price, take_profit, stop_loss, slippage }
    }
}

pub struct PerpTrade {
    pub side: PerpSide,
    pub kind: Kind,
    pub leverage: f64,
    pub pay: Pay,
    pub slippage_bps: u32,
    /// The side's changes, for its pill to slide.
    pub flips: u32,
    /// The last orders sent, one per wallet.
    pub sending: Vec<Sending>,
    pub resting: Vec<Resting>,
    /// The outcome of the last orders already told in a toast.
    told: bool,
}

impl Default for PerpTrade {
    fn default() -> Self {
        PerpTrade {
            side: PerpSide::Long,
            kind: Kind::Market,
            leverage: 5.,
            pay: Pay::Sol,
            slippage_bps: 100,
            flips: 0,
            sending: Vec::new(),
            resting: Vec::new(),
            told: true,
        }
    }
}

impl PerpTrade {
    pub fn busy(&self) -> bool {
        self.sending
            .iter()
            .any(|s| matches!(s.progress, Progress::Building | Progress::Review | Progress::Sent { .. }))
    }
}

/// Dollars typed: `12.5`, `$12,5`.
fn read_usd(text: &str) -> Option<f64> {
    let t = text.trim().trim_start_matches('$').replace(',', ".");
    let v: f64 = t.trim().parse().ok()?;
    (v.is_finite() && v > 0.).then_some(v)
}

/// A price typed, as `buildPerp` takes it: what the words show is what is sent.
fn read_price(text: &str) -> Option<f64> {
    read_usd(text).and_then(price_taken)
}

/// The positions one wallet's fills on one market leave open, by position
/// account, oldest fill first.
pub fn positions(wallet: &str, fills: &[Trade]) -> Vec<Position> {
    let mut sorted: Vec<&Trade> = fills.iter().filter(|t| t.perp.is_some()).collect();
    sorted.sort_by_key(|t| t.time);
    let mut by: HashMap<String, Position> = HashMap::new();
    for t in sorted {
        let leg = t.perp.as_ref().expect("filtered");
        let side = if t.is_buy() { PerpSide::Long } else { PerpSide::Short };
        let key = leg.position.clone().unwrap_or_else(|| t.side.clone());
        let delta = leg.size_e6.unwrap_or(0.) / 1e6;
        let p = by.entry(key).or_insert_with(|| Position {
            wallet: wallet.to_string(),
            account: leg.position.clone(),
            side,
            size_usd: 0.,
            entry: 0.,
        });
        match leg.action.as_deref().unwrap_or_default() {
            "open" => {
                p.size_usd = delta;
                p.entry = t.price;
            }
            "add" | "increase" => {
                let total = p.size_usd + delta;
                if total > 0. {
                    p.entry = (p.entry * p.size_usd + t.price * delta) / total;
                }
                p.size_usd = total;
            }
            "reduce" | "decrease" => p.size_usd = (p.size_usd - delta).max(0.),
            "close" | "liquidate" | "liquidation" | "adl" => p.size_usd = 0.,
            _ => {}
        }
    }
    let mut out: Vec<Position> = by.into_values().filter(|p| p.size_usd >= 0.01).collect();
    out.sort_by(|a, b| b.size_usd.total_cmp(&a.size_usd));
    out
}

/// `what` an order does, with the account of the position it is on: the
/// wallet has two on that side.
fn on_position(what: &str, account: &str) -> String {
    format!("{what} · {}", fmt::short_str(account))
}

/// What the desk knows of the market on screen.
#[derive(Debug, Clone, Default)]
pub struct MarketInfo {
    pub symbol: String,
    pub venue: String,
    pub unit: String,
    /// The last fill's price, else the state's.
    pub mark: Option<f64>,
}

impl MarketInfo {
    fn gmtrade(&self) -> bool {
        self.venue == "gmtrade"
    }
}

impl Desk {
    pub fn perp_market(&self, id: &str) -> Option<MarketInfo> {
        let held = self.engine.query(&Query::Perp(id.to_string()), Duration::from_secs(30)).value?;
        let Answer::Market(m) = &*held else { return None };
        let state = m.state.as_ref();
        Some(MarketInfo {
            symbol: m.market.symbol.clone().unwrap_or_else(|| fmt::short_key(id, 4, 4)),
            venue: m.market.venue.clone().unwrap_or_default(),
            unit: m.market.unit.clone(),
            mark: self
                .perps
                .live
                .first()
                .map(|t| t.price)
                .or(state.and_then(|s| s.price))
                .or(state.and_then(|s| s.price_usd)),
        })
    }

    fn fills_query(market: &str, wallet: &str) -> Query {
        Query::Trades {
            market: Some(market.to_string()),
            wallet: Some(wallet.to_string()),
            kind: Some("perp"),
            limit: FILLS,
        }
    }

    /// The ticking wallets' positions on `market`, from their fills.
    pub fn perp_positions(&self, market: &str) -> Vec<Position> {
        let mut out = Vec::new();
        for w in self.trading() {
            if let Some(Answer::Trades(t)) = self.engine.query(&Desk::fills_query(market, &w), FILLS_EVERY).value.as_deref() {
                out.extend(positions(&w, &t.trades));
            }
        }
        out
    }

    /// Follow the orders on their way, and tell their end once, all
    /// together; whether one moved.
    pub fn perp_progress(&mut self) -> bool {
        let mut moved = false;
        for s in &mut self.perp_trade.sending {
            let now = s.watch.progress.borrow().clone();
            if s.placed.is_none() {
                s.placed.clone_from(&s.watch.placed.borrow());
            }
            if s.progress != now {
                s.progress = now;
                moved = true;
            }
        }
        if !moved || self.perp_trade.told || self.perp_trade.busy() {
            return moved;
        }
        self.perp_trade.told = true;
        let p = if self.dark == Some(false) { Palette::light() } else { Palette::dark() };
        let mut landed: Vec<(String, Option<Resting>, Option<String>, PerpOp)> = Vec::new();
        let mut failed: Vec<(Option<String>, String)> = Vec::new();
        let mut markets: Vec<(String, String)> = Vec::new();
        for s in &self.perp_trade.sending {
            match &s.progress {
                Progress::Landed { signature, .. } => {
                    let order = s.placed.as_ref().and_then(|p| p.accounts.order.clone());
                    // What rests on the venue now, and what no longer does.
                    let rest = match (s.op, &order) {
                        (PerpOp::Limit | PerpOp::Tpsl, Some(order)) => Some(Resting {
                            wallet: s.wallet.clone(),
                            market: s.market.clone(),
                            side: s.side,
                            order: order.clone(),
                            what: s.what.clone(),
                            jupiter: s.jupiter,
                            at: Instant::now(),
                        }),
                        _ => None,
                    };
                    let gone = order.filter(|_| s.op == PerpOp::Cancel);
                    landed.push((signature.clone(), rest, gone, s.op));
                    markets.push((s.market.clone(), s.wallet.clone()));
                }
                Progress::Failed { signature, why } => failed.push((signature.clone(), why.clone())),
                _ => {}
            }
        }
        let cancel = landed.iter().all(|(.., op)| *op == PerpOp::Cancel);
        let tx = |s: &str| format!("https://solscan.io/tx/{s}");
        let words = if cancel { "Order cancelled" } else { "Order placed: a keeper executes it" };
        match (landed.as_slice(), failed.as_slice()) {
            ([(sig, ..)], []) => self.toast(words, p.success, Some(tx(sig))),
            (_, []) => self.toast(format!("{} orders: {}", landed.len(), words.to_lowercase()), p.success, None),
            // In full: a refusal says what is not as asked, and what to do.
            ([], [(sig, why)]) => self.toast(why.lines().next().unwrap_or_default().to_string(), p.danger, sig.as_deref().map(tx)),
            ([], [(_, why), ..]) => self.toast(format!("{} orders failed: {}", failed.len(), fmt::first_line(why)), p.danger, None),
            (_, [(sig, why), ..]) => self.toast(
                format!("{} placed, {} failed: {}", landed.len(), failed.len(), fmt::first_line(why)),
                p.warning,
                sig.as_deref().map(tx),
            ),
        }
        let gone: Vec<String> = landed.iter().filter_map(|(_, _, g, _)| g.clone()).collect();
        let rest: Vec<Resting> = landed.into_iter().filter_map(|(_, r, ..)| r).collect();
        self.perp_trade.resting.retain(|r| !gone.contains(&r.order));
        self.perp_trade.resting.extend(rest);
        // The fills move once a keeper executes: read again.
        for (market, wallet) in markets {
            self.engine.queries().refresh(&Desk::fills_query(&market, &wallet));
        }
        true
    }

    /// Send `asks`, one per wallet, as one review.
    fn perp_send(&mut self, asks: Vec<(String, PerpAsk)>, what: String, cx: &mut Context<Self>) {
        // No more wallets than the plan's trading wallets, whatever asked.
        let wallets: Vec<String> = asks.iter().map(|(w, _)| w.clone()).collect();
        let fits = crate::sidebar::within_cap(&self.trading(), self.trading_cap(), &wallets);
        let n = asks.len();
        let asks: Vec<(String, PerpAsk)> = asks.into_iter().zip(fits).filter_map(|(a, ok)| ok.then_some(a)).collect();
        if asks.len() < n {
            let p = cx.pal();
            self.toast(self.cap_hint(), p.warning, None);
            cx.notify();
        }
        // A second click before the button greys out is not a second order.
        if self.perp_trade.busy() || asks.is_empty() {
            return;
        }
        let legs: Vec<_> = asks.iter().filter_map(|(w, a)| Some((w.parse().ok()?, a.clone()))).collect();
        let jupiter = !self.perp_market(&asks[0].1.market).is_some_and(|m| m.gmtrade());
        let watches = self.engine.perp(legs.clone());
        let wallets: Vec<Address> = legs.iter().map(|(w, _)| *w).collect();
        self.perp_trade.sending = legs
            .into_iter()
            .zip(watches)
            .map(|((wallet, ask), watch): (_, PerpWatch)| {
                let progress = watch.progress.borrow().clone();
                let two = wallets.iter().filter(|w| **w == wallet).count() > 1;
                Sending {
                    wallet: wallet.to_string(),
                    what: match ask.position.as_deref().filter(|_| two) {
                        Some(account) => on_position(&what, account),
                        None => what.clone(),
                    },
                    op: ask.op,
                    side: ask.side,
                    market: ask.market,
                    jupiter,
                    progress,
                    placed: None,
                    watch,
                }
            })
            .collect();
        self.perp_trade.told = false;
        cx.notify();
    }

    fn perp_ask(&self, market: &str, op: PerpOp, side: PerpSide) -> PerpAsk {
        PerpAsk {
            seen_price: self.perp_market(market).and_then(|m| m.mark),
            ..PerpAsk::new(market, op, side, self.perp_trade.slippage_bps)
        }
    }

    fn perp_open(&mut self, market: &str, cx: &mut Context<Self>) {
        let Some(info) = self.perp_market(market) else { return };
        let t = &self.perp_trade;
        let Some(collateral) = read_usd(&self.perp_fields.collateral.read(cx).value()) else { return };
        let limit = t.kind == Kind::Limit && info.gmtrade();
        let price = read_price(&self.perp_fields.price.read(cx).value());
        if limit && price.is_none() {
            return;
        }
        let side = t.side;
        let mut ask = self.perp_ask(market, if limit { PerpOp::Limit } else { PerpOp::Open }, side);
        ask.collateral_usd = Some(collateral);
        ask.leverage = Some(t.leverage);
        ask.funding_mint = Some(t.pay.mint());
        if limit {
            ask.trigger_price = price;
        }
        let what = format!("{} {}{}", if limit { "Limit" } else { "Open" }, side_label(side).to_lowercase(), if limit { " at a price" } else { "" });
        let asks = self.trading().into_iter().map(|w| (w, ask.clone())).collect();
        self.perp_send(asks, what, cx);
    }

    /// The positions of `side` a trigger goes to, a wallet and the account of
    /// one of its positions each, as the fills show them; without any, every
    /// wallet that trades, and the server finds its position or says there is
    /// none.
    fn holders(&self, market: &str, side: PerpSide) -> Vec<(String, Option<String>)> {
        let with: Vec<(String, Option<String>)> = self
            .perp_positions(market)
            .into_iter()
            .filter(|p| p.side == side)
            .map(|p| (p.wallet, p.account))
            .collect();
        if with.is_empty() {
            self.trading().into_iter().map(|w| (w, None)).collect()
        } else {
            with
        }
    }

    /// Close `bps` of one position; `two`: its wallet has another on that side.
    fn perp_close(&mut self, market: &str, pos: &Position, two: bool, bps: u32, cx: &mut Context<Self>) {
        let mut ask = self.perp_ask(market, PerpOp::Close, pos.side);
        ask.close_bps = Some(bps);
        ask.return_collateral = bps < 10_000;
        ask.position.clone_from(&pos.account);
        let side = side_label(pos.side).to_lowercase();
        let mut what = if bps >= 10_000 { format!("Close {side}") } else { format!("Close {}% of the {side}", bps / 100) };
        if let Some(account) = pos.account.as_deref().filter(|_| two) {
            what = on_position(&what, account);
        }
        self.perp_send(vec![(pos.wallet.clone(), ask)], what, cx);
    }

    fn perp_tpsl(&mut self, market: &str, trigger: Trigger, cx: &mut Context<Self>) {
        let field = match trigger {
            Trigger::TakeProfit => &self.perp_fields.take_profit,
            Trigger::StopLoss => &self.perp_fields.stop_loss,
        };
        let Some(price) = read_price(&field.read(cx).value()) else { return };
        let side = self.perp_trade.side;
        let mut ask = self.perp_ask(market, PerpOp::Tpsl, side);
        ask.trigger = Some(trigger);
        ask.trigger_price = Some(price);
        ask.close_bps = Some(10_000);
        let what = format!(
            "{} {} at {}",
            match trigger {
                Trigger::TakeProfit => "Take profit",
                Trigger::StopLoss => "Stop loss",
            },
            side_label(side).to_lowercase(),
            fmt::price(price)
        );
        let asks = self
            .holders(market, side)
            .into_iter()
            .map(|(w, position)| (w, PerpAsk { position, ..ask.clone() }))
            .collect();
        self.perp_send(asks, what, cx);
    }

    fn perp_cancel(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(r) = self.perp_trade.resting.get(i).cloned() else { return };
        let mut ask = self.perp_ask(&r.market, PerpOp::Cancel, r.side);
        ask.order = Some(r.order.clone());
        self.perp_send(vec![(r.wallet.clone(), ask)], format!("Cancel: {}", r.what), cx);
    }

    /// Why the ticket's buttons do nothing yet, or `None`.
    fn perp_blocked(&self) -> Option<String> {
        if let Some(why) = self.no_trading() {
            return Some(why);
        }
        if !self.plan.open(Lane::Send) {
            return Some("Sending is not on your plan".into());
        }
        if !self.plan.open(Lane::Dad) {
            return Some("DAD methods are not on your plan".into());
        }
        let states = || self.perp_trade.sending.iter().map(|s| &s.progress);
        if states().any(|p| matches!(p, Progress::Review)) {
            return Some("Approve in the review".into());
        }
        if states().any(|p| matches!(p, Progress::Building)) {
            return Some("Building…".into());
        }
        if states().any(|p| matches!(p, Progress::Sent { .. })) {
            return Some("Confirming…".into());
        }
        None
    }

    fn set_field(&mut self, f: Entity<InputState>, s: String, window: &mut Window, cx: &mut Context<Self>) {
        f.update(cx, |st, cx| st.set_value(s, window, cx));
    }

    /// The slippage field, kept on Enter or on leaving it, within the
    /// signer's cap; one that does not read goes back to the slippage in
    /// force.
    pub fn save_perp_slippage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = prefs::parse_percent_bps(&self.perp_fields.slippage.read(cx).value());
        self.perp_trade.slippage_bps = typed
            .unwrap_or(self.perp_trade.slippage_bps)
            .clamp(prefs::SLIPPAGE_CAP_FLOOR, self.prefs.max_slippage_bps as u32);
        self.show_settings(window, cx);
        cx.notify();
    }

    pub fn perp_panel(&mut self, market: &str, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.pal();
        let info = self.perp_market(market).unwrap_or_default();
        let t = &self.perp_trade;
        let side = t.side;
        let limit_ok = info.gmtrade();
        let kind = if limit_ok { t.kind } else { Kind::Market };
        let (leverage, pay, flips) = (t.leverage, t.pay, t.flips);
        let wallets = self.trading();
        let many = wallets.len() > 1;
        let tone = match side {
            PerpSide::Long => p.up(),
            PerpSide::Short => p.down(),
        };

        let sides = order::side_switch(
            "perp-side",
            [(PerpSide::Long, "Long", p.up()), (PerpSide::Short, "Short", p.down())],
            &side,
            flips,
            &p,
            pick(cx, |this, s: &PerpSide, _, cx| {
                if this.perp_trade.side != *s {
                    this.perp_trade.side = *s;
                    this.perp_trade.flips += 1;
                }
                cx.notify();
            }),
        );
        let mut kinds_items = vec![(Kind::Market, "Market")];
        if limit_ok {
            kinds_items.push((Kind::Limit, "Limit"));
        }
        let kinds = order::kind_tabs(
            "perp-kind",
            kinds_items,
            &kind,
            &p,
            pick(cx, |this, k: &Kind, _, cx| {
                this.perp_trade.kind = *k;
                cx.notify();
            }),
        );

        // What the wallets hold of what pays the collateral.
        let pay_mint = pay.address();
        let dec = self.engine.decimals(&pay_mint).unwrap_or(pay.decimals());
        let haves: Vec<Option<u64>> = wallets.iter().map(|w| self.spendable(w, &pay_mint)).collect();
        let have: Option<u64> = haves.iter().try_fold(0u64, |sum, h| h.map(|h| sum.saturating_add(h)));
        let figure = have.map_or_else(|| fmt::NONE.to_string(), |h| fmt::two(h as f64 / 10f64.powi(dec as i32), false));
        let mut lines: Vec<String> = wallets
            .iter()
            .zip(&haves)
            .map(|(w, h)| {
                let v = h.map_or_else(|| "reading…".to_string(), |h| format!("{} {}", fmt::atoms(h, dec), pay.label()));
                format!("{}: {v}", self.own_label(w).unwrap_or_default())
            })
            .collect();
        lines.push(format!("what pays the collateral: {}", pay.label()));
        let pill = order::wallet_pill("perp-wallets", wallets.len(), figure, self.mint_face(&pay_mint, pay.label(), 14., &p), &p)
            .tip_list(lines.join("\n"));

        // The collateral, in dollars, and what pays it.
        let pay_chip = order::unit_chip("perp-pay", self.mint_face(&pay_mint, pay.label(), 14., &p), &p)
            .tip(format!(
                "Paid in {}: swapped into the venue's collateral in the same transaction, when it is another token\nclick: pay in {}",
                pay.label(),
                pay.other().label()
            ))
            .on_click(cx.listener(|this, _, _, cx| {
                this.perp_trade.pay = this.perp_trade.pay.other();
                cx.notify();
            }));
        let usd = |p: &Palette| div().flex_none().text_size(px(12.)).text_color(p.muted).child("USD");
        let focused = |f: &Entity<InputState>, window: &Window, cx: &App| f.read(cx).focus_handle(cx).is_focused(window);
        let collateral_field = order::amount_field(
            "perp-collateral",
            "Collateral",
            Input::new(&self.perp_fields.collateral),
            h_flex().gap(px(8.)).items_center().child(usd(&p)).child(pay_chip),
            focused(&self.perp_fields.collateral, window, cx),
            &p,
        )
        .tip(if many {
            "The collateral of each wallet, in dollars: the size is it times the leverage"
        } else {
            "The collateral, in dollars: the size is it times the leverage"
        });
        let limit_field = order::amount_field(
            "perp-limit",
            "Price",
            Input::new(&self.perp_fields.price),
            usd(&p).pr(px(5.)),
            focused(&self.perp_fields.price, window, cx),
            &p,
        )
            .tip("A long below the mark, a short above: the order rests until the price gets there");

        let leverage_row = v_flex()
            .gap(px(6.))
            .child(
                h_flex()
                    .justify_between()
                    .text_size(px(12.))
                    .child(div().text_color(p.muted).child("Leverage"))
                    .child(div().font_weight(FontWeight::MEDIUM).font_features(ui::tabular()).text_color(p.text).child(format!("{leverage}×"))),
            )
            .child(order::fill_segmented(
                "perp-lev",
                LEVERAGES.iter().map(|l| (*l, format!("{l}×"))).collect(),
                &leverage,
                &p,
                pick(cx, |this, l: &f64, _, cx| {
                    this.perp_trade.leverage = *l;
                    cx.notify();
                }),
            ));

        // The quick collaterals: a click fills the field.
        let editing = self.preset_edit == Some(PresetTarget::Perp);
        let head = order::quick_head(
            None,
            "Quick collateral",
            editing,
            &p,
            pick(cx, |_, _: &usize, _, _| {}),
            cx.listener(|this, _, window, cx| {
                let editing = this.preset_edit == Some(PresetTarget::Perp);
                this.edit_presets((!editing).then_some(PresetTarget::Perp), window, cx);
            }),
        );
        let cells: Vec<AnyElement> = if editing {
            self.preset_fields.iter().map(|f| order::quick_field(f, tone, &p).into_any_element()).collect()
        } else {
            self.quick_values(PresetTarget::Perp)
                .into_iter()
                .enumerate()
                .map(|(i, v)| {
                    let f = self.perp_fields.collateral.clone();
                    let range = v.contains('-');
                    order::quick_button(("perp-quick", i), format!("${}", order::label(&v, false)), p.body, true, &p)
                        .tip(if range { "Into the collateral: drawn in the range at each click" } else { "Into the collateral" })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if let Some(x) = order::draw(&v) {
                                this.set_field(f.clone(), x, window, cx);
                            }
                        }))
                        .into_any_element()
                })
                .collect()
        };
        let quick = v_flex().gap(px(6.)).child(head).child(order::quick_grid(cells));

        let slippage = order::setting_chip("perp-slippage", "flame", Input::new(&self.perp_fields.slippage), 24., order::unit_word("%", &p), &p).tip(
            "Slippage\nthe band around the mark the keeper may fill in, and the funding swap's slippage",
        );
        let network = fmt::sol(self.engine.config().priority_lamports as f64 / 1e9 + 5e-6);
        let fee = order::setting_chip("perp-fee", "fuel", Input::new(&self.fee), 44., img(crate::assets::solana()).size(px(12.)).flex_none().into_any_element(), &p).tip(format!(
            "Priority fee\nwhat each order bids to land sooner, the same as in Settings\n{network} with the network's"
        ));
        let settings = h_flex().gap(px(6.)).items_center().child(slippage).child(fee);

        // The figures under the fields.
        let collateral = read_usd(&self.perp_fields.collateral.read(cx).value());
        let limit_price = read_price(&self.perp_fields.price.read(cx).value());
        let mut rows = v_flex().gap(px(4.)).font_features(ui::tabular());
        rows = rows
            .child(order::figure(
                if many { "Size, each" } else { "Size" },
                collateral.map_or_else(|| fmt::NONE.into(), |c| fmt::usd(c * leverage)),
                p.text,
                &p,
            ))
            .child(order::figure("Mark", info.mark.map_or_else(|| fmt::NONE.into(), |m| fmt::market_price(m, &info.unit)), p.muted, &p));
        // The last open's quote, as the server sized it.
        if let Some(q) = t.sending.iter().find_map(|s| s.placed.as_ref().and_then(|p| p.quote.clone())) {
            rows = rows.child(order::figure("Sized on", format!("{} · {}", fmt::price(q.mark.price_usd), q.mark.source), p.muted, &p));
            rows = rows.child(match q.est_liquidation_e6 {
                Some(liq) => order::figure("Liquidation, est.", fmt::price(liq as f64 / 1e6), p.warning, &p),
                None => order::figure("Liquidation, est.", "At no price", p.muted, &p),
            });
            if let Some(fee) = q.fee_usd_e6 {
                rows = rows.child(order::figure("Opening fee, at most", fmt::usd(fee as f64 / 1e6), p.muted, &p));
            }
        }

        let blocked = self.perp_blocked();
        let (label, ready) = match (&blocked, collateral) {
            (Some(why), _) => (why.clone(), false),
            (None, None) => ("Enter the collateral".into(), false),
            (None, Some(_)) if kind == Kind::Limit && limit_price.is_none() => ("Enter a limit price".into(), false),
            (None, Some(c)) => (
                format!(
                    "{} {} · {}{}",
                    side_label(side),
                    info.symbol,
                    fmt::usd(c * t.leverage),
                    if many { format!(" × {}", wallets.len()) } else { String::new() }
                ),
                true,
            ),
        };
        let id = market.to_string();
        let action = order::submit("perp-go", label, ready.then_some(tone), &p)
            .when(ready, |d| d.on_click(cx.listener(move |this, _, _, cx| this.perp_open(&id, cx))));

        let ticket = v_flex()
            .gap(px(10.))
            .p(px(12.))
            .rounded(px(8.))
            .border_1()
            .border_color(p.border)
            .bg(p.wash(0.015))
            .child(sides)
            .child(h_flex().justify_between().items_center().gap(px(8.)).child(kinds).child(pill))
            .child(collateral_field)
            .when(kind == Kind::Limit, |d| d.child(limit_field))
            .child(leverage_row)
            .child(quick)
            .child(settings)
            .child(rows)
            .child(action);

        v_flex()
            .gap(px(10.))
            .child(ticket)
            .child(self.perp_positions_view(market, blocked.is_none(), &p, window, cx))
            .children(self.perp_resting_view(market, blocked.is_none(), &p, cx))
    }

    /// The ticking wallets' positions here, with a close and the triggers.
    fn perp_positions_view(&mut self, market: &str, enabled: bool, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let positions = self.perp_positions(market);
        let unit = self.perp_market(market).map(|m| m.unit).unwrap_or_default();
        let side = self.perp_trade.side;
        let mut list = v_flex().gap(px(6.)).text_size(px(12.));
        if positions.is_empty() {
            list = list.child(
                h_flex()
                    .id("perp-no-position")
                    .gap(px(8.))
                    .items_center()
                    .py(px(2.))
                    .text_color(p.muted)
                    .tip("Added up from the fills of the wallets that trade on this market")
                    .child(ui::icon("layers").size(px(13.)).text_color(p.faint))
                    .child("No open position"),
            );
        }
        for (i, pos) in positions.iter().enumerate() {
            let tone = if pos.side == PerpSide::Long { p.up() } else { p.down() };
            let two = positions.iter().filter(|o| o.wallet == pos.wallet && o.side == pos.side).count() > 1;
            let named = pos.account.as_deref().filter(|_| two).map(fmt::short_str);
            let closes = [2_500u32, 5_000, 10_000].into_iter().enumerate().map(|(j, bps)| {
                let (id, pos) = (market.to_string(), pos.clone());
                ui::button_sized(
                    ("perp-close", i * 3 + j),
                    if bps == 10_000 { "Close".to_string() } else { format!("{}%", bps / 100) },
                    if bps == 10_000 { Tone::Outlined } else { Tone::Filled },
                    ui::Size::Xs,
                    p,
                    enabled,
                )
                .font_features(ui::tabular())
                    .when(enabled, |d| d.on_click(cx.listener(move |this, _, _, cx| this.perp_close(&id, &pos, two, bps, cx))))
            });
            list = list.child(
                v_flex()
                    .gap(px(6.))
                    .py(px(8.))
                    .border_t_1()
                    .border_color(p.border)
                    .font_features(ui::tabular())
                    .child(
                        h_flex()
                            .id(("perp-pos", i))
                            .justify_between()
                            .gap(px(8.))
                            .tip(format!("{}: added up from its fills", self.own_label(&pos.wallet).unwrap_or_default()))
                            .child(
                                h_flex()
                                    .gap(px(6.))
                                    .child(div().text_color(tone).font_weight(FontWeight::MEDIUM).child(side_label(pos.side)))
                                    .child(div().text_color(p.text).child(fmt::usd(pos.size_usd)))
                                    .child(div().text_color(p.muted).child(format!("@ {}", fmt::market_price(pos.entry, &unit)))),
                            )
                            .child(div().text_color(p.faint).truncate().child(self.own_label(&pos.wallet).unwrap_or_default())),
                    )
                    .child(
                        h_flex()
                            .gap(px(4.))
                            .items_center()
                            // Two on one side: which one this is.
                            .child(div().flex_1().text_color(p.body).children(named))
                            .children(closes),
                    ),
            );
        }
        if !positions.is_empty() {
            list = list.child(
                div()
                    .text_size(px(11.5))
                    .text_color(p.faint)
                    .child("25% and 50% close part of the size, and pay out its profit and its share of the collateral, less its loss and the fees."),
            );
        }
        let id_tp = market.to_string();
        let id_sl = market.to_string();
        let trigger = |id: &'static str, input: &Entity<InputState>, words: &'static str| {
            ui::field_frame(ui::has_focus(input, window, cx), p)
                .id(id)
                .flex_1()
                .min_w_0()
                .px(px(6.))
                .items_center()
                .font_features(ui::tabular())
                .tip(words)
                .child(Input::new(input).appearance(false).small())
        };
        let triggers = v_flex()
            .gap(px(6.))
            .child(
                h_flex()
                    .gap(px(6.))
                    .child(trigger("perp-tp", &self.perp_fields.take_profit, "The price that takes the profit: the whole position closes there"))
                    .child(
                        ui::button("perp-tp-set", "Set TP", Tone::Filled, p, enabled).w(px(72.))
                            .when(enabled, |d| d.on_click(cx.listener(move |this, _, _, cx| this.perp_tpsl(&id_tp, Trigger::TakeProfit, cx)))),
                    ),
            )
            .child(
                h_flex()
                    .gap(px(6.))
                    .child(trigger("perp-sl", &self.perp_fields.stop_loss, "The price that stops the loss: the whole position closes there"))
                    .child(
                        ui::button("perp-sl-set", "Set SL", Tone::Filled, p, enabled).w(px(72.))
                            .when(enabled, |d| d.on_click(cx.listener(move |this, _, _, cx| this.perp_tpsl(&id_sl, Trigger::StopLoss, cx)))),
                    ),
            );
        v_flex()
            .p(px(12.))
            .gap(px(10.))
            .rounded(px(8.))
            .border_1()
            .border_color(p.border)
            .bg(p.wash(0.015))
            .child(
                h_flex()
                    .justify_between()
                    .items_baseline()
                    .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(p.text).child("Positions"))
                    .child(div().text_size(px(11.5)).text_color(p.faint).child(format!("Triggers on the {}", side_label(side).to_lowercase()))),
            )
            .child(list)
            .child(triggers)
    }

    /// The orders placed here that rest on this market, with a cancel.
    fn perp_resting_view(&mut self, market: &str, enabled: bool, p: &Palette, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let here: Vec<(usize, Resting)> = self
            .perp_trade
            .resting
            .iter()
            .enumerate()
            .filter(|(_, r)| r.market == market)
            .map(|(i, r)| (i, r.clone()))
            .collect();
        if here.is_empty() {
            return None;
        }
        let mut list = v_flex().gap(px(6.)).text_size(px(12.));
        for (i, r) in here {
            let wait = r.jupiter && r.at.elapsed() < JUPITER_CANCEL_AFTER;
            let ok = enabled && !wait;
            list = list.child(
                h_flex()
                    .id(("perp-rest", i))
                    .justify_between()
                    .gap(px(8.))
                    .tip(format!("{}\n{}", r.order, self.own_label(&r.wallet).unwrap_or_default()))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_color(p.text).child(r.what.clone()))
                            // What its cancel's review will name.
                            .child(div().text_color(p.faint).child(fmt::short_str(&r.order))),
                    )
                    .child(
                        ui::button_sized(
                            ("perp-cancel", i),
                            if wait { format!("{}s", (JUPITER_CANCEL_AFTER - r.at.elapsed()).as_secs()) } else { "Cancel".into() },
                            Tone::Outlined,
                            ui::Size::Xs,
                            p,
                            ok,
                        )
                        .font_features(ui::tabular())
                        .when(wait, |d| d.tip("Jupiter takes a request back 45 s after it lands"))
                        .when(ok, |d| d.on_click(cx.listener(move |this, _, _, cx| this.perp_cancel(i, cx)))),
                    ),
            );
        }
        Some(
            v_flex()
                .p(px(12.))
                .gap(px(10.))
                .rounded(px(8.))
                .border_1()
                .border_color(p.border)
                .bg(p.wash(0.015))
                .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(p.text).child("Resting orders"))
                .child(list),
        )
    }

}

#[cfg(test)]
mod tests {
    use super::{positions, read_price, read_usd};
    use dad_desktop_engine::api::{PerpLeg, Trade};
    use dad_desktop_engine::PerpSide;

    fn fill(time: i64, side: &str, action: &str, size: f64, price: f64, position: &str) -> Trade {
        Trade {
            time,
            side: side.into(),
            price,
            perp: Some(PerpLeg {
                size_e6: Some(size * 1e6),
                price_e6: Some(price * 1e6),
                action: Some(action.into()),
                position: Some(position.into()),
            }),
            ..Trade::default()
        }
    }

    #[test]
    fn the_fills_add_up_to_the_positions_left_open() {
        let fills = vec![
            fill(3, "long", "add", 100., 120., "L"),
            fill(1, "long", "open", 100., 100., "L"),
            fill(4, "long", "reduce", 50., 125., "L"),
            fill(2, "short", "open", 30., 101., "S"),
            fill(5, "short", "close", 30., 99., "S"),
        ];
        let open = positions("W", &fills);
        assert_eq!(open.len(), 1, "the short closed");
        assert_eq!((open[0].side, open[0].size_usd), (PerpSide::Long, 150.));
        assert!((open[0].entry - 110.).abs() < 1e-9, "weighted by size: {}", open[0].entry);
    }

    #[test]
    fn two_positions_on_one_side_are_two_each_by_its_account() {
        let fills = vec![
            fill(1, "long", "open", 100., 100., "in SOL"),
            fill(2, "long", "open", 40., 110., "in USDC"),
            fill(3, "long", "reduce", 25., 120., "in SOL"),
        ];
        let open: Vec<_> = positions("W", &fills).into_iter().map(|p| (p.account.unwrap(), p.size_usd, p.entry)).collect();
        assert_eq!(open, vec![("in SOL".to_string(), 75., 100.), ("in USDC".to_string(), 40., 110.)]);
    }

    #[test]
    fn a_price_is_shown_as_it_is_sent() {
        assert_eq!(read_price("0.0000039512"), Some(0.000004));
        assert_eq!(read_price("123,45"), Some(123.45));
        assert_eq!(read_price("0.0000001"), None);
    }

    #[test]
    fn dollars_are_read() {
        assert_eq!(read_usd(" $12,5 "), Some(12.5));
        assert_eq!(read_usd("0"), None);
        assert_eq!(read_usd("abc"), None);
    }
}
