//! **The Tracker's state**: what the wallets it follows did, heard on their
//! tape (`signerSubscribe`, every event that names one of them as signer)
//! or asked of DAD for the time nobody listened (`engine/src/catchup.rs`).
//!
//! A wallet is *covered* while its tape has been held on a live socket since
//! its last catch-up answered: its `seen_ms` then follows the clock, a
//! minute behind. Anything else (the app closed, the socket down, the tape
//! refused, the wallet muted) leaves `seen_ms` where it was, and the next
//! catch-up asks from there. An action heard twice, live and from DAD, is
//! kept once: by its signature, its kind and its market.
//!
//! The feed and each wallet's `seen_ms` are kept in `tracker.json` beside
//! `desktop.json`, written at most every [`SAVE_EVERY`]; the wallets
//! themselves and what is told of them are the prefs' (`Tracked`).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use dad_desktop_engine::api::{TapeEvent, Trade};
use dad_desktop_engine::catchup::Created;
use dad_desktop_engine::{watch, CatchUp, Missed, Since};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::prefs::Tracked;

/// Actions kept on screen.
const FEED: usize = 500;
/// Actions kept in `tracker.json`.
const KEPT: usize = 200;
/// How far behind the clock a covered wallet's `seen_ms` stays: the
/// history's own lag, and the clocks'.
pub const MARGIN_MS: i64 = 60_000;
/// How long a tape is held before its catch-up is asked: the subscription
/// is on the socket by then, so nothing falls between the two.
pub const SETTLE: Duration = Duration::from_secs(3);
/// A catch-up that failed is asked again after this long, or at "Retry".
pub const RETRY: Duration = Duration::from_secs(60);
/// `tracker.json` is written at most this often.
const SAVE_EVERY: Duration = Duration::from_secs(10);
/// Alerts (toasts, notifications) within [`ALERT_WINDOW`], at most: past
/// them the actions are told as one "and N more".
const ALERTS: usize = 3;
const ALERT_WINDOW: Duration = Duration::from_secs(5);

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// What a wallet did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum What {
    /// A swap, by the mint it bought or sold.
    Trade { mint: String, buy: bool, sol: f64, tokens: f64, venue: String },
    /// A perp fill; `market` is the id its event or row carries.
    Perp {
        market: String,
        long: bool,
        action: Option<String>,
        pnl_usd: Option<f64>,
        venue: String,
    },
    Liquidation { market: String, venue: String },
    Deploy { mint: String, name: String, symbol: String, platform: String },
}

impl What {
    pub fn kind(&self) -> &'static str {
        match self {
            What::Trade { .. } => "trade",
            What::Perp { .. } => "perp",
            What::Liquidation { .. } => "liquidation",
            What::Deploy { .. } => "deploy",
        }
    }

    /// The token's mint or the perp's market.
    pub fn market(&self) -> &str {
        match self {
            What::Trade { mint, .. } | What::Deploy { mint, .. } => mint,
            What::Perp { market, .. } | What::Liquidation { market, .. } => market,
        }
    }

    /// Up (a buy, a long, a launch) or down.
    pub fn up(&self) -> bool {
        match self {
            What::Trade { buy, .. } => *buy,
            What::Perp { long, .. } => *long,
            What::Liquidation { .. } => false,
            What::Deploy { .. } => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Activity {
    pub wallet: String,
    pub signature: String,
    /// Unix milliseconds.
    pub time: i64,
    /// What it was worth, when the event says it.
    pub usd: Option<f64>,
    pub what: What,
    /// Asked of DAD after the fact: it happened while nobody listened.
    #[serde(default)]
    pub missed: bool,
}

impl Activity {
    fn key(&self) -> (String, &'static str, String) {
        (self.signature.clone(), self.what.kind(), self.what.market().to_string())
    }

    /// From a live event of a wallet's tape, its signer one of `wallets`.
    pub fn from_event(e: &TapeEvent, wallets: &[String]) -> Option<Activity> {
        let wallet = signer_of(&e.data, wallets)?;
        let num = |k: &str| e.data.get(k).and_then(Value::as_f64);
        let (what, usd) = match e.kind.as_str() {
            "trade" => {
                let t = e.trade();
                let s = t.spot.clone().unwrap_or_default();
                let what = What::Trade {
                    mint: t.market.clone(),
                    buy: t.is_buy(),
                    sol: s.sol,
                    tokens: s.tokens,
                    venue: t.venue.clone(),
                };
                (what, Some(t.value_usd))
            }
            "perp_fill" => {
                let t = e.perp_trade();
                let what = What::Perp {
                    market: t.market.clone(),
                    long: t.is_buy(),
                    action: t.perp.as_ref().and_then(|p| p.action.clone()),
                    pnl_usd: num("realized_pnl_e6").map(|p| p / 1e6),
                    venue: t.venue.clone(),
                };
                (what, Some(t.value_usd))
            }
            "perp_liquidation" => {
                let t = e.perp_trade();
                (What::Liquidation { market: t.market.clone(), venue: t.venue.clone() }, Some(t.value_usd))
            }
            "deploy" => {
                let r = e.deploy_row();
                let d = r.deploy().cloned().unwrap_or_default();
                let what = What::Deploy { mint: r.id, name: d.name, symbol: d.symbol, platform: d.platform };
                (what, None)
            }
            _ => return None,
        };
        if what.market().is_empty() {
            return None;
        }
        Some(Activity {
            wallet,
            signature: e.signature.clone(),
            time: e.time,
            usd: usd.filter(|u| *u > 0.),
            what,
            missed: false,
        })
    }

    /// A row of `getTrades` asked for `wallet`.
    pub fn from_trade(wallet: &str, t: &Trade) -> Option<Activity> {
        let what = match (&t.spot, &t.perp) {
            (Some(s), _) => What::Trade {
                mint: t.market.clone(),
                buy: t.is_buy(),
                sol: s.sol,
                tokens: s.tokens,
                venue: t.venue.clone(),
            },
            (None, Some(p)) if p.action.as_deref().is_some_and(|a| a.starts_with("liquidat")) => {
                What::Liquidation { market: t.market.clone(), venue: t.venue.clone() }
            }
            (None, Some(p)) => What::Perp {
                market: t.market.clone(),
                long: t.is_buy(),
                action: p.action.clone(),
                pnl_usd: None,
                venue: t.venue.clone(),
            },
            (None, None) => return None,
        };
        if what.market().is_empty() {
            return None;
        }
        Some(Activity {
            wallet: wallet.to_string(),
            signature: t.signature.clone(),
            time: t.time,
            usd: Some(t.value_usd).filter(|u| *u > 0.),
            what,
            missed: true,
        })
    }

    /// A launch of `getWallet`'s `created`, of `wallet`.
    pub fn from_launch(wallet: &str, c: &Created) -> Option<Activity> {
        let d = c.token.deploy.clone().unwrap_or_default();
        (!c.mint.is_empty()).then(|| Activity {
            wallet: wallet.to_string(),
            signature: String::new(),
            time: c.time(),
            usd: None,
            what: What::Deploy { mint: c.mint.clone(), name: d.name, symbol: d.symbol, platform: d.platform },
            missed: true,
        })
    }
}

/// Which of `wallets` an event's data names as its signer. A perp event may
/// name it by another word; a tape of one wallet is that wallet's.
fn signer_of(data: &Value, wallets: &[String]) -> Option<String> {
    let named = ["signer", "owner", "trader", "wallet", "user"]
        .iter()
        .filter_map(|k| data.get(*k).and_then(Value::as_str))
        .find(|s| wallets.iter().any(|w| w == s));
    match named {
        Some(s) => Some(s.to_string()),
        None if wallets.len() == 1 => Some(wallets[0].clone()),
        None => None,
    }
}

/// The signatures a `retract` takes back.
fn retracted(e: &TapeEvent) -> Vec<String> {
    e.data
        .get("signatures")
        .and_then(Value::as_array)
        .map(|l| l.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default()
}

/// Whether what `t` tells is told of `a`.
pub fn wanted(a: &Activity, t: &Tracked) -> bool {
    if t.muted {
        return false;
    }
    let chip = match a.what {
        What::Trade { .. } => t.trades,
        What::Perp { .. } | What::Liquidation { .. } => t.perps,
        What::Deploy { .. } => t.deploys,
    };
    chip && (t.min_usd <= 0. || a.what.kind() == "deploy" || a.usd.is_none_or(|u| u >= t.min_usd))
}

/// Whether `t` is heard at all: not muted, something of it told.
pub fn active(t: &Tracked) -> bool {
    !t.muted && (t.trades || t.perps || t.deploys)
}

/// What the alerts say of a batch of actions.
#[derive(Debug, Clone, PartialEq)]
pub enum Alert {
    One(Activity),
    /// Actions past the alerts' pace, told together.
    More(usize),
}

/// The last catch-up, as the page tells it.
#[derive(Debug, Clone, Default)]
pub enum Catching {
    #[default]
    Idle,
    Running,
    /// Its found actions, the wallets they came from, those whose actions
    /// DAD could not all give back, and those it could not ask, why.
    Done {
        found: usize,
        wallets: usize,
        truncated: Vec<String>,
        failed: Vec<(String, String)>,
    },
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Stored {
    seen: BTreeMap<String, i64>,
    feed: Vec<Activity>,
}

fn store_path() -> PathBuf {
    dad_desktop_engine::settings_path().with_file_name("tracker.json")
}

pub struct Tracker {
    /// Newest first.
    pub feed: VecDeque<Activity>,
    pub unread: usize,
    /// The last instant each wallet's events were all heard.
    pub seen: HashMap<String, i64>,
    covered: HashSet<String>,
    keys: HashSet<(String, &'static str, String)>,
    /// The tape read, the number of its last event, and since when.
    pub tape: Option<(Vec<String>, u64, Instant)>,
    /// A catch-up on its way: what it asked, and when.
    running: Option<(watch::Receiver<CatchUp>, Vec<Since>, i64)>,
    pub catching: Catching,
    /// When a wallet's catch-up last failed.
    failed_at: HashMap<String, Instant>,
    alerts: VecDeque<Instant>,
    dirty: bool,
    saved: Instant,
    path: Option<PathBuf>,
}

impl Default for Tracker {
    fn default() -> Self {
        Tracker {
            feed: VecDeque::new(),
            unread: 0,
            seen: HashMap::new(),
            covered: HashSet::new(),
            keys: HashSet::new(),
            tape: None,
            running: None,
            catching: Catching::Idle,
            failed_at: HashMap::new(),
            alerts: VecDeque::new(),
            dirty: false,
            saved: Instant::now(),
            path: None,
        }
    }
}

impl Tracker {
    /// What `tracker.json` keeps, or nothing yet.
    pub fn load() -> Tracker {
        let path = store_path();
        let mut t = Tracker::from_stored(dad_desktop_engine::dad_vault::read_private(&path));
        t.path = Some(path);
        t
    }

    fn from_stored(s: Stored) -> Tracker {
        let mut t = Tracker {
            seen: s.seen.into_iter().collect(),
            ..Tracker::default()
        };
        for a in s.feed.into_iter().take(FEED) {
            t.keys.insert(a.key());
            t.feed.push_back(a);
        }
        t
    }

    fn stored(&self) -> Stored {
        Stored {
            seen: self.seen.iter().map(|(k, v)| (k.clone(), *v)).collect(),
            feed: self.feed.iter().take(KEPT).cloned().collect(),
        }
    }

    /// Written now, through a file beside it.
    pub fn save(&mut self) {
        self.dirty = false;
        self.saved = Instant::now();
        let Some(path) = &self.path else { return };
        let Ok(json) = serde_json::to_vec(&self.stored()) else { return };
        let _ = dad_desktop_engine::dad_vault::write_private(path, &json);
    }

    /// Written if something changed and the last write is old enough.
    pub fn save_soon(&mut self) {
        if self.dirty && self.saved.elapsed() >= SAVE_EVERY {
            self.save();
        }
    }

    /// A wallet added: what it does from now on is heard, nothing before.
    pub fn added(&mut self, wallet: &str) {
        self.seen.insert(wallet.to_string(), now_ms());
        self.failed_at.remove(wallet);
        self.dirty = true;
    }

    /// A wallet removed: its state goes, its actions in the feed stay.
    pub fn removed(&mut self, wallet: &str) {
        self.seen.remove(wallet);
        self.covered.remove(wallet);
        self.failed_at.remove(wallet);
        self.dirty = true;
    }

    /// Put `a` in the feed unless it is there already: whether it was new.
    fn insert(&mut self, a: Activity) -> bool {
        if !self.keys.insert(a.key()) {
            return false;
        }
        let at = self.feed.iter().position(|x| x.time <= a.time).unwrap_or(self.feed.len());
        self.feed.insert(at, a);
        if self.feed.len() > FEED {
            if let Some(old) = self.feed.pop_back() {
                self.keys.remove(&old.key());
            }
        }
        self.dirty = true;
        true
    }

    /// Take back what a retract names.
    fn retract(&mut self, signatures: &[String]) -> bool {
        let before = self.feed.len();
        self.feed.retain(|a| !signatures.contains(&a.signature));
        self.keys.retain(|(s, _, _)| !signatures.contains(s));
        let gone = before - self.feed.len();
        self.unread = self.unread.saturating_sub(gone);
        gone > 0
    }

    /// Live events of the wallets' tape: the actions new to the feed, those
    /// `tracked` tells, in the order they came. `on_page`: read as they
    /// come, none unread.
    pub fn hear(&mut self, events: &[impl AsRef<TapeEvent>], tracked: &[Tracked], on_page: bool) -> (Vec<Activity>, bool) {
        let wallets: Vec<String> = tracked.iter().filter(|t| active(t)).map(|t| t.address.clone()).collect();
        let mut new = Vec::new();
        let mut changed = false;
        for e in events {
            let e = e.as_ref();
            if e.kind == "retract" {
                changed |= self.retract(&retracted(e));
                continue;
            }
            let Some(a) = Activity::from_event(e, &wallets) else { continue };
            let Some(t) = tracked.iter().find(|t| t.address == a.wallet) else { continue };
            if wanted(&a, t) && self.insert(a.clone()) {
                if !on_page {
                    self.unread += 1;
                }
                new.push(a);
            }
        }
        changed |= !new.is_empty();
        (new, changed)
    }

    /// What a catch-up brought, merged: the actions new to the feed.
    pub fn merge(&mut self, missed: &[Missed], tracked: &[Tracked], on_page: bool) -> Vec<Activity> {
        let mut new = Vec::new();
        for m in missed {
            let Some(t) = tracked.iter().find(|t| t.address == m.wallet) else { continue };
            let found = m
                .trades
                .iter()
                .filter_map(|x| Activity::from_trade(&m.wallet, x))
                .chain(m.launches.iter().filter_map(|c| Activity::from_launch(&m.wallet, c)));
            for a in found {
                if wanted(&a, t) && self.insert(a.clone()) {
                    new.push(a);
                }
            }
        }
        if !on_page {
            self.unread += new.len();
        }
        new
    }

    pub fn read_all(&mut self) {
        self.unread = 0;
    }

    pub fn clear(&mut self) {
        self.feed.clear();
        self.keys.clear();
        self.unread = 0;
        self.dirty = true;
    }

    /// The socket or the tape stopped holding: no wallet is covered.
    pub fn uncover(&mut self) {
        self.covered.clear();
    }

    /// The wallets heard follow the clock while covered; those no longer
    /// heard are not covered any more.
    pub fn follow(&mut self, heard: &[String], now: i64) {
        self.covered.retain(|w| heard.contains(w));
        let at = now - MARGIN_MS;
        for w in &self.covered {
            let seen = self.seen.entry(w.clone()).or_insert(at);
            // Written when it moved enough to matter.
            if at - *seen >= MARGIN_MS / 2 {
                *seen = at;
                self.dirty = true;
            }
        }
    }

    /// The wallets heard that a catch-up should ask for: not covered, not
    /// being asked, not failed lately.
    pub fn due(&self, heard: &[String]) -> Vec<String> {
        let asking: Vec<&str> = self
            .running
            .as_ref()
            .map(|(_, asks, _)| asks.iter().map(|s| s.wallet.as_str()).collect())
            .unwrap_or_default();
        heard
            .iter()
            .filter(|w| !self.covered.contains(*w) && !asking.contains(&w.as_str()))
            .filter(|w| self.failed_at.get(*w).is_none_or(|at| at.elapsed() >= RETRY))
            .cloned()
            .collect()
    }

    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// What a catch-up of `wallets` asks: each from its `seen_ms` (now, for
    /// one never seen), on what is told of it.
    pub fn asks(&mut self, wallets: &[String], tracked: &[Tracked]) -> Vec<Since> {
        let now = now_ms();
        wallets
            .iter()
            .filter_map(|w| tracked.iter().find(|t| t.address == *w))
            .map(|t| {
                let seen = *self.seen.entry(t.address.clone()).or_insert(now);
                Since { wallet: t.address.clone(), seen_ms: seen, spot: t.trades, perp: t.perps, deploys: t.deploys }
            })
            .collect()
    }

    pub fn start(&mut self, rx: watch::Receiver<CatchUp>, asks: Vec<Since>) {
        self.running = Some((rx, asks, now_ms()));
        self.catching = Catching::Running;
    }

    /// The catch-up, once answered: what it found, merged and settled.
    pub fn finished(&mut self, tracked: &[Tracked], on_page: bool) -> Option<Vec<Activity>> {
        let done = match &self.running {
            Some((rx, _, _)) => match &*rx.borrow() {
                CatchUp::Running => return None,
                CatchUp::Done(m) => m.clone(),
            },
            None => return None,
        };
        let (_, asks, started) = self.running.take().expect("running");
        let new = self.merge(&done, tracked, on_page);
        let mut truncated = Vec::new();
        let mut failed = Vec::new();
        for m in &done {
            match &m.error {
                Some(why) => {
                    self.failed_at.insert(m.wallet.clone(), Instant::now());
                    failed.push((m.wallet.clone(), why.clone()));
                }
                None => {
                    self.failed_at.remove(&m.wallet);
                    // Everything up to the ask is in: from now on the tape is.
                    if asks.iter().any(|s| s.wallet == m.wallet) {
                        let at = started - MARGIN_MS;
                        let seen = self.seen.entry(m.wallet.clone()).or_insert(at);
                        *seen = (*seen).max(at);
                        self.covered.insert(m.wallet.clone());
                    }
                }
            }
            if m.truncated {
                truncated.push(m.wallet.clone());
            }
        }
        let wallets = new.iter().map(|a| a.wallet.as_str()).collect::<HashSet<_>>().len();
        self.catching = Catching::Done { found: new.len(), wallets, truncated, failed };
        self.dirty = true;
        Some(new)
    }

    /// Ask again now the wallets whose catch-up failed.
    pub fn retry(&mut self) {
        self.failed_at.clear();
    }

    /// The alerts `new` makes, at most [`ALERTS`] within [`ALERT_WINDOW`]:
    /// the rest are told as one.
    pub fn alerts(&mut self, new: Vec<Activity>, now: Instant) -> Vec<Alert> {
        while self.alerts.front().is_some_and(|at| now.duration_since(*at) >= ALERT_WINDOW) {
            self.alerts.pop_front();
        }
        let mut out = Vec::new();
        let mut more = 0;
        for a in new {
            if self.alerts.len() < ALERTS {
                self.alerts.push_back(now);
                out.push(Alert::One(a));
            } else {
                more += 1;
            }
        }
        if more > 0 {
            out.push(Alert::More(more));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dad_desktop_engine::api::{PerpLeg, SpotLeg};
    use serde_json::json;
    use std::sync::Arc;

    const W: &str = "Wa11et1111111111111111111111111111111111111";
    const V: &str = "Wa11et2222222222222222222222222222222222222";

    fn tracked(address: &str) -> Tracked {
        Tracked { address: address.into(), ..Tracked::default() }
    }

    fn event(kind: &str, sig: &str, data: Value) -> Arc<TapeEvent> {
        Arc::new(TapeEvent::parse(&json!({"type": kind, "signature": sig, "timestamp": 1_000, "data": data})).unwrap())
    }

    fn trade(sig: &str, signer: &str, usd: f64) -> Arc<TapeEvent> {
        event("trade", sig, json!({"mint": "M", "type": "BUY", "solAmount": 1.0, "tokenAmount": 5.0,
            "usdAmount": usd, "signer": signer, "venue": "Pumpswap"}))
    }

    #[test]
    fn a_wallets_events_are_sorted_by_kind_and_signer() {
        let mut t = Tracker::default();
        let list = [tracked(W), tracked(V)];
        let events = vec![
            trade("A", W, 50.),
            event("perp_fill", "B", json!({"market_id": "P", "side": "long", "size": 2e8, "signer": V,
                "action": "open", "realized_pnl_e6": 1.5e6})),
            event("perp_liquidation", "C", json!({"market_id": "P", "side": "short", "owner": W})),
            event("deploy", "D", json!({"mint": "N", "name": "Nice", "symbol": "NC", "signer": W})),
            event("perp_order", "E", json!({"market_id": "P", "signer": W})),
            trade("F", "someone", 50.),
        ];
        let (new, changed) = t.hear(&events, &list, false);
        assert!(changed);
        let kinds: Vec<_> = new.iter().map(|a| (a.what.kind(), a.wallet.as_str())).collect();
        assert_eq!(kinds, [("trade", W), ("perp", V), ("liquidation", W), ("deploy", W)]);
        assert_eq!(t.unread, 4);
        let What::Perp { pnl_usd, action, .. } = &new[1].what else { panic!() };
        assert_eq!((*pnl_usd, action.as_deref()), (Some(1.5), Some("open")));
        assert_eq!(new[1].usd, Some(200.));
    }

    #[test]
    fn what_is_told_follows_the_chips_the_floor_and_the_mute() {
        let a = Activity::from_event(&trade("A", W, 50.), &[W.into()]).unwrap();
        let mut t = tracked(W);
        assert!(wanted(&a, &t));
        t.min_usd = 100.;
        assert!(!wanted(&a, &t), "under the floor");
        t.min_usd = 0.;
        t.trades = false;
        assert!(!wanted(&a, &t));
        t.trades = true;
        t.muted = true;
        assert!(!wanted(&a, &t) && !active(&t));
        let d = Activity::from_event(&event("deploy", "D", json!({"mint": "N", "signer": W})), &[W.into()]).unwrap();
        let floor = Tracked { min_usd: 1e6, ..tracked(W) };
        assert!(wanted(&d, &floor), "a launch has no worth to fall under");
    }

    #[test]
    fn an_action_heard_twice_is_kept_once_and_a_retract_takes_it_back() {
        let mut t = Tracker::default();
        let list = [tracked(W)];
        assert_eq!(t.hear(&[trade("A", W, 5.)], &list, true).0.len(), 1);
        assert!(t.hear(&[trade("A", W, 5.)], &list, true).0.is_empty());
        let row = Trade {
            market: "M".into(),
            signature: "A".into(),
            time: 1_000,
            signer: W.into(),
            side: "buy".into(),
            value_usd: 5.,
            spot: Some(SpotLeg::default()),
            ..Trade::default()
        };
        let missed = Missed { wallet: W.into(), trades: vec![row], ..Missed::default() };
        assert!(t.merge(&[missed], &list, true).is_empty(), "DAD's copy of a live trade");
        let (_, changed) = t.hear(&[event("retract", "", json!({"signatures": ["A"]}))], &list, true);
        assert!(changed && t.feed.is_empty());
    }

    #[test]
    fn a_history_row_reads_as_its_action() {
        let fill = Trade {
            market: "P".into(),
            signature: "X".into(),
            side: "short".into(),
            perp: Some(PerpLeg { action: Some("liquidate".into()), ..PerpLeg::default() }),
            ..Trade::default()
        };
        assert_eq!(Activity::from_trade(W, &fill).unwrap().what.kind(), "liquidation");
        let fill = Trade { perp: Some(PerpLeg { action: Some("close".into()), ..PerpLeg::default() }), ..fill };
        let a = Activity::from_trade(W, &fill).unwrap();
        assert!(a.missed && a.what.kind() == "perp" && !a.what.up());
    }

    #[test]
    fn seen_moves_only_with_what_was_heard() {
        let mut t = Tracker::default();
        let list = [tracked(W)];
        t.seen.insert(W.into(), 1_000);
        assert_eq!(t.due(&[W.into()]), [W]);
        t.follow(&[W.into()], 10_000_000);
        assert_eq!(t.seen[W], 1_000, "not covered: it stays");

        let (tx, rx) = watch::channel(CatchUp::Running);
        let asks = t.asks(&[W.into()], &list);
        assert_eq!(asks[0].seen_ms, 1_000);
        t.start(rx, asks);
        assert!(t.due(&[W.into()]).is_empty(), "asked already");
        let _ = tx.send(CatchUp::Done(vec![Missed { wallet: W.into(), error: Some("quota".into()), ..Missed::default() }]));
        t.finished(&list, true).unwrap();
        assert_eq!(t.seen[W], 1_000, "a failure moves nothing");
        assert!(t.due(&[W.into()]).is_empty(), "retried later");
        t.retry();

        let (tx, rx) = watch::channel(CatchUp::Running);
        let asks = t.asks(&[W.into()], &list);
        t.start(rx, asks);
        let _ = tx.send(CatchUp::Done(vec![Missed { wallet: W.into(), ..Missed::default() }]));
        t.finished(&list, true).unwrap();
        assert!(t.seen[W] > 1_000 && t.due(&[W.into()]).is_empty(), "covered from the ask on");
        t.uncover();
        assert_eq!(t.due(&[W.into()]), [W], "the socket went down");
    }

    #[test]
    fn a_burst_is_told_as_one() {
        let mut t = Tracker::default();
        let a = Activity::from_event(&trade("A", W, 5.), &[W.into()]).unwrap();
        let now = Instant::now();
        let out = t.alerts(vec![a.clone(); 5], now);
        assert_eq!(out.len(), 4);
        assert_eq!(out[3], Alert::More(2));
        assert_eq!(t.alerts(vec![a.clone()], now), [Alert::More(1)]);
        assert_eq!(t.alerts(vec![a], now + ALERT_WINDOW).len(), 1);
    }

    #[test]
    fn the_store_reads_back() {
        let mut t = Tracker::default();
        t.hear(&[trade("A", W, 5.)], &[tracked(W)], true);
        t.seen.insert(W.into(), 42);
        let json = serde_json::to_vec(&t.stored()).unwrap();
        let back = Tracker::from_stored(serde_json::from_slice(&json).unwrap());
        assert_eq!(back.feed, t.feed);
        assert_eq!(back.seen[W], 42);
        assert!(back.keys.contains(&t.feed[0].key()));
    }
}
