//! **What the key's plan sells**, as the server's own answers say it.
//!
//! Nothing is known of a plan before it is asked: whether the key works,
//! what it sells and its caps are read off the answers.
//!
//! - a key refused as a whole (`401`, `-32055`, `-32056`, `-32063`) or an
//!   axis refused as not sold (`-32053`, `-32057` … `-32060`) is **closed**:
//!   its calls are answered here without asking, and the pages that need it
//!   say so. After [`RECHECK`], or at [`Plan::recheck`], it is asked again,
//!   so an upgrade opens it;
//! - a lane told to wait (`"dad rate limit reached for this key: retry in
//!   340 ms"`) is **gated**: every call of it waits the time said, and the
//!   waits say the lane's rate;
//! - the key's in-flight cap is read off its refusal (`"(max 16)"`);
//! - the socket's refusals say the tape's caps (`"tape filter limit reached
//!   for your plan (50 …)"`) and the connections'.
//!
//! A `401` closes everything: the key is not known (mistyped, or revoked
//! on solana.dad).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::Value;
// The runtime's clock: the waits are slept on it.
use tokio::time::Instant;

/// A closed key or axis, a rate learned: asked again after this long.
pub const RECHECK: Duration = Duration::from_secs(120);
/// A wait the refusal did not say.
const WAIT_UNSAID: Duration = Duration::from_secs(1);
/// How often a call at the key's in-flight cap looks again.
const INFLIGHT_POLL: Duration = Duration::from_millis(20);

/// An axis of the RPC plan: a bucket of its own, sold on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lane {
    Dad,
    Das,
    Read,
    Heavy,
    Send,
    Archive,
}

impl Lane {
    pub const ALL: [Lane; 6] = [Lane::Dad, Lane::Das, Lane::Read, Lane::Heavy, Lane::Send, Lane::Archive];

    /// The name the solana.dad server's `-32052` gives the lane.
    fn named(s: &str) -> Option<Lane> {
        Some(match s {
            "dad" => Lane::Dad,
            "das" => Lane::Das,
            "read" => Lane::Read,
            "heavy" => Lane::Heavy,
            "send" => Lane::Send,
            "archive" => Lane::Archive,
            _ => return None,
        })
    }

    /// The lane a plan that does not buy it refuses with `code`.
    fn not_sold(code: i64) -> Option<Lane> {
        Some(match code {
            -32053 => Lane::Archive,
            -32057 => Lane::Das,
            -32058 => Lane::Dad,
            -32059 => Lane::Send,
            -32060 => Lane::Heavy,
            _ => return None,
        })
    }

    /// The lane of a method this engine calls, as the solana.dad server's `classify` sorts
    /// it. A refusal that names another lane wins.
    pub fn of(method: &str) -> Option<Lane> {
        Some(match method {
            "getBoard" | "getMarket" | "getMarkets" | "getTrades" | "getCandles" | "getWallet" | "buildPerp" => {
                Lane::Dad
            }
            "getTokenAccountsByOwner" => Lane::Heavy,
            "sendTransaction" => Lane::Send,
            "getMultipleAccounts" | "getTokenSupply" | "getSignatureStatuses" | "getLatestBlockhash"
            | "getBlockHeight" | "simulateTransaction" => Lane::Read,
            _ => return None,
        })
    }

    /// What the window does with it.
    pub fn label(self) -> &'static str {
        match self {
            Lane::Dad => "Market data",
            // NFTs: the window reads tokens from DAD only.
            Lane::Das => "NFTs",
            Lane::Read => "Balances",
            Lane::Heavy => "Holdings",
            Lane::Send => "Swaps",
            Lane::Archive => "History",
        }
    }

    /// What the plan calls it.
    pub fn axis(self) -> &'static str {
        match self {
            Lane::Dad => "DAD methods",
            Lane::Das => "DAS",
            Lane::Read => "reads",
            Lane::Heavy => "heavy reads",
            Lane::Send => "sending",
            Lane::Archive => "archive",
        }
    }
}

/// The key as a whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Access {
    /// Nothing answered yet.
    #[default]
    Unknown,
    Open,
    /// `401`: the server does not know the key.
    NoKey,
    /// `-32056`, or `403` at the socket: a key without the RPC plan.
    NoPlan,
    /// `-32055`.
    Suspended,
    /// `-32063`: the period's quota and its extra are used up.
    Exhausted,
}

impl Access {
    pub fn closed(self) -> bool {
        matches!(self, Access::NoKey | Access::NoPlan | Access::Suspended | Access::Exhausted)
    }

    pub fn label(self) -> &'static str {
        match self {
            Access::Unknown => "Not asked yet",
            Access::Open => "Open",
            Access::NoKey => "Not recognised yet",
            Access::NoPlan => "No active plan",
            Access::Suspended => "Account suspended",
            Access::Exhausted => "Quota used up",
        }
    }
}

/// A lane, as its RPC answers showed it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaneState {
    /// If known, whether the lane is sold.
    pub sold: Option<bool>,
    /// The bucket said to wait until then.
    pub until: Option<Instant>,
    /// How many times it said to wait.
    pub waits: u64,
    /// How long one call's token takes to come back: the longest wait it
    /// said, which is at most the plan's (a wait counts what is already
    /// back). One over it is the lane's rate, as far as known.
    pub pace: Option<Duration>,
    at: Option<Instant>,
    pace_at: Option<Instant>,
}

impl LaneState {
    pub fn closed(&self) -> bool {
        self.sold == Some(false)
    }

    /// Calls per second, estimated from waits.
    pub fn rate(&self) -> Option<f64> {
        self.pace.filter(|p| !p.is_zero()).map(|p| 1.0 / p.as_secs_f64())
    }
}

/// The socket's caps, as its refusals said them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TapeCaps {
    /// The mints, signers and markets the account's tape filters may hold in
    /// a region.
    pub filters: Option<usize>,
    /// The account's subscriptions in a region.
    pub subscriptions: Option<usize>,
    /// The account's sockets across the regions.
    pub connections: Option<usize>,
    /// Why the socket itself is refused, while it is.
    pub refused: Option<String>,
}

/// Everything learned, as the window reads it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlanView {
    pub access: Access,
    pub lanes: HashMap<Lane, LaneState>,
    pub tape: TapeCaps,
    /// The key's requests in flight at once.
    pub inflight: Option<usize>,
}

impl PlanView {
    pub fn lane(&self, l: Lane) -> LaneState {
        self.lanes.get(&l).cloned().unwrap_or_default()
    }

    /// Whether `l` may be asked: the key is not refused, the lane is not
    /// refused as not sold. Unknown is open: the first answer tells.
    pub fn open(&self, l: Lane) -> bool {
        !self.access.closed() && !self.lane(l).closed()
    }

    /// Why `l` may not be asked, in words.
    pub fn why_closed(&self, l: Lane) -> Option<String> {
        if self.access.closed() {
            return Some(self.access.label().to_string());
        }
        self.lane(l)
            .closed()
            .then(|| format!("{} not on your plan", capitalize(l.axis())))
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// What to do after a refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// Ask again after this long.
    Wait(Duration),
    /// The plan does not sell it, or the key is refused.
    Closed,
    /// Not the plan's: the request's own error.
    Other,
}

#[derive(Default)]
struct Learned {
    view: PlanView,
    access_at: Option<Instant>,
    /// Methods whose lane a refusal named.
    methods: HashMap<String, Lane>,
}

impl Learned {
    fn lane_of(&self, method: &str) -> Option<Lane> {
        self.methods.get(method).copied().or_else(|| Lane::of(method))
    }

    /// Lift what was closed more than [`RECHECK`] ago: the next call asks
    /// again, so an upgrade opens it.
    fn lift(&mut self, now: Instant) {
        let old = |at: Option<Instant>| at.is_none_or(|at| now.duration_since(at) >= RECHECK);
        if self.view.access.closed() && old(self.access_at) {
            self.view.access = Access::Unknown;
        }
        for s in self.view.lanes.values_mut() {
            if s.closed() && old(s.at) {
                s.sold = None;
            }
            // Learned again: the plan may have grown.
            if s.pace.is_some() && old(s.pace_at) {
                s.pace = None;
            }
        }
    }

    /// Why `method` is not asked now, if it is not.
    fn closed(&mut self, method: &str, now: Instant) -> Option<String> {
        self.lift(now);
        if self.view.access.closed() {
            return Some(self.view.access.label().to_string());
        }
        let lane = self.lane_of(method)?;
        self.view
            .lanes
            .get(&lane)
            .is_some_and(LaneState::closed)
            .then(|| format!("{} not on your plan", lane.axis()))
    }
}

/// What the engine knows of the key's plan; one per key, shared by every
/// call. Another key starts it over ([`Plan::reset`]).
#[derive(Default)]
pub struct Plan {
    learned: Mutex<Learned>,
    inflight: AtomicUsize,
    /// How many keys it learned before this one: an answer to a call asked
    /// under another epoch is not this key's.
    epoch: AtomicU64,
}

/// A call in flight; counted until dropped.
pub(crate) struct Slot<'a>(&'a Plan);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.inflight.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Plan {
    pub fn view(&self) -> PlanView {
        let mut l = self.learned.lock().unwrap();
        l.lift(Instant::now());
        l.view.clone()
    }

    /// Another key: everything learned was the old one's.
    pub fn reset(&self) {
        *self.learned.lock().unwrap() = Learned::default();
        self.epoch.fetch_add(1, Ordering::SeqCst);
    }

    /// The key's epoch: read before a call's URL, compared after its answer.
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    /// Forget what was closed and the rates: the next calls ask the server
    /// again.
    pub fn recheck(&self) {
        let mut l = self.learned.lock().unwrap();
        if l.view.access.closed() {
            l.view.access = Access::Unknown;
        }
        for s in l.view.lanes.values_mut() {
            if s.closed() {
                s.sold = None;
            }
            s.pace = None;
        }
        l.view.tape.refused = None;
    }

    /// Wait for `method`'s turn: its lane's bucket, the key's in-flight cap.
    /// `Err` when the plan does not sell it.
    pub(crate) async fn admit(&self, method: &str) -> Result<Slot<'_>, String> {
        loop {
            let wait = {
                let mut l = self.learned.lock().unwrap();
                let now = Instant::now();
                if let Some(why) = l.closed(method, now) {
                    return Err(format!("{method}: {why}"));
                }
                let until = l
                    .lane_of(method)
                    .and_then(|k| l.view.lanes.get(&k))
                    .and_then(|s| s.until)
                    .filter(|u| *u > now);
                let full = l
                    .view
                    .inflight
                    .is_some_and(|cap| self.inflight.load(Ordering::Relaxed) >= cap);
                match until {
                    Some(u) => u - now,
                    None if full => INFLIGHT_POLL,
                    None => {
                        self.inflight.fetch_add(1, Ordering::Relaxed);
                        return Ok(Slot(self));
                    }
                }
            };
            tokio::time::sleep(wait).await;
        }
    }

    /// `method` answered: the key is open, the lane sold.
    pub(crate) fn served(&self, method: &str) {
        let mut l = self.learned.lock().unwrap();
        l.view.access = Access::Open;
        if let Some(lane) = l.lane_of(method) {
            let s = l.view.lanes.entry(lane).or_default();
            s.sold = Some(true);
            s.at = None;
        }
    }

    /// What a refusal of `method` (answered with HTTP `status` and its
    /// `Retry-After`) says of the plan, and what to do.
    pub(crate) fn refused(&self, method: &str, status: u16, error: &Value, retry_after: Option<Duration>) -> Refusal {
        let code = error.get("code").and_then(Value::as_i64).unwrap_or_default();
        let msg = error.get("message").and_then(Value::as_str).unwrap_or_default();
        let now = Instant::now();
        let mut l = self.learned.lock().unwrap();

        let access = match code {
            _ if status == 401 => Some(Access::NoKey),
            -32055 => Some(Access::Suspended),
            -32056 => Some(Access::NoPlan),
            -32063 => Some(Access::Exhausted),
            _ => None,
        };
        if let Some(a) = access {
            l.view.access = a;
            l.access_at = Some(now);
            return Refusal::Closed;
        }
        if let Some(lane) = Lane::not_sold(code) {
            l.methods.insert(method.to_string(), lane);
            let s = l.view.lanes.entry(lane).or_default();
            s.sold = Some(false);
            s.at = Some(now);
            return Refusal::Closed;
        }
        if code != -32052 {
            return Refusal::Other;
        }

        // `-32052`: a bucket of the plan, which names its lane, or a cap of
        // the key or of the region, which does not.
        let named = msg.split_whitespace().next().and_then(Lane::named);
        if let Some(lane) = named {
            l.methods.insert(method.to_string(), lane);
            let s = l.view.lanes.entry(lane).or_default();
            s.sold = Some(true);
            s.at = None;
        }
        if msg.contains("requests in flight on this key") {
            if let Some(cap) = number_after(msg, "(max ") {
                l.view.inflight = Some(cap.max(1));
            }
        }
        let said = number_after(msg, "retry in ").map(|ms| Duration::from_millis(ms as u64));
        let wait = said.or(retry_after).unwrap_or(WAIT_UNSAID);
        if let Some(lane) = named {
            let s = l.view.lanes.entry(lane).or_default();
            s.until = Some(s.until.map_or(now + wait, |u| u.max(now + wait)));
            s.waits += 1;
            if let Some(said) = said.filter(|d| s.pace.is_none_or(|p| *d > p)) {
                s.pace = Some(said);
                s.pace_at = Some(now);
            }
        }
        Refusal::Wait(wait)
    }

    /// A tape subscription was refused; its words, for the page.
    pub(crate) fn tape_refused(&self, error: &Value) -> String {
        let msg = error
            .get("message")
            .and_then(Value::as_str)
            .map_or_else(|| error.to_string(), str::to_string);
        let mut l = self.learned.lock().unwrap();
        if msg.contains("tape filter limit") {
            l.view.tape.filters = number_after(&msg, "(");
        } else if msg.contains("account subscription capacity") {
            l.view.tape.subscriptions = number_after(&msg, "(");
        }
        msg
    }

    /// The socket was refused at the upgrade (`status`) or closed with
    /// `reason`: whether the plan is why, so the next try waits longer.
    pub(crate) fn socket_refused(&self, status: Option<u16>, reason: &str) -> bool {
        let mut l = self.learned.lock().unwrap();
        let now = Instant::now();
        match status {
            Some(401) => {
                l.view.access = Access::NoKey;
                l.access_at = Some(now);
                return true;
            }
            Some(403) => {
                l.view.access = Access::NoPlan;
                l.access_at = Some(now);
                return true;
            }
            Some(429) => {
                l.view.tape.refused = Some("Connection limit or quota reached".into());
                return true;
            }
            _ => {}
        }
        const CAP: &str = "WebSocket connection limit of your plan";
        if let Some(at) = reason.find(CAP) {
            l.view.tape.connections = number_after(&reason[at..], "(");
            l.view.tape.refused = Some("Connection limit of the plan reached".into());
            return true;
        }
        false
    }

    pub(crate) fn socket_open(&self) {
        self.learned.lock().unwrap().view.tape.refused = None;
    }
}

/// The number right after `pat` in `s`.
fn number_after(s: &str, pat: &str) -> Option<usize> {
    let rest = &s[s.find(pat)? + pat.len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn err(code: i64, msg: &str) -> Value {
        json!({"code": code, "message": msg})
    }

    #[tokio::test(start_paused = true)]
    async fn a_lane_told_to_wait_waits_the_time_said() {
        let plan = Plan::default();
        let r = plan.refused(
            "getBoard",
            429,
            &err(-32052, "dad rate limit reached for this key: retry in 340 ms"),
            Some(Duration::from_secs(1)),
        );
        assert_eq!(r, Refusal::Wait(Duration::from_millis(340)));
        let t0 = Instant::now();
        let _slot = plan.admit("getMarket").await.unwrap();
        assert!(t0.elapsed() >= Duration::from_millis(340), "the whole lane waits");
        let t1 = Instant::now();
        let _other = plan.admit("getMultipleAccounts").await.unwrap();
        assert_eq!(t1.elapsed(), Duration::ZERO, "another lane does not");
    }

    #[test]
    fn the_lanes_rate_is_read_off_its_waits() {
        let plan = Plan::default();
        let wait = |ms: u64| err(-32052, &format!("dad rate limit reached for this key: retry in {ms} ms"));
        // Into a bucket with part of a token back: less than the pace.
        plan.refused("getBoard", 429, &wait(60), None);
        assert_eq!(plan.view().lane(Lane::Dad).pace, Some(Duration::from_millis(60)));
        // Into an empty one: the whole of it, the plan's pace.
        plan.refused("getMarket", 429, &wait(100), None);
        // A shorter wait later says nothing new.
        plan.refused("getTrades", 429, &wait(30), None);
        let v = plan.view();
        assert_eq!(v.lane(Lane::Dad).rate(), Some(10.0));
        assert_eq!(v.lane(Lane::Dad).waits, 3);
        assert_eq!(v.lane(Lane::Read).rate(), None, "another lane's rate is its own");
    }

    #[tokio::test]
    async fn an_axis_not_sold_is_closed_until_rechecked() {
        let plan = Plan::default();
        let r = plan.refused(
            "getMarkets",
            200,
            &err(-32058, "getMarkets is not on this plan (DAD methods not sold)"),
            None,
        );
        assert_eq!(r, Refusal::Closed);
        let v = plan.view();
        assert!(!v.open(Lane::Dad));
        assert!(v.open(Lane::Read));
        assert_eq!(v.why_closed(Lane::Dad).as_deref(), Some("DAD methods not on your plan"));
        assert!(plan.admit("getBoard").await.is_err(), "not asked again");
        plan.recheck();
        assert!(plan.admit("getBoard").await.is_ok());
    }

    #[test]
    fn a_key_refused_closes_everything() {
        let plan = Plan::default();
        plan.refused("getBoard", 429, &err(-32063, "monthly quota exhausted"), None);
        let v = plan.view();
        assert_eq!(v.access, Access::Exhausted);
        assert!(!v.open(Lane::Read) && !v.open(Lane::Dad));
        plan.refused("getBoard", 401, &Value::Null, None);
        assert_eq!(plan.view().access, Access::NoKey);
    }

    #[test]
    fn a_socket_refused_for_its_key_says_so() {
        let plan = Plan::default();
        assert!(plan.socket_refused(Some(401), ""));
        assert_eq!(plan.view().access, Access::NoKey);
    }

    #[test]
    fn another_key_starts_over() {
        let plan = Plan::default();
        plan.refused("getBoard", 401, &Value::Null, None);
        plan.refused("sendTransaction", 200, &err(-32059, "sending not sold"), None);
        let epoch = plan.epoch();
        plan.reset();
        let v = plan.view();
        assert_eq!(v.access, Access::Unknown);
        assert!(v.open(Lane::Send));
        assert_ne!(plan.epoch(), epoch, "an answer to the old key is told apart");
    }

    #[test]
    fn the_keys_inflight_cap_is_read_off_its_refusal() {
        let plan = Plan::default();
        let r = plan.refused(
            "getBoard",
            429,
            &err(-32052, "too many requests in flight on this key (max 16)"),
            Some(Duration::from_millis(100)),
        );
        assert_eq!(r, Refusal::Wait(Duration::from_millis(100)));
        assert_eq!(plan.view().inflight, Some(16));
    }

    #[test]
    fn the_sockets_caps_are_read_off_its_refusals() {
        let plan = Plan::default();
        let why = plan.tape_refused(&err(
            -32602,
            "tape filter limit reached for your plan (50 mints, signers and markets in this region)",
        ));
        assert!(why.starts_with("tape filter limit"));
        assert_eq!(plan.view().tape.filters, Some(50));
        assert!(plan.socket_refused(
            None,
            "WebSocket connection limit of your plan reached across all regions (2): close another connection or upgrade the plan"
        ));
        assert_eq!(plan.view().tape.connections, Some(2));
        plan.socket_open();
        assert!(plan.view().tape.refused.is_none());
    }
}
