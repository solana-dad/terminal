//! **Perp orders**: `buildPerp` builds them on the server, one unsigned
//! transaction per wallet (the server signs nothing and holds no key); the
//! device reads each one itself ([`dad_vault::perp`]) and signs on approval,
//! as it does a swap; the engine sends them and follows each to its landing.
//! Before the device is asked, its reading is held to the ask
//! ([`PerpAsk::check`]): an order on another market, side, position or order,
//! of another size or at another price, that pays with another coin, or puts in
//! or gives back another collateral, is told and never shown for approval.
//!
//! What lands is an order, not a fill: a Jupiter request or a GMTrade order
//! that a keeper executes after it lands, at the venue's oracle, within the
//! order's band. Its fill comes on the market's tape
//! (`perpFillSubscribe`), as everybody's do.

use serde::Deserialize;
use serde_json::{json, Map, Value};

use dad_vault::perp::{GMTRADE_STORE, JUPITER_PERPS};
use dad_vault::{markets, PerpAction, PerpOrder, PerpVenue, Summary};
use dad_venue::Address;
use tokio::sync::watch;

use crate::engine::Progress;
use crate::WSOL;

/// `buildPerp`'s `op`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PerpOp {
    /// At the mark.
    Open,
    /// At `trigger_price` (GMTrade only).
    Limit,
    /// `close_bps` of the position, at the mark.
    Close,
    /// A take-profit or stop-loss of `close_bps` at `trigger_price`.
    Tpsl,
    /// A resting order's new trigger.
    Update,
    /// A resting order, back.
    Cancel,
    /// `amount_usd` of collateral in.
    Deposit,
    /// `amount_usd` of collateral out.
    Withdraw,
}

impl PerpOp {
    pub fn wire(self) -> &'static str {
        match self {
            PerpOp::Open => "open",
            PerpOp::Limit => "limit",
            PerpOp::Close => "close",
            PerpOp::Tpsl => "tpsl",
            PerpOp::Update => "update",
            PerpOp::Cancel => "cancel",
            PerpOp::Deposit => "deposit",
            PerpOp::Withdraw => "withdraw",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PerpSide {
    Long,
    Short,
}

impl PerpSide {
    pub fn wire(self) -> &'static str {
        match self {
            PerpSide::Long => "long",
            PerpSide::Short => "short",
        }
    }
}

/// A take-profit or a stop-loss.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    TakeProfit,
    StopLoss,
}

/// One perp operation of a wallet, as `buildPerp` takes it. USD figures are
/// dollars.
#[derive(Debug, Clone, PartialEq)]
pub struct PerpAsk {
    /// The market as `getMarkets` lists it.
    pub market: String,
    pub op: PerpOp,
    pub side: PerpSide,
    pub collateral_usd: Option<f64>,
    pub leverage: Option<f64>,
    pub trigger_price: Option<f64>,
    pub trigger: Option<Trigger>,
    pub close_bps: Option<u32>,
    /// Of a part closed, its share of the collateral too, less its loss.
    /// Without it that part pays its profit alone.
    pub return_collateral: bool,
    pub amount_usd: Option<f64>,
    /// The resting order of a cancel or an update.
    pub order: Option<String>,
    /// The position a close or a trigger is on, by its account: GMTrade keeps
    /// one per collateral, so a wallet can have two on one market and side,
    /// and an ask that names neither is refused.
    pub position: Option<String>,
    /// What the wallet pays the collateral with: `None` for the collateral
    /// itself (native SOL for wSOL), `SOL`, or a mint.
    pub funding_mint: Option<String>,
    pub slippage_bps: u32,
    /// The market's price on the trader's screen. Not sent: the order's price
    /// limit is held to it.
    pub seen_price: Option<f64>,
}

impl PerpAsk {
    /// An ask of `op` on `market`, nothing else set.
    pub fn new(market: impl Into<String>, op: PerpOp, side: PerpSide, slippage_bps: u32) -> PerpAsk {
        PerpAsk {
            market: market.into(),
            op,
            side,
            collateral_usd: None,
            leverage: None,
            trigger_price: None,
            trigger: None,
            close_bps: None,
            return_collateral: false,
            amount_usd: None,
            order: None,
            position: None,
            funding_mint: None,
            slippage_bps,
            seen_price: None,
        }
    }

    /// `buildPerp`'s params for `wallet`, bidding `priority_lamports`.
    pub fn params(&self, wallet: &Address, priority_lamports: u64) -> Value {
        let mut p = Map::new();
        p.insert("market".into(), json!(self.market));
        p.insert("wallet".into(), json!(wallet.to_string()));
        p.insert("op".into(), json!(self.op.wire()));
        p.insert("side".into(), json!(self.side.wire()));
        p.insert("slippageBps".into(), json!(self.slippage_bps));
        if priority_lamports > 0 {
            p.insert("prioritizationFeeLamports".into(), json!(priority_lamports));
        }
        for (k, v) in [("collateralUsd", self.collateral_usd), ("amountUsd", self.amount_usd)] {
            if let Some(v) = v {
                p.insert(k.into(), json!(usd(v)));
            }
        }
        if let Some(l) = self.leverage {
            p.insert("leverage".into(), json!(decimal(l, 2)));
        }
        if let Some(v) = self.trigger_price.and_then(price_taken) {
            p.insert("triggerPrice".into(), json!(usd(v)));
        }
        if let Some(t) = self.trigger {
            p.insert(
                "trigger".into(),
                json!(match t {
                    Trigger::TakeProfit => "tp",
                    Trigger::StopLoss => "sl",
                }),
            );
        }
        if let Some(b) = self.close_bps {
            p.insert("closeBps".into(), json!(b.min(10_000)));
        }
        if self.return_collateral {
            p.insert("returnCollateral".into(), json!(true));
        }
        if let Some(o) = &self.order {
            p.insert("order".into(), json!(o));
        }
        if let Some(v) = &self.position {
            p.insert("position".into(), json!(v));
        }
        if let Some(m) = &self.funding_mint {
            p.insert("fundingMint".into(), json!(m));
        }
        Value::Object(p)
    }
}

/// What is known of an order besides its bytes and its ask.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Known {
    /// The position it closes or takes collateral from, as its account holds
    /// it.
    pub position: Option<Held>,
    /// The mark an open says it was sized on.
    pub mark: Option<f64>,
    /// SOL in USD.
    pub sol_usd: Option<f64>,
}

/// A position, as its account holds it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Held {
    /// USD with six decimals.
    pub size_e6: u64,
    /// The price it was opened at, of all its opens.
    pub entry: f64,
    /// USD with six decimals on Jupiter, atoms of `mint` on GMTrade.
    pub collateral: u64,
    /// GMTrade's collateral.
    pub mint: Option<Address>,
}

impl Held {
    /// What closing `bps` of it gives back of the collateral, at least and at
    /// most: that part of it, less the part's own loss at a price between
    /// `at`'s two, taken from a collateral of `decimals` whose coin is worth
    /// between `coin`'s two.
    fn share_back(&self, long: bool, bps: u32, at: (f64, f64), coin: (f64, f64), decimals: u8) -> (f64, f64) {
        let size = self.size_e6 as f64 / 1e6;
        // The size is cut at a millionth of a dollar.
        let lost = |at: f64, cut: f64| (size * if long { self.entry - at } else { at - self.entry } / self.entry + cut).max(0.);
        let back = |lost: f64, coin: f64| (self.collateral as f64 - lost / coin * 10f64.powi(decimals.into())).max(0.) * f64::from(bps) / 1e4;
        let (worst, best) = if long { at } else { (at.1, at.0) };
        (back(lost(worst, 1e-6), coin.0), back(lost(best, -1e-6), coin.1))
    }
}

impl PerpAsk {
    /// Whether the order the device read in the bytes is this one: `Err` says
    /// what is not. What the bytes do not say is not held to anything: a
    /// GMTrade cancel names its order alone.
    pub fn check(&self, read: &Summary, known: Known) -> Result<(), String> {
        let Some(o) = &read.perp else { return refuse("is not a perp order") };
        let long = self.side == PerpSide::Long;

        let trigger = self.trigger.filter(|_| self.op == PerpOp::Tpsl);
        if does(o) != Some((self.op, trigger)) {
            let read = does(o).map_or("a trigger that says no direction", |(op, t)| words(op, t));
            return not("operation", read, words(self.op, trigger));
        }
        match &o.market {
            Some(m) if m.address != self.market => return not("market", &format!("{} ({})", m.name, m.address), &self.market),
            None if o.action != PerpAction::Cancel => return refuse("says no market"),
            _ => {}
        }
        if let Some(side) = o.side.filter(|s| (*s == dad_vault::PerpSide::Long) != long) {
            let read = if side == dad_vault::PerpSide::Long { "long" } else { "short" };
            return not("side", read, self.side.wire());
        }
        if matches!(self.op, PerpOp::Cancel | PerpOp::Update) && self.order.as_ref() != Some(&o.order) {
            return not("order", &o.order, self.order.as_deref().unwrap_or("named"));
        }
        if let Some(asked) = self.position.as_ref().filter(|p| o.position.as_ref() != Some(p)) {
            return not("position", o.position.as_deref().unwrap_or("not named"), asked);
        }
        let mint = o.mint.as_deref();
        if let Some(held) = known.position.and_then(|p| p.mint).map(|m| m.to_string()).filter(|m| mint != Some(m)) {
            return not("collateral", coin_name(mint), coin_name(Some(&held)));
        }

        // The size: what an opening's collateral and leverage make, or the
        // part of the position a close takes, as the chain holds it.
        let bps = self.close_bps.unwrap_or(10_000).min(10_000);
        let size = |e6: u64| dollars(e6 as f64 / 1e6);
        match self.op {
            PerpOp::Open | PerpOp::Limit => {
                let (Some(collateral), Some(leverage)) = (self.collateral_usd, self.leverage) else {
                    return refuse("opens a size nobody asked for");
                };
                // The digits `params` sends.
                let want = ((collateral * 1e6).round() as u128 * (leverage * 100.).round() as u128 / 100) as u64;
                if o.size_usd_e6.abs_diff(want) > 1 {
                    return not("size", &size(o.size_usd_e6), &size(want));
                }
            }
            PerpOp::Close | PerpOp::Tpsl => {
                if o.entire && bps < 10_000 {
                    return not("size", "the whole position", &format!("{}% of it", decimal(f64::from(bps) / 100., 2)));
                }
                if !o.entire {
                    let Some(held) = known.position else {
                        return refuse("closes a size that could not be checked: its position was not read. Try again");
                    };
                    let want = (u128::from(held.size_e6) * u128::from(bps) / 10_000) as u64;
                    if o.size_usd_e6.abs_diff(want) > 1 {
                        return not("size", &size(o.size_usd_e6), &size(want));
                    }
                }
            }
            PerpOp::Update if o.size_usd_e6 > 0 => return refuse("changes the size of the one it moves"),
            PerpOp::Withdraw if o.venue == PerpVenue::Jupiter => {
                let want = self.amount_usd.map_or(0, |v| (v * 1e6).round() as u64);
                if o.collateral_usd_e6 != want {
                    return not("collateral out", &size(o.collateral_usd_e6), &size(want));
                }
            }
            _ => {}
        }

        // The price it waits for, to the digit.
        let price = |e12: u128| e12 as f64 / 1e12;
        let shown = |v: Option<f64>| v.map_or("none".to_string(), |v| format!("${}", decimal(v, 9)));
        let asked = self.trigger_price.and_then(price_taken);
        let asked_e12 = asked.map(|v| (v * 1e6).round() as u128 * 1_000_000);
        if o.trigger_price_e12 != asked_e12 {
            return not("trigger price", &shown(o.trigger_price_e12.map(price)), &shown(asked));
        }

        // The worst price: the slippage past the price it waits for or was
        // sized on, and never short of it, or it would not fill there. A close
        // says no mark, and the price on screen can be hours old in a quiet
        // market: a limit is only held to be of its size, and the review shows
        // it.
        let limit = o.price_limit_e12.map(price);
        let slippage = f64::from(self.slippage_bps.min(10_000)) / 10_000.;
        let opens = matches!(self.op, PerpOp::Open | PerpOp::Limit);
        let sized_on = match self.op {
            PerpOp::Limit | PerpOp::Tpsl => asked,
            PerpOp::Open => known.mark,
            _ => None,
        };
        let limited = || shown(limit);
        if let (Some(at), Some(l)) = (sized_on, limit) {
            let worst = if long == opens { at * (1. + slippage) } else { at * (1. - slippage) };
            // The mark is said to a millionth of a dollar.
            let give = at * 1e-6 + 1e-6;
            if l < at.min(worst) - give || l > at.max(worst) + give {
                return not("price limit", &limited(), &format!("within {} of {}", shown(Some(worst)), shown(Some(at))));
            }
        }
        if matches!(self.op, PerpOp::Open | PerpOp::Limit | PerpOp::Close) && limit.is_none_or(|l| l <= 0.) {
            return refuse("has no price limit");
        }
        let near = self.seen_price.filter(|_| matches!(self.op, PerpOp::Open | PerpOp::Close)).or(asked);
        if let (Some(at), Some(l)) = (near, limit) {
            if l < at * (1. - slippage) / 2. || l > at * (1. + slippage) * 2. {
                return not("price limit", &limited(), &format!("near {}", shown(Some(at))));
            }
        }

        // The collateral. Of a part closed, its share less its loss at the
        // price the order was sized on: the one it waits for, or the mark its
        // limit is the slippage away from. More would bring the rest nearer
        // its liquidation, less would keep back what was asked for.
        let jupiter = o.venue == PerpVenue::Jupiter;
        if o.action.closes() {
            let out = if jupiter { o.collateral_usd_e6 } else { o.collateral_atoms };
            if !self.return_collateral || bps == 10_000 {
                return if out > 0 { refuse("takes collateral out, which nobody asked for") } else { Ok(()) };
            }
            let decimals = mint.and_then(markets::collateral).filter(|_| !jupiter).map_or(6, |(_, d)| d);
            let at = match (asked, limit) {
                // To what is left of a price for one atom.
                (Some(p), _) => (p * (1. - 1e-9), p * (1. + 1e-9)),
                (None, Some(l)) => {
                    let away = if long { 1. - slippage } else { 1. + slippage };
                    // The last digit the venue's own price has.
                    let digit = if jupiter { 1e-6 } else { 2e-11 };
                    ((l - digit) / away, (l + digit) / away)
                }
                (None, None) => return refuse("has no price limit"),
            };
            let coin = match o.market.as_ref().zip(mint) {
                _ if jupiter => (1., 1.),
                Some((m, mint)) if is_asset(&m.name, mint) => at,
                // Its price for the server is its oracle's, not the one here.
                _ => match self.coin_usd(o, mint, known.sol_usd) {
                    Some(p) => (p * 0.97, p * 1.03),
                    None => return unpriced(mint),
                },
            };
            let Some(held) = known.position else { return refuse("closes a position that was not read. Try again") };
            let (least, most) = held.share_back(long, bps, at, coin, decimals);
            // The atom or two the server's whole numbers drop.
            let give = 2. + most * 1e-9;
            let said = |v: f64| if jupiter { dollars(v.max(0.) / 1e6) } else { coins(mint, v.max(0.)) };
            if (out as f64) < least - give || out as f64 > most + give {
                return not("collateral out", &said(out as f64), &format!("{}, that part's share less its loss", said(most)));
            }
            return Ok(());
        }

        // What goes in, what pays for it and what is taken out, at the price
        // the app has: within a factor of two, which no slippage or late price
        // makes and a coin or a digit taken for another does.
        let worth = |what: &str, mint: Option<&str>, atoms: u64, usd: Option<f64>| {
            let Some(price) = self.coin_usd(o, mint, known.sol_usd) else { return unpriced(mint).map(|()| 0.) };
            let decimals = mint.and_then(markets::collateral).map_or(0, |(_, d)| d);
            let (is, asked) = (atoms as f64 / 10f64.powi(decimals.into()) * price, usd.unwrap_or(0.));
            if is < asked / 2. || is > asked * 2. || atoms == 0 {
                return not(what, &format!("{}, about {}", coins(mint, atoms as f64), dollars(is)), &dollars(asked)).map(|()| 0.);
            }
            Ok(is)
        };
        if o.action.takes_collateral() {
            let asked = if self.op == PerpOp::Deposit { self.amount_usd } else { self.collateral_usd };
            let put = worth("collateral", mint, o.collateral_atoms, asked)?;
            let sol = WSOL.to_string();
            let pays = match self.funding_mint.as_deref() {
                None => mint,
                Some("SOL") => Some(sol.as_str()),
                other => other,
            };
            let paid = read.spend_mint.as_deref();
            if paid != pays {
                return not("payment", &format!("in {}", coin_name(paid)), coin_name(pays));
            }
            let most = worth("payment", paid, read.spend_max, asked)?;
            // Each within two of the dollars asked, and not four apart: no
            // program holds the swap between them to a price, and what it
            // loses is the pool's. The quarter is for two prices of the app a
            // little apart.
            if most > put * (1. + slippage) * 1.25 {
                return refuse(&format!("pays up to {} for {} of collateral", dollars(most), dollars(put)));
            }
        }
        if self.op == PerpOp::Withdraw && !jupiter {
            if known.position.is_none() {
                return refuse("takes collateral out of a position that was not read. Try again");
            }
            worth("collateral out", mint, o.collateral_atoms, self.amount_usd)?;
        }
        Ok(())
    }

    /// Whether it closes a part of a position, and asks for its share.
    fn share_of(&self, o: &PerpOrder) -> bool {
        self.return_collateral && o.action.closes() && self.close_bps.is_some_and(|b| b < 10_000)
    }

    /// Whether [`Self::check`] may need a coin's price for `o`: what goes in,
    /// what a withdrawal takes out, and the loss of a part closed, which
    /// Jupiter counts in dollars and GMTrade in the coin. A cancel and a whole
    /// close need none.
    pub(crate) fn needs_price(&self, o: &PerpOrder) -> bool {
        o.collateral_atoms > 0 || (o.venue == PerpVenue::Gmtrade && self.share_of(o))
    }

    /// `why` `o` was refused, and what works without a price when it was a
    /// part's share of a coin the market does not price.
    pub(crate) fn told(&self, o: &PerpOrder, why: String) -> String {
        let mint = o.mint.as_deref();
        let own = o.market.as_ref().zip(mint).is_some_and(|(m, mint)| is_asset(&m.name, mint));
        if o.venue == PerpVenue::Jupiter || own || !self.share_of(o) {
            return why;
        }
        if why.contains("whose price is not known") {
            format!("{why}, or close the whole position, which needs no price")
        } else if why.contains("Its collateral out is") {
            let coin = coin_name(mint);
            format!("{why}. The price of {coin} here may be old: try again, or close the whole position, which needs no price")
        } else {
            why
        }
    }

    /// How much of its position `o` closes, once [`Self::check`] took it.
    /// `None`: it closes nothing.
    pub(crate) fn closes(&self, o: &PerpOrder, known: Known) -> Option<Closes> {
        let bps = self.close_bps.unwrap_or(10_000).min(10_000);
        if !o.action.closes() {
            return None;
        }
        if o.entire || bps == 10_000 {
            return Some(Closes::Whole);
        }
        // What stays behind the rest, in dollars, at the price it was sized on.
        let stays = || {
            let (held, mint, market) = (known.position?, o.mint.as_deref()?, o.market.as_ref()?);
            let long = self.side == PerpSide::Long;
            let slippage = f64::from(self.slippage_bps.min(10_000)) / 10_000.;
            let mark = || Some(o.price_limit_e12? as f64 / 1e12 / if long { 1. - slippage } else { 1. + slippage });
            let at = self.trigger_price.and_then(price_taken).or_else(mark)?;
            let coin = if is_asset(&market.name, mint) { at } else { self.coin_usd(o, Some(mint), known.sol_usd)? };
            let (_, decimals) = markets::collateral(mint)?;
            let left = held.collateral.saturating_sub(o.collateral_atoms) as f64 / 10f64.powi(decimals.into()) * coin;
            let won = held.size_e6 as f64 / 1e6 * if long { at - held.entry } else { held.entry - at } / held.entry;
            // The part's profit is paid out; its loss is of what stays.
            Some(left + won - won.max(0.) * f64::from(bps) / 1e4)
        };
        let all = o.venue == PerpVenue::Gmtrade && stays().is_some_and(|usd| usd < 1.);
        Some(if all { Closes::WholeInstead } else { Closes::Part })
    }

    /// The dollars of a coin of `mint`, as the app has them: the market's own
    /// asset at the price on screen, SOL at its price, a stable at one.
    fn coin_usd(&self, o: &PerpOrder, mint: Option<&str>, sol_usd: Option<f64>) -> Option<f64> {
        let mint = mint?;
        let seen = self.seen_price.filter(|_| o.market.as_ref().is_some_and(|m| is_asset(&m.name, mint)));
        let price = match markets::collateral(mint)?.0 {
            "USDC" | "USDT" => Some(1.),
            "SOL" => sol_usd.or(seen),
            _ => seen,
        };
        price.filter(|p| p.is_finite() && *p > 0.)
    }
}

fn not(what: &str, read: &str, asked: &str) -> Result<(), String> {
    Err(format!("Not signed: the order built is not the one asked for. Its {what} is {read}, not {asked}"))
}

fn refuse(why: &str) -> Result<(), String> {
    Err(format!("Not signed: the order built {why}"))
}

fn unpriced(mint: Option<&str>) -> Result<(), String> {
    refuse(&format!("moves {}, whose price is not known here: its amount could not be checked. Try again", coin_name(mint)))
}

/// Whether `mint` is the asset of the market of this `name`, itself or wrapped.
fn is_asset(name: &str, mint: &str) -> bool {
    let asset = name.split("-PERP").next();
    markets::collateral(mint).is_some_and(|(coin, _)| Some(coin) == asset || coin.strip_prefix('w') == asset)
}

fn coin_name(mint: Option<&str>) -> &str {
    mint.map_or("nothing", |m| markets::collateral(m).map_or(m, |(name, _)| name))
}

/// `atoms` of `mint`, in coins, by name.
fn coins(mint: Option<&str>, atoms: f64) -> String {
    match mint.and_then(markets::collateral) {
        Some((name, decimals)) => format!("{} {name}", decimal(atoms / 10f64.powi(decimals.into()), decimals.into())),
        None => format!("{atoms} atoms of {}", coin_name(mint)),
    }
}

/// The ask `o` answers. `None`: a trigger that does not say which way.
fn does(o: &PerpOrder) -> Option<(PerpOp, Option<Trigger>)> {
    let long = o.side == Some(dad_vault::PerpSide::Long);
    Some(match o.action {
        PerpAction::Increase => (PerpOp::Open, None),
        PerpAction::LimitIncrease => (PerpOp::Limit, None),
        PerpAction::AddCollateral => (PerpOp::Deposit, None),
        PerpAction::Decrease => (PerpOp::Close, None),
        PerpAction::RemoveCollateral => (PerpOp::Withdraw, None),
        PerpAction::TakeProfit => (PerpOp::Tpsl, Some(Trigger::TakeProfit)),
        PerpAction::StopLoss => (PerpOp::Tpsl, Some(Trigger::StopLoss)),
        // Jupiter's: a long takes its profit above, a short below.
        PerpAction::Trigger if o.trigger_above? == long => (PerpOp::Tpsl, Some(Trigger::TakeProfit)),
        PerpAction::Trigger => (PerpOp::Tpsl, Some(Trigger::StopLoss)),
        PerpAction::Update => (PerpOp::Update, None),
        PerpAction::Cancel => (PerpOp::Cancel, None),
    })
}

fn words(op: PerpOp, trigger: Option<Trigger>) -> &'static str {
    match (op, trigger) {
        (PerpOp::Open, _) => "an open",
        (PerpOp::Limit, _) => "a limit",
        (PerpOp::Close, _) => "a close",
        (PerpOp::Tpsl, Some(Trigger::StopLoss)) => "a stop loss",
        (PerpOp::Tpsl, _) => "a take profit",
        (PerpOp::Update, _) => "a move of an order",
        (PerpOp::Cancel, _) => "a cancel",
        (PerpOp::Deposit, _) => "a deposit of collateral",
        (PerpOp::Withdraw, _) => "a withdrawal of collateral",
    }
}

/// The position `account` holds for `wallet`: Jupiter's `Position`, or
/// GMTrade's, whose entry is its size in dollars over its size in tokens.
pub(crate) fn held(wallet: &Address, account: &dad_venue::Account) -> Option<Held> {
    /// Anchor's `sha256("account:Position")[..8]`: both programs' name.
    const POSITION: [u8; 8] = [0xaa, 0xbc, 0x8f, 0xe4, 0x7a, 0x40, 0xf7, 0xd0];
    let d = &account.data;
    let owner = |at: usize| d.get(at..at + 32) == Some(wallet.as_ref());
    if !d.starts_with(&POSITION) {
        return None;
    }
    let u64_at = |at: usize| Some(u64::from_le_bytes(d.get(at..at + 8)?.try_into().ok()?));
    let u128_at = |at: usize| Some(u128::from_le_bytes(d.get(at..at + 16)?.try_into().ok()?));
    let key_at = |at: usize| Address::try_from(d.get(at..at + 32)?).ok();
    if account.owner == JUPITER_PERPS && owner(8) {
        Some(Held { size_e6: u64_at(161)?, entry: u64_at(153)? as f64 / 1e6, collateral: u64_at(169)?, mint: None })
    } else if account.owner == GMTRADE_STORE && owner(56) {
        let decimals = markets::index_decimals(&key_at(88)?.to_string())?;
        let tokens = u128_at(184)? as f64 / 10f64.powi(decimals.into());
        let size_e6 = u64::try_from(u128_at(216)? / 100_000_000_000_000).ok()?;
        Some(Held {
            size_e6,
            entry: size_e6 as f64 / 1e6 / tokens,
            collateral: u64::try_from(u128_at(200)?).ok()?,
            mint: key_at(120),
        })
    } else {
        None
    }
}

/// `v` with at most `places` decimals, its trailing zeros dropped.
fn decimal(v: f64, places: usize) -> String {
    let s = format!("{v:.places$}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

/// Dollars, as a refusal says them.
fn dollars(v: f64) -> String {
    format!("${}", usd(v))
}

/// Dollars as `buildPerp` reads them: up to six decimals.
fn usd(v: f64) -> String {
    decimal(v, 6)
}

/// The price `buildPerp` takes for `v`: dollars too, six decimals at most, so
/// what is shown is what is sent, and a price under a millionth of a dollar is
/// not one it takes.
pub fn price_taken(v: f64) -> Option<f64> {
    let taken = (v * 1e6).round() / 1e6;
    (taken.is_finite() && taken > 0.).then_some(taken)
}

/// The mark an open or a limit is sized on.
#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PerpMark {
    pub price_usd: f64,
    /// `doves` (Jupiter's oracle), `chainlink` (GMTrade's feed), or `venue`:
    /// what GMTrade's keeper executes at now, its feed being older.
    pub source: String,
}

/// `buildPerp`'s `quote`: open and limit.
#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PerpQuote {
    pub mark: PerpMark,
    pub collateral_mint: String,
    pub collateral_amount: String,
    pub notional_usd_e6: u64,
    pub leverage_bps: u64,
    /// The opening's fee, at most.
    pub fee_usd_e6: Option<u64>,
    /// `None` where no price liquidates the position.
    pub est_liquidation_e6: Option<u64>,
}

#[derive(Deserialize, Debug, Clone, Default, PartialEq)]
pub struct PerpAccounts {
    pub position: Option<String>,
    /// The request or order the transaction places or closes: what a
    /// cancel and an update take.
    pub order: Option<String>,
}

/// `buildPerp`'s answer.
#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PerpBuilt {
    pub transaction: String,
    pub last_valid_block_height: u64,
    #[serde(default)]
    pub accounts: PerpAccounts,
    pub quote: Option<PerpQuote>,
    pub venue_form: Option<String>,
    pub client_order_id: Option<String>,
}

impl crate::rpc::Http {
    /// `buildPerp` of `ask` for `wallet`.
    pub async fn build_perp(&self, wallet: &Address, ask: &PerpAsk, priority_lamports: u64) -> Result<PerpBuilt, String> {
        self.call("buildPerp", ask.params(wallet, priority_lamports)).await
    }
}

/// How much of its position an order closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Closes {
    Whole,
    Part,
    /// A part, and the venue closes all of it: GMTrade keeps no position with
    /// less than a dollar behind it.
    WholeInstead,
}

/// A perp order on its way: what the window keeps of its build.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Placed {
    pub accounts: PerpAccounts,
    pub quote: Option<PerpQuote>,
    pub venue_form: Option<String>,
    /// `None`: it closes nothing.
    pub closes: Option<Closes>,
}

/// One wallet's perp order, as [`crate::Engine::perp`] follows it.
pub struct PerpWatch {
    pub progress: watch::Receiver<Progress>,
    /// What its build said, once it built.
    pub placed: watch::Receiver<Option<Placed>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_params_are_buildperps() {
        let mut a = PerpAsk::new("7xS2", PerpOp::Open, PerpSide::Long, 100);
        a.collateral_usd = Some(10.);
        a.leverage = Some(2.5);
        a.funding_mint = Some("SOL".into());
        let p = a.params(&Address::default(), 20_000);
        assert_eq!(p["op"], "open");
        assert_eq!(p["side"], "long");
        assert_eq!(p["collateralUsd"], "10");
        assert_eq!(p["leverage"], "2.5");
        assert_eq!(p["prioritizationFeeLamports"], 20_000);
        assert_eq!(p["fundingMint"], "SOL");
        assert!(p.get("triggerPrice").is_none() && p.get("closeBps").is_none() && p.get("position").is_none());
        assert!(p.get("returnCollateral").is_none());

        let mut t = PerpAsk::new("M", PerpOp::Tpsl, PerpSide::Short, 50);
        t.trigger = Some(Trigger::StopLoss);
        t.trigger_price = Some(123.456789123);
        t.close_bps = Some(20_000);
        t.return_collateral = true;
        t.position = Some("9kLu".into());
        let p = t.params(&Address::default(), 0);
        assert_eq!((p["trigger"].as_str(), p["triggerPrice"].as_str()), (Some("sl"), Some("123.456789")));
        assert_eq!(p["closeBps"], 10_000);
        assert_eq!(p["position"], "9kLu");
        assert_eq!(p["returnCollateral"], true);
        assert!(p.get("prioritizationFeeLamports").is_none());

        // Under a millionth: no price it takes.
        t.trigger_price = Some(4e-7);
        assert!(t.params(&Address::default(), 0).get("triggerPrice").is_none());
        assert_eq!(price_taken(0.0000039512), Some(0.000004), "what is sent, and what is shown");
    }

    #[test]
    fn an_answer_is_read() {
        let b: PerpBuilt = serde_json::from_value(json!({
            "transaction": "AQ==", "lastValidBlockHeight": 433470002, "txVersion": 0,
            "accounts": {"order": "A4sg", "position": "9kLu"},
            "quote": {"collateralAmount": "90746034", "collateralMint": "So11111111111111111111111111111111111111112",
                "collateralUsdE6": 10000000, "estLiquidationE6": 55760012, "feeUsdE6": 12000, "leverageBps": 20000,
                "mark": {"priceE6": 110197653, "priceUsd": 110.197653, "publishTime": 1791674052, "slot": 455432682, "source": "doves"},
                "notionalUsdE6": 20000000},
            "venueForm": "keeper: the request lands now and a keeper executes it; cancellable after 45 s"
        }))
        .unwrap();
        assert_eq!(b.accounts.order.as_deref(), Some("A4sg"));
        let q = b.quote.unwrap();
        assert_eq!((q.mark.source.as_str(), q.notional_usd_e6, q.fee_usd_e6), ("doves", 20_000_000, Some(12_000)));

        // GMTrade sized on its keeper's price, at a leverage no price liquidates.
        let b: PerpBuilt = serde_json::from_value(json!({
            "transaction": "AQ==", "lastValidBlockHeight": 433470002,
            "accounts": {"order": "A4sg", "position": "9kLu"},
            "quote": {"collateralAmount": "20000000", "collateralMint": "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v",
                "collateralUsdE6": 20000000, "feeUsdE6": 12000, "closeFeeUsdE6": 12000, "leverageBps": 10000,
                "mark": {"priceE6": 61666820, "priceUsd": 61.66682, "slot": 485702473, "source": "venue"},
                "notionalUsdE6": 20000000}
        }))
        .unwrap();
        let q = b.quote.unwrap();
        assert_eq!((q.mark.source.as_str(), q.fee_usd_e6, q.est_liquidation_e6), ("venue", Some(12_000), None));
    }

    use base64::Engine as _;

    const JUP_SOL: &str = "7xS2gz2bTp3fwCC7knJvUWTEU9Tycczu6VhJYKgi1wdz";
    const JUP_BTC: &str = "5Pv3gM9JrFFH883SWAhvJC9RPYmo8UNxuFtv5bMMALkm";
    const GM_SOL: &str = "BwN2FWixP5JyKjJNyD1YcRKN1XhgvFtnzrPrkfyb4DkW";
    const GM_LINK: &str = "3pHXv5NsrxwkDdus2e1rTHoaNK9zUUnGwcwg1oeeCGzd";
    const GM_XRP: &str = "FVUbre5BEnWKAN5ZxQ6MUgezS1X2ZUecq4HZDDsa1Q6i";
    const USDC: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
    const WBTC: &str = "3NZ9JMVBmGAqocybic2c7LQCJScmgsAZ6vQqTDzcqmJh";

    /// A build of the vault's fixtures, as the vault reads it, and what was
    /// known of it: the position it is on, and what it was sized on.
    fn fixture(name: &str) -> (Summary, Known) {
        let all: Vec<Value> = serde_json::from_str(include_str!("../../vault/tests/fixtures/perp_builds.json")).unwrap();
        let b = all.iter().find(|b| b["name"] == name).unwrap();
        let wallet = dad_vault::keys::decode_address(b["wallet"].as_str().unwrap()).unwrap();
        let wire = base64::engine::general_purpose::STANDARD.decode(b["transaction"].as_str().unwrap()).unwrap();
        let read = dad_vault::sign::inspect(&wallet, &wire, &dad_vault::Policy::default()).unwrap();
        let mint = read.perp.as_ref().and_then(|o| o.mint.as_ref()).filter(|_| name.starts_with("gmtrade")).map(|m| m.parse().unwrap());
        let position = match name {
            // Both had lost.
            "jupiter_close_part" => Held { size_e6: 7_340_433_732, entry: 63.790262, collateral: 2_932_113_167, mint },
            "gmtrade_close_part" => Held { size_e6: 1_394_560_400, entry: 0.774477124, collateral: 11_532_486_019, mint },
            // The LINK position's size.
            _ => Held { size_e6: 3_282_316_821, entry: 8., collateral: 1_000_000_000, mint },
        };
        let sol_usd = Some(if name.ends_with("_part") { 59.87 } else { 61.7 });
        (read, Known { position: Some(position), mark: b["quote"]["mark"]["priceUsd"].as_f64(), sol_usd })
    }

    fn order(read: &mut Summary) -> &mut PerpOrder {
        read.perp.as_mut().unwrap()
    }

    /// What each fixture was asked with.
    fn asked(name: &str) -> PerpAsk {
        use PerpOp::*;
        use PerpSide::{Long, Short};
        let (market, op, side) = match name {
            "jupiter_open" => (JUP_SOL, Open, Long),
            "jupiter_open_funded" => (JUP_SOL, Open, Short),
            "gmtrade_open_funded" => (GM_SOL, Open, Short),
            "gmtrade_limit" => (GM_SOL, Limit, Long),
            "jupiter_close" => (JUP_SOL, Close, Long),
            "gmtrade_close" => (GM_LINK, Close, Long),
            "jupiter_close_part" => (JUP_SOL, Close, Long),
            "gmtrade_close_part" => (GM_XRP, Close, Short),
            "jupiter_take_profit" | "jupiter_stop_loss" => (JUP_SOL, Tpsl, Long),
            "gmtrade_take_profit" | "gmtrade_stop_loss" => (GM_LINK, Tpsl, Long),
            "gmtrade_update" => (GM_SOL, Update, Long),
            "jupiter_cancel" => (JUP_BTC, Cancel, Short),
            "jupiter_cancel_sol" => (JUP_SOL, Cancel, Long),
            "gmtrade_cancel" | "gmtrade_cancel_sol" => (GM_SOL, Cancel, Long),
            "jupiter_deposit" => (JUP_SOL, Deposit, Long),
            "jupiter_withdraw" => (JUP_SOL, Withdraw, Long),
            "gmtrade_deposit" => (GM_LINK, Deposit, Long),
            "gmtrade_withdraw" => (GM_LINK, Withdraw, Long),
            n => panic!("{n}"),
        };
        let mut a = PerpAsk::new(market, op, side, 100);
        let order = fixture(name).0.perp.unwrap();
        match op {
            Open | Limit => {
                a.collateral_usd = Some(if name == "jupiter_open_funded" { 20. } else { 10. });
                a.leverage = Some(2.);
                a.funding_mint = Some("SOL".into());
            }
            Close | Tpsl => {
                a.return_collateral = name.ends_with("_part");
                a.close_bps = Some(match name {
                    "jupiter_close_part" => 2_500,
                    "gmtrade_close_part" => 5_000,
                    _ => 10_000,
                });
                a.position = order.position;
            }
            Update | Cancel => a.order = Some(order.order),
            Deposit => (a.amount_usd, a.funding_mint) = (Some(3.), Some("SOL".into())),
            Withdraw => a.amount_usd = Some(1.),
        }
        let screen = match market {
            GM_LINK => 7.9,
            GM_XRP => 0.8034,
            _ => 61.7,
        };
        a.seen_price = matches!(op, Open | Close).then_some(screen);
        (a.trigger, a.trigger_price) = match name {
            "jupiter_take_profit" => (Some(Trigger::TakeProfit), Some(200.)),
            "jupiter_stop_loss" => (Some(Trigger::StopLoss), Some(50.)),
            "gmtrade_take_profit" => (Some(Trigger::TakeProfit), Some(10.305627)),
            "gmtrade_stop_loss" => (Some(Trigger::StopLoss), Some(5.945554)),
            "gmtrade_limit" => (None, Some(50.)),
            "gmtrade_update" => (None, Some(50.5505)),
            _ => (None, None),
        };
        a
    }

    const EVERY: [&str; 21] = [
        "jupiter_open", "jupiter_open_funded", "gmtrade_open_funded", "gmtrade_limit", "jupiter_close", "gmtrade_close",
        "jupiter_close_part", "gmtrade_close_part", "jupiter_take_profit", "jupiter_stop_loss", "gmtrade_take_profit", "gmtrade_stop_loss", "gmtrade_update",
        "jupiter_cancel", "jupiter_cancel_sol", "gmtrade_cancel", "gmtrade_cancel_sol", "jupiter_deposit",
        "jupiter_withdraw", "gmtrade_deposit", "gmtrade_withdraw",
    ];

    #[test]
    fn the_order_asked_for_is_the_one_shown() {
        for name in EVERY {
            let (read, known) = fixture(name);
            asked(name).check(&read, known).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
    }

    /// `name`'s order against an ask, an order or a fact that `change` made
    /// another: refused, for `words`.
    fn refused(name: &str, words: &str, change: impl FnOnce(&mut PerpAsk, &mut PerpOrder, &mut Known)) {
        let (mut read, mut known) = fixture(name);
        let mut ask = asked(name);
        change(&mut ask, order(&mut read), &mut known);
        let why = ask.check(&read, known).expect_err(name);
        assert!(why.contains(words), "{name}: {why}");
    }

    #[test]
    fn another_operation_market_or_side_is_not_shown() {
        // Every fixture against every other's ask of another operation.
        let all = EVERY.map(|name| (name, asked(name), fixture(name)));
        for (built, own, (order, known)) in &all {
            for (name, ask, _) in &all {
                if (ask.op, ask.trigger) != (own.op, own.trigger) {
                    let why = ask.check(order, *known).expect_err(name);
                    assert!(why.contains("Its operation is"), "{built} for {name}: {why}");
                }
            }
        }
        for name in EVERY {
            // A GMTrade cancel names neither, and is held to its order.
            if name.starts_with("gmtrade_cancel") {
                continue;
            }
            refused(name, "Its market is", |a, _, _| a.market = "AQCGyheWPLeo6Qp9WpYS9m3Qj479t7R636N9ey1rEjEn".into());
            if name != "gmtrade_update" {
                let flip = |s| if s == PerpSide::Long { PerpSide::Short } else { PerpSide::Long };
                refused(name, "Its side is", |a, _, _| a.side = flip(a.side));
            }
        }
        refused("jupiter_open", "says no market", |_, o, _| o.market = None);
        refused("jupiter_stop_loss", "says no direction", |_, o, _| o.trigger_above = None);
        refused("jupiter_stop_loss", "Its operation is a take profit", |_, o, _| o.trigger_above = Some(true));
    }

    #[test]
    fn another_order_or_position_is_not_shown() {
        for name in ["jupiter_cancel", "jupiter_cancel_sol", "gmtrade_cancel", "gmtrade_cancel_sol", "gmtrade_update"] {
            refused(name, "Its order is", |a, _, _| a.order = Some(JUP_SOL.into()));
            refused(name, "Its order is", |a, _, _| a.order = None);
        }
        for name in ["jupiter_close", "gmtrade_close", "jupiter_stop_loss", "gmtrade_take_profit"] {
            refused(name, "Its position is", |a, _, _| a.position = Some(JUP_SOL.into()));
            refused(name, "Its position is", |_, o, _| o.position = None);
        }
    }

    #[test]
    fn another_size_is_not_shown() {
        for name in ["jupiter_open", "jupiter_open_funded", "gmtrade_open_funded", "gmtrade_limit"] {
            refused(name, "Its size is", |a, _, _| a.leverage = Some(2.01));
            refused(name, "Its size is", |a, _, _| a.collateral_usd = Some(9.99));
            refused(name, "nobody asked for", |a, _, _| a.leverage = None);
        }
        // The whole of the position for a part of it.
        refused("jupiter_close", "the whole position, not 25%", |a, _, _| a.close_bps = Some(2_500));
        for name in ["gmtrade_close", "gmtrade_take_profit", "gmtrade_stop_loss"] {
            refused(name, "Its size is", |a, _, _| a.close_bps = Some(2_500));
            refused(name, "Its size is", |_, _, k| k.position.as_mut().unwrap().size_e6 *= 2);
            refused(name, "was not read", |_, _, k| k.position = None);
        }
        refused("gmtrade_update", "changes the size", |_, o, _| o.size_usd_e6 = 1);
        refused("jupiter_withdraw", "Its collateral out is", |a, _, _| a.amount_usd = Some(2.));

        // A part, and its collateral left behind.
        let (mut part, known) = fixture("gmtrade_close");
        order(&mut part).size_usd_e6 = 3_282_316_821 / 4;
        let mut quarter = asked("gmtrade_close");
        quarter.close_bps = Some(2_500);
        quarter.check(&part, known).unwrap();
        order(&mut part).collateral_atoms = 1;
        assert!(quarter.check(&part, known).unwrap_err().contains("takes collateral out"));
    }

    #[test]
    fn a_part_closed_gives_back_its_share_less_its_loss() {
        for name in ["jupiter_close_part", "gmtrade_close_part"] {
            refused(name, "which nobody asked for", |a, _, _| a.return_collateral = false);
            refused(name, "was not read", |_, _, k| k.position = None);
            // A hundredth more or less than the server's, and none.
            for change in [|v: u64| v + v / 100, |v| v - v / 100, |_| 0] {
                refused(name, "Its collateral out is", |_, o, _| {
                    for v in [&mut o.collateral_atoms, &mut o.collateral_usd_e6] {
                        *v = change(*v);
                    }
                });
            }
            // Of a position that had lost nothing, the whole share.
            refused(name, "Its collateral out is", |_, _, k| {
                k.position.as_mut().unwrap().entry = if name == "jupiter_close_part" { 59. } else { 0.82 };
            });
        }
        // Behind it is another coin than what it pays.
        refused("gmtrade_close_part", "Its collateral is SOL, not USDC", |_, _, k| k.position.as_mut().unwrap().mint = USDC.parse().ok());
        refused("gmtrade_close_part", "price is not known", |_, _, k| k.sol_usd = None);
        // All of it closed gives back all of it, unasked.
        refused("gmtrade_close", "which nobody asked for", |a, o, _| (a.return_collateral, o.collateral_atoms) = (true, 1));

        // At its trigger, 1,000 dollars opened at 62.5 have lost 200 of the
        // 300 behind them at 50, and nothing at 200.
        for (name, share) in [("jupiter_stop_loss", 40_000_000), ("jupiter_take_profit", 120_000_000)] {
            let (mut read, mut known) = fixture(name);
            known.position = Some(Held { size_e6: 1_000_000_000, entry: 62.5, collateral: 300_000_000, mint: None });
            let part = PerpAsk { close_bps: Some(4_000), return_collateral: true, ..asked(name) };
            for (out, ok) in [(share, true), (share + 10, false), (share - 10, false)] {
                let o = order(&mut read);
                (o.entire, o.size_usd_e6, o.collateral_usd_e6) = (false, 400_000_000, out);
                assert_eq!(part.check(&read, known).is_ok(), ok, "{name}: {out}");
            }
        }
    }

    /// The most and the least atoms of a coin at `price` that are within a
    /// factor of two of `usd`, less one and plus one.
    fn limits(usd: f64, price: f64, decimals: i32) -> [(u64, bool); 4] {
        let atoms = |usd: f64| (usd / price * 10f64.powi(decimals)).round() as u64;
        let (least, most) = (atoms(usd / 2.), atoms(usd * 2.));
        [(most - 1, true), (most + 1, false), (least + 1, true), (least - 1, false)]
    }

    #[test]
    fn the_collateral_is_worth_the_dollars_asked() {
        for name in ["jupiter_open", "jupiter_open_funded", "gmtrade_open_funded", "gmtrade_limit", "jupiter_deposit", "gmtrade_deposit", "gmtrade_withdraw"] {
            let (mut read, mut known) = fixture(name);
            known.sol_usd = Some(50.);
            let ask = asked(name);
            let usd = ask.collateral_usd.or(ask.amount_usd).unwrap();
            let mint = order(&mut read).mint.clone().unwrap();
            let (price, decimals) = if mint == USDC { (1., 6) } else { (50., 9) };
            for (atoms, ok) in limits(usd, price, decimals) {
                order(&mut read).collateral_atoms = atoms;
                // Paid with SOL worth as much.
                read.spend_max = (atoms as f64 / 10f64.powi(decimals) * price / 50. * 1e9).round() as u64;
                let said = ask.check(&read, known);
                assert_eq!(said.is_ok(), ok, "{name}: {atoms} {said:?}");
                assert!(ok || said.unwrap_err().contains("Its collateral"), "{name}");
            }
        }
        refused("gmtrade_withdraw", "was not read", |_, _, k| k.position = None);
        refused("gmtrade_withdraw", "Its collateral is", |_, _, k| k.position.as_mut().unwrap().mint = WBTC.parse().ok());
        refused("gmtrade_limit", "price is not known", |_, _, k| k.sol_usd = None);
    }

    #[test]
    fn a_part_refused_over_a_price_says_what_needs_none() {
        let told = |name: &str, change: fn(&mut Known)| {
            let ((mut read, mut known), ask) = (fixture(name), asked(name));
            change(&mut known);
            let why = ask.check(&read, known).expect_err(name);
            ask.told(order(&mut read), why)
        };
        // SOL behind XRP's position, at a price of hours ago.
        let old = told("gmtrade_close_part", |k| k.sol_usd = Some(50.));
        assert!(old.ends_with("The price of SOL here may be old: try again, or close the whole position, which needs no price"), "{old}");
        let none = told("gmtrade_close_part", |k| k.sol_usd = None);
        assert!(none.ends_with("Try again, or close the whole position, which needs no price"), "{none}");
        // What a price has no part in.
        for (name, change) in [
            ("gmtrade_close_part", (|k| k.position = None) as fn(&mut Known)),
            ("jupiter_close_part", |k| k.position.as_mut().unwrap().entry = 59.),
            ("gmtrade_limit", |k| k.sol_usd = None),
        ] {
            let why = told(name, change);
            assert!(!why.contains("the whole position"), "{name}: {why}");
        }

        // And the whole needs none, nor waits for one.
        let (mut read, known) = fixture("gmtrade_close");
        asked("gmtrade_close").check(&read, Known { sol_usd: None, ..known }).unwrap();
        for name in EVERY {
            let (mut read, _) = fixture(name);
            let needs = ["_open", "_limit", "_deposit"].iter().any(|n| name.contains(n)) || ["gmtrade_withdraw", "gmtrade_close_part"].contains(&name);
            assert_eq!(asked(name).needs_price(order(&mut read)), needs, "{name}");
        }
        // A part that gives nothing back had a loss to count all the same.
        let ask = PerpAsk { return_collateral: true, close_bps: Some(2_500), ..asked("gmtrade_close") };
        assert!(order(&mut read).collateral_atoms == 0 && ask.needs_price(order(&mut read)));
    }

    #[test]
    fn a_part_that_leaves_less_than_a_dollar_closes_it_all() {
        for name in EVERY {
            let (mut read, known) = fixture(name);
            let ask = asked(name);
            let closes = match ask.op {
                PerpOp::Close | PerpOp::Tpsl if name.ends_with("_part") => Some(Closes::Part),
                PerpOp::Close | PerpOp::Tpsl => Some(Closes::Whole),
                _ => None,
            };
            assert_eq!(ask.closes(order(&mut read), known), closes, "{name}");
        }

        // Half of a short of $1,000 that SOL is behind, at $50 a coin.
        let (mut read, mut known) = fixture("gmtrade_close_part");
        let ask = asked("gmtrade_close_part");
        let o = order(&mut read);
        (o.price_limit_e12, known.sol_usd) = (Some(1_010_000_000_000), Some(50.));
        let mut left = |entry: f64, coins: f64| {
            let collateral = (coins * 1e9).round() as u64;
            known.position = Some(Held { size_e6: 1_000_000_000, entry, collateral, mint: Some(WSOL) });
            // Its share, less its loss.
            let lost = 1_000. * (1. - entry).max(0.) / entry;
            o.collateral_atoms = ((coins - lost / 50.) * 1e9 / 2.).round() as u64;
            ask.closes(o, known)
        };
        // Neither won nor lost: half of $2 stays.
        assert_eq!(left(1., 0.0401), Some(Closes::Part));
        assert_eq!(left(1., 0.0399), Some(Closes::WholeInstead));
        // Lost $250: half of what is over it.
        assert_eq!(left(0.8, 5.0401), Some(Closes::Part));
        assert_eq!(left(0.8, 5.0399), Some(Closes::WholeInstead));
        // Won $200: half of that stays in it.
        assert_eq!(left(1.25, 0.001), Some(Closes::Part));

        // Jupiter closes the part it is asked for.
        let (mut read, mut known) = fixture("jupiter_close_part");
        known.position.as_mut().unwrap().collateral = 1;
        assert_eq!(asked("jupiter_close_part").closes(order(&mut read), known), Some(Closes::Part));
    }

    #[test]
    fn what_pays_is_the_coin_and_the_dollars_asked() {
        for name in ["jupiter_open", "jupiter_open_funded", "gmtrade_open_funded", "gmtrade_limit", "jupiter_deposit", "gmtrade_deposit"] {
            let (mut read, mut known) = fixture(name);
            known.sol_usd = Some(50.);
            let ask = asked(name);
            let usd = ask.collateral_usd.or(ask.amount_usd).unwrap();
            let usdc = order(&mut read).mint.as_deref() == Some(USDC);
            // Collateral worth `part` of the dollars asked, and what may be
            // paid for it: a hundredth of slippage and a quarter over it.
            for part in [0.6, 1., 1.5] {
                order(&mut read).collateral_atoms = (usd * part * if usdc { 1e6 } else { 1e9 / 50. }).round() as u64;
                let sol = |usd: f64| (usd / 50. * 1e9).round() as u64;
                let [(_, _), (over, _), (least, _), (under, _)] = limits(usd, 50., 9);
                let most = sol(usd * part * 1.01 * 1.25);
                let told = [(under, Some("Its payment")), (least, None), (most.min(over - 2) - 10, None), (over, Some("Its payment"))];
                let apart = (most < over).then_some((most + 10, Some("pays up to")));
                for (atoms, why) in told.into_iter().chain(apart) {
                    read.spend_max = atoms;
                    let said = ask.check(&read, known);
                    match why {
                        None => said.unwrap_or_else(|e| panic!("{name}: {atoms} {e}")),
                        Some(why) => assert!(said.unwrap_err().contains(why), "{name}: {atoms}"),
                    }
                }
            }
            refused(name, "Its payment is in SOL, not USDC", |a, _, _| a.funding_mint = Some(USDC.into()));
        }
        // Paid with the collateral itself: no swap from another coin.
        refused("jupiter_open_funded", "Its payment is in SOL, not USDC", |a, _, _| a.funding_mint = None);
        let (read, known) = fixture("jupiter_open");
        PerpAsk { funding_mint: None, ..asked("jupiter_open") }.check(&read, known).unwrap();
    }

    #[test]
    fn a_coin_is_priced_by_what_the_app_has() {
        let (mut read, _) = fixture("jupiter_open");
        let ask = PerpAsk { seen_price: Some(100_000.), ..asked("jupiter_open") };
        let sol = WSOL.to_string();
        let o = order(&mut read);
        assert_eq!(ask.coin_usd(o, Some(&sol), Some(60.)), Some(60.));
        assert_eq!(ask.coin_usd(o, Some(&sol), None), Some(100_000.), "SOL's own market, on screen");
        assert_eq!(ask.coin_usd(o, Some(WBTC), Some(60.)), None);
        for name in ["BTC-PERP", "BTC-PERP · WBTC-USDC"] {
            o.market.as_mut().unwrap().name = name.into();
            assert_eq!(ask.coin_usd(o, Some(WBTC), Some(60.)), Some(100_000.));
            assert_eq!(ask.coin_usd(o, Some(&sol), None), None);
            assert_eq!(ask.coin_usd(o, Some(USDC), None), Some(1.));
        }
        assert_eq!(ask.coin_usd(o, Some(JUP_SOL), Some(60.)), None, "no coin");
    }

    #[test]
    fn another_price_is_not_shown() {
        for name in ["jupiter_take_profit", "jupiter_stop_loss", "gmtrade_take_profit", "gmtrade_stop_loss", "gmtrade_limit", "gmtrade_update"] {
            refused(name, "Its trigger price is", |a, _, _| a.trigger_price = a.trigger_price.map(|p| p + 0.000001));
            refused(name, "Its trigger price is", |_, o, _| o.trigger_price_e12 = o.trigger_price_e12.map(|p| p * 10));
            refused(name, "Its trigger price is", |_, o, _| o.trigger_price_e12 = None);
        }
        refused("jupiter_open", "Its trigger price is", |_, o, _| o.trigger_price_e12 = Some(1));

        // A limit past the slippage asked, short of the price, or none.
        for name in ["jupiter_open", "jupiter_open_funded", "gmtrade_open_funded", "gmtrade_limit"] {
            refused(name, "Its price limit is", |a, _, _| a.slippage_bps = 50);
            let long = asked(name).side == PerpSide::Long;
            refused(name, "Its price limit is", |_, o, _| {
                o.price_limit_e12 = o.price_limit_e12.map(|l| if long { l * 98 / 100 } else { l * 102 / 100 });
            });
            refused(name, "has no price limit", |_, o, _| o.price_limit_e12 = None);
        }
        // A stop loss is without one, or fills at its price.
        refused("gmtrade_stop_loss", "Its price limit is", |_, o, _| o.price_limit_e12 = Some(5_945_554_000_000 * 2));
        let (mut o, known) = fixture("gmtrade_stop_loss");
        order(&mut o).price_limit_e12 = Some(5_945_554_000_000 * 995 / 1000);
        asked("gmtrade_stop_loss").check(&o, known).unwrap();

        // A close's is near the price on screen, when there is one.
        for name in ["jupiter_close", "gmtrade_close"] {
            refused(name, "has no price limit", |_, o, _| o.price_limit_e12 = Some(0));
            refused(name, "has no price limit", |_, o, _| o.price_limit_e12 = None);
            refused(name, "near", |_, o, _| o.price_limit_e12 = o.price_limit_e12.map(|l| l / 10));
            refused(name, "near", |_, o, _| o.price_limit_e12 = o.price_limit_e12.map(|l| l * 10));
            let (o, known) = fixture(name);
            PerpAsk { seen_price: None, ..asked(name) }.check(&o, known).unwrap();
        }
        // The mark an open says it was sized on is the one on screen, or so.
        refused("jupiter_open", "near", |a, _, _| a.seen_price = Some(6.17));
    }

    #[test]
    fn a_position_is_read_from_its_account() {
        let wallet = Address::new_from_array([7; 32]);
        let account = |owner: Address, len: usize, fields: &[(usize, &[u8])]| {
            let mut data = vec![0; len];
            data[..8].copy_from_slice(&[0xaa, 0xbc, 0x8f, 0xe4, 0x7a, 0x40, 0xf7, 0xd0]);
            for (at, field) in fields {
                data[*at..at + field.len()].copy_from_slice(field);
            }
            dad_venue::Account { data: data.into(), owner, lamports: 1 }
        };
        let (price, size, collateral) = (63_790_262u64.to_le_bytes(), 250_341_870u64.to_le_bytes(), 40_000_000u64.to_le_bytes());
        let jup = account(JUPITER_PERPS, 216, &[(8, wallet.as_ref()), (153, &price), (161, &size), (169, &collateral)]);
        let read = Held { size_e6: 250_341_870, entry: 63.790262, collateral: 40_000_000, mint: None };
        assert_eq!(held(&wallet, &jup), Some(read));

        // 1,000 dollars on 12.5 SOL.
        let (market, mint): (Address, Address) = (GM_SOL.parse().unwrap(), USDC.parse().unwrap());
        let (tokens, collateral, size) = (12_500_000_000u128.to_le_bytes(), 300_000_000u128.to_le_bytes(), (1_000 * 10u128.pow(20)).to_le_bytes());
        let of = |market: &Address| {
            let fields: [(usize, &[u8]); 6] =
                [(56, wallet.as_ref()), (88, market.as_ref()), (120, mint.as_ref()), (184, &tokens), (200, &collateral), (216, &size)];
            account(GMTRADE_STORE, 680, &fields)
        };
        let read = Held { size_e6: 1_000_000_000, entry: 80., collateral: 300_000_000, mint: Some(mint) };
        assert_eq!(held(&wallet, &of(&market)), Some(read));

        // On no market of GMTrade's, another wallet's, another program's, too
        // short.
        assert_eq!(held(&wallet, &of(&mint)), None);
        assert_eq!(held(&Address::default(), &jup), None);
        assert_eq!(held(&wallet, &dad_venue::Account { owner: wallet, ..jup.clone() }), None);
        assert_eq!(held(&wallet, &dad_venue::Account { data: jup.data[..160].to_vec().into(), ..jup }), None);
    }
}
