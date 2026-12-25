//! **Perp orders**: `buildPerp` builds them on the server, one unsigned
//! transaction per wallet (the server signs nothing and holds no key); the
//! device reads each one itself ([`dad_vault::perp`]) and signs on approval,
//! as it does a swap; the engine sends them and follows each to its landing.
//!
//! What lands is an order, not a fill: a Jupiter request or a GMTrade order
//! that a keeper executes after it lands, at the venue's oracle, within the
//! order's band. Its fill comes on the market's tape
//! (`perpFillSubscribe`), as everybody's do.

use serde::Deserialize;
use serde_json::{json, Map, Value};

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
    /// A resting order's new trigger or size.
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
}
