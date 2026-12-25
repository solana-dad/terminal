//! **Perp orders**: `buildPerp` builds them on the server, one unsigned
//! transaction per wallet (the server signs nothing and holds no key); the
//! device reads each one itself ([`dad_vault::perp`]) and signs on approval,
//! as it does a swap; the engine sends them and follows each to its landing.
//! Before the device is asked, its reading is held to the ask
//! ([`PerpAsk::check`]): an order on another market, side, position or order,
//! of another size or at another price, is told and never shown for approval.
//!
//! What lands is an order, not a fill: a Jupiter request or a GMTrade order
//! that a keeper executes after it lands, at the venue's oracle, within the
//! order's band. Its fill comes on the market's tape
//! (`perpFillSubscribe`), as everybody's do.

use serde::Deserialize;
use serde_json::{json, Map, Value};

use dad_vault::perp::{GMTRADE_STORE, JUPITER_PERPS};
use dad_vault::{PerpAction, PerpOrder, PerpVenue};
use dad_venue::Address;
use tokio::sync::watch;

use crate::engine::Progress;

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
    /// The size of the position it closes, USD with six decimals, as the
    /// position's account holds it.
    pub position_e6: Option<u64>,
    /// The mark an open says it was sized on.
    pub mark: Option<f64>,
}

impl PerpAsk {
    /// Whether `o`, the order the device read in the bytes, is this one: `Err`
    /// says what is not. What the bytes do not say is not held to anything: a
    /// GMTrade cancel names its order alone, and a deposit's or a withdrawal's
    /// atoms are the review's to show.
    pub fn check(&self, o: &PerpOrder, known: Known) -> Result<(), String> {
        let not = |what: &str, read: &str, asked: &str| {
            Err(format!("Not signed: the order built is not the one asked for. Its {what} is {read}, not {asked}"))
        };
        let refuse = |why: &str| Err(format!("Not signed: the order built {why}"));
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

        // The size: what an opening's collateral and leverage make, or the
        // part of the position a close takes, as the chain holds it.
        let size = |e6: u64| format!("${}", usd(e6 as f64 / 1e6));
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
                let bps = self.close_bps.unwrap_or(10_000).min(10_000);
                if o.entire && bps < 10_000 {
                    return not("size", "the whole position", &format!("{}% of it", decimal(f64::from(bps) / 100., 2)));
                }
                if !o.entire {
                    let Some(held) = known.position_e6 else {
                        return refuse("closes a size that could not be checked: its position was not read. Try again");
                    };
                    let want = (u128::from(held) * u128::from(bps) / 10_000) as u64;
                    if o.size_usd_e6.abs_diff(want) > 1 {
                        return not("size", &size(o.size_usd_e6), &size(want));
                    }
                }
                if bps < 10_000 && (o.collateral_atoms > 0 || o.collateral_usd_e6 > 0) {
                    return refuse("takes collateral out with a part of the position");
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
        Ok(())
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

/// The size of the position `account` holds for `wallet`, USD with six
/// decimals: Jupiter's `Position.sizeUsd`, GMTrade's `size_in_usd`.
pub(crate) fn position_e6(wallet: &Address, account: &dad_venue::Account) -> Option<u64> {
    /// Anchor's `sha256("account:Position")[..8]`: both programs' name.
    const POSITION: [u8; 8] = [0xaa, 0xbc, 0x8f, 0xe4, 0x7a, 0x40, 0xf7, 0xd0];
    let d = &account.data;
    let owner = |at: usize| d.get(at..at + 32) == Some(wallet.as_ref());
    if !d.starts_with(&POSITION) {
        return None;
    }
    if account.owner == JUPITER_PERPS && owner(8) {
        Some(u64::from_le_bytes(d.get(161..169)?.try_into().ok()?))
    } else if account.owner == GMTRADE_STORE && owner(56) {
        u64::try_from(u128::from_le_bytes(d.get(216..232)?.try_into().ok()?) / 100_000_000_000_000).ok()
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

/// A perp order on its way: what the window keeps of its build.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Placed {
    pub accounts: PerpAccounts,
    pub quote: Option<PerpQuote>,
    pub venue_form: Option<String>,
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

        let mut t = PerpAsk::new("M", PerpOp::Tpsl, PerpSide::Short, 50);
        t.trigger = Some(Trigger::StopLoss);
        t.trigger_price = Some(123.456789123);
        t.close_bps = Some(20_000);
        t.position = Some("9kLu".into());
        let p = t.params(&Address::default(), 0);
        assert_eq!((p["trigger"].as_str(), p["triggerPrice"].as_str()), (Some("sl"), Some("123.456789")));
        assert_eq!(p["closeBps"], 10_000);
        assert_eq!(p["position"], "9kLu");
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
    /// The size of the LINK position the fixtures close.
    const HELD: Known = Known { position_e6: Some(3_282_316_821), mark: None };

    /// A build of the vault's fixtures: its order, as the vault reads it, and
    /// what its answer says it was sized on.
    fn fixture(name: &str) -> (PerpOrder, Known) {
        let all: Vec<Value> = serde_json::from_str(include_str!("../../vault/tests/fixtures/perp_builds.json")).unwrap();
        let b = all.iter().find(|b| b["name"] == name).unwrap();
        let wallet = dad_vault::keys::decode_address(b["wallet"].as_str().unwrap()).unwrap();
        let wire = base64::engine::general_purpose::STANDARD.decode(b["transaction"].as_str().unwrap()).unwrap();
        let order = dad_vault::sign::inspect(&wallet, &wire, &dad_vault::Policy::default()).unwrap().perp.unwrap();
        (order, Known { mark: b["quote"]["mark"]["priceUsd"].as_f64(), ..HELD })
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
        let (order, _) = fixture(name);
        match op {
            Open | Limit => {
                a.collateral_usd = Some(if name == "jupiter_open_funded" { 20. } else { 10. });
                a.leverage = Some(2.);
            }
            Close | Tpsl => {
                a.close_bps = Some(10_000);
                a.position = order.position;
            }
            Update | Cancel => a.order = Some(order.order),
            Deposit | Withdraw => a.amount_usd = Some(if name == "jupiter_withdraw" { 1. } else { 3. }),
        }
        a.seen_price = matches!(op, Open | Close).then_some(if market == GM_LINK { 7.9 } else { 61.7 });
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

    const EVERY: [&str; 19] = [
        "jupiter_open", "jupiter_open_funded", "gmtrade_open_funded", "gmtrade_limit", "jupiter_close", "gmtrade_close",
        "jupiter_take_profit", "jupiter_stop_loss", "gmtrade_take_profit", "gmtrade_stop_loss", "gmtrade_update",
        "jupiter_cancel", "jupiter_cancel_sol", "gmtrade_cancel", "gmtrade_cancel_sol", "jupiter_deposit",
        "jupiter_withdraw", "gmtrade_deposit", "gmtrade_withdraw",
    ];

    #[test]
    fn the_order_asked_for_is_the_one_shown() {
        for name in EVERY {
            let (order, known) = fixture(name);
            asked(name).check(&order, known).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
    }

    /// `name`'s order against an ask, an order or a fact that `change` made
    /// another: refused, for `words`.
    fn refused(name: &str, words: &str, change: impl FnOnce(&mut PerpAsk, &mut PerpOrder, &mut Known)) {
        let (mut order, mut known) = fixture(name);
        let mut ask = asked(name);
        change(&mut ask, &mut order, &mut known);
        let why = ask.check(&order, known).expect_err(name);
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
            refused(name, "Its size is", |_, _, k| k.position_e6 = Some(3_282_316_821 * 2));
            refused(name, "was not read", |_, _, k| k.position_e6 = None);
        }
        refused("gmtrade_update", "changes the size", |_, o, _| o.size_usd_e6 = 1);
        refused("jupiter_withdraw", "Its collateral out is", |a, _, _| a.amount_usd = Some(2.));

        // A part, and its collateral left behind.
        let (mut part, known) = fixture("gmtrade_close");
        part.size_usd_e6 = 3_282_316_821 / 4;
        let mut quarter = asked("gmtrade_close");
        quarter.close_bps = Some(2_500);
        quarter.check(&part, known).unwrap();
        part.collateral_atoms = 1;
        assert!(quarter.check(&part, known).unwrap_err().contains("takes collateral out"));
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
        o.price_limit_e12 = Some(5_945_554_000_000 * 995 / 1000);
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
    fn a_positions_size_is_its_accounts() {
        let wallet = Address::new_from_array([7; 32]);
        let account = |owner: Address, len: usize, owner_at: usize, size_at: usize, size: &[u8]| {
            let mut data = vec![0; len];
            data[..8].copy_from_slice(&[0xaa, 0xbc, 0x8f, 0xe4, 0x7a, 0x40, 0xf7, 0xd0]);
            data[owner_at..owner_at + 32].copy_from_slice(wallet.as_ref());
            data[size_at..size_at + size.len()].copy_from_slice(size);
            dad_venue::Account { data: data.into(), owner, lamports: 1 }
        };
        let jup = account(JUPITER_PERPS, 216, 8, 161, &250_341_870u64.to_le_bytes());
        let gm = account(GMTRADE_STORE, 680, 56, 216, &73_260_471_800_000_000_000_000u128.to_le_bytes());
        assert_eq!(position_e6(&wallet, &jup), Some(250_341_870));
        assert_eq!(position_e6(&wallet, &gm), Some(732_604_718));
        // Another wallet's, another program's, too short.
        assert_eq!(position_e6(&Address::default(), &jup), None);
        assert_eq!(position_e6(&wallet, &dad_venue::Account { owner: wallet, ..jup.clone() }), None);
        assert_eq!(position_e6(&wallet, &dad_venue::Account { data: jup.data[..160].to_vec().into(), ..jup }), None);
    }
}
