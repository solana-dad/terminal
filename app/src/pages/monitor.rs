//! **Monitor**: three columns of the boards, as the old app had them.
//! *New* is `getBoard new` with the launches of `deploySubscribe` on top;
//! *Soon* is `migrating`, the highest market caps first; *Migrated* is
//! `migrated` with the graduations of `migrationSubscribe` on top, taken out
//! of the other two as they happen.
//!
//! A row is a token at a glance: its picture (the deploy's
//! metadata), its ticker and name, its age, volume, liquidity and trades (a
//! carousel when they do not fit); at
//! the right its market cap and how it moved. Its links show under the
//! pointer. A launch heard on the tape slides in; a picture fades in once it
//! has come. Each column has its filters (`monitor_filter.rs`), and holds
//! still under the pointer, unless told to stay live.
//!
//! Every trade of the chain comes on the tape (`tradeSubscribe {}`: a filter
//! of the tokens on screen would pass the plan's 50), and the rows take in
//! those of their tokens: the price and the market cap, the liquidity, the
//! volume and the trades, how it moved. A launch or a graduation heard on
//! the tape is never fetched again: it takes each trade as it comes. A row of
//! a board takes those after its state's slot, so the next fetch, which
//! counts them, counts none twice. Soon is ranked by the market caps as they
//! are now: a trade moves its row (but not under the pointer, where the
//! column holds still).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dad_desktop_engine::api::{Answer, BoardList, Change, MintState, Row, Stats, TapeEvent, Window};
use dad_desktop_engine::meta::Links;
use dad_desktop_engine::{imitates, Engine, Query, Tape};
use gpui_kit::component::input::Input;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit::component::{h_flex, v_flex, Sizable as _};

use crate::carousel::{metrics_inline, metrics_strip, strip_slots, Figures};
use crate::nav::Page;
use crate::pages::monitor_filter::{BoardFilter, Facts};
use crate::pages::market_of;
use crate::prefs::Recent;
use crate::shell::{Desk, Opens as _};
use crate::theme::{Pal, Palette};
use crate::ui::{self, tabular, TipExt as _};
use crate::fmt;
use crate::zoom::{self, px};

const ROWS: usize = 40;
/// `migrating` comes unordered, so the top by market cap is picked out of
/// all of it (the server's own default length) rather than of a cut.
const MIGRATING: u32 = 200;
const EVERY: Duration = Duration::from_secs(30);
const ROW_H: f32 = 62.;
const FACE: f32 = 40.;
/// The launchpad's flag, on the picture's corner.
const FLAG: f32 = 16.;
/// A row is new this long: it slides in.
const FRESH_MS: i64 = 4_000;
/// How long a new row takes to slide in.
const SLIDE: Duration = Duration::from_millis(420);
/// The rows' group, for what shows under the pointer.
const ROW: &str = "monitor-row";
/// The rows' animations draw their column at most this often: with a
/// launch every second or two, New is sliding most of the time.
const ANIMATION_FPS: f32 = 30.;
/// Trades kept of a token: a board's rows take in those since its last
/// fetch, 30 s ago at most.
pub(crate) const HEARD_KEPT: usize = 256;
/// A token no column shows is forgotten this long after its last trade: a
/// launch's first trades can come before the launch.
const HEARD_UNKNOWN: Duration = Duration::from_secs(10);
/// Below this column width the head keeps only a search button; wider, the
/// search field stays in the head.
pub const MONITOR_SEARCH_INLINE_MIN: f32 = 300.;

#[derive(Default)]
pub struct Monitor {
    /// Launches heard on the tape, newest first.
    live: Vec<Row>,
    /// Graduations heard on the tape, newest first.
    moved: Vec<Row>,
    moved_ids: HashSet<String>,
    seq_deploys: u64,
    seq_moves: u64,
    seq_trades: u64,
    /// The chain's trades heard lately, by mint, oldest first.
    heard: HashMap<String, VecDeque<Heard>>,
    /// Whether each column shows its filters.
    pub filter_open: [bool; 3],
    /// Whether the pointer is over each column's filter button: a press
    /// there is the button's, not one outside the open filters.
    pub filter_hot: [bool; 3],
    /// In a narrow column, the search field fills the head while true.
    pub search_open: [bool; 3],
    /// Each column's width, for whether the search field fits inline.
    pub col_w: [f32; 3],
    /// Whether the pointer is over each column.
    pub hovered: [bool; 3],
    /// What each column last showed: shown again while it is paused.
    shown: [Option<Shown>; 3],
    /// Moves whenever what the cards are worked out of may have changed: a
    /// tick that draws the columns again.
    pub gen: u64,
    /// Each column's cards as last worked out: a column drawn again for its
    /// own sake (a hover, a row sliding in, the figures gliding) keeps them.
    cards: [Option<Cards>; 3],
}

/// A column's cards as drawn, and the search and the filters they passed.
struct Shown {
    find: String,
    filter: BoardFilter,
    rows: Rc<Vec<Row>>,
}

/// A column's cards, and what they were worked out of.
struct Cards {
    gen: u64,
    find: String,
    filter: BoardFilter,
    paused: bool,
    rows: Option<Rc<Vec<Row>>>,
}

/// A trade heard on the tape, as a row takes it in.
pub(crate) struct Heard {
    signature: String,
    slot: Option<u64>,
    /// Unix milliseconds.
    time: i64,
    price_usd: f64,
    liquidity_usd: Option<f64>,
    usd: f64,
    sol: f64,
    buy: bool,
    /// When it came: a token no column shows is forgotten after a while.
    at: Instant,
}

impl Heard {
    pub(crate) fn of(e: &TapeEvent) -> Heard {
        let t = e.trade();
        Heard {
            slot: e.slot(),
            time: t.time,
            price_usd: t.price_usd,
            liquidity_usd: e.liquidity_usd(),
            usd: t.value_usd,
            sol: t.spot.map_or(0., |s| s.sol),
            buy: t.side == "buy",
            signature: t.signature,
            at: Instant::now(),
        }
    }

    pub(crate) fn usd(&self) -> f64 {
        self.usd
    }

    pub(crate) fn sol(&self) -> f64 {
        self.sol
    }

    pub(crate) fn is_buy(&self) -> bool {
        self.buy
    }

    /// Whether it came after the state `s` was read: by the slot, else by
    /// the time.
    pub(crate) fn after(&self, s: Option<&MintState>) -> bool {
        match s {
            None => true,
            Some(s) => match (self.slot, s.slot) {
                (Some(mine), Some(theirs)) => mine > theirs,
                _ => self.time > s.updated,
            },
        }
    }
}

/// `r` with a trade taken in: its volume and its trades; and unless the trade
/// is older than its state, its price, its liquidity and how it moved.
pub(crate) fn take(r: &mut Row, h: &Heard) {
    let before = r.price_usd().filter(|p| *p > 0.);
    let newest = r
        .state
        .as_ref()
        .and_then(|s| s.slot.zip(h.slot))
        .is_none_or(|(theirs, mine)| mine >= theirs);
    let moved = newest && h.price_usd > 0.;
    if moved {
        let s = r.state.get_or_insert_with(MintState::default);
        s.price_usd = Some(h.price_usd);
        s.liquidity_usd = h.liquidity_usd.or(s.liquidity_usd);
        s.slot = h.slot.or(s.slot);
        s.updated = s.updated.max(h.time);
    }
    // The move off a window's open price.
    let off = |open: f64| {
        let pct = (h.price_usd / open - 1.) * 100.;
        (moved && open.is_finite() && open > 0. && pct.is_finite()).then_some(pct)
    };
    let mut counted = false;
    let changes = r.changes.get_or_insert_with(Default::default);
    for w in Window::ALL {
        match changes.get_mut(w) {
            Some(c) => {
                // Its open price is the move off the price before.
                if let Some(pct) = before.and_then(|b| off(b / (1. + c.pct / 100.))) {
                    c.pct = pct;
                }
                c.n += 1;
                c.vol_usd += h.usd;
                c.vol_sol += h.sol;
                counted = true;
            }
            // No trade in it before this one: it opened at the price before,
            // a deploy's own or the last trade's.
            none => {
                *none = Some(Change {
                    n: 1,
                    pct: before.and_then(off).unwrap_or(0.),
                    vol_sol: h.sol,
                    vol_usd: h.usd,
                })
            }
        }
    }
    let (buys, sells) = (u64::from(h.buy), u64::from(!h.buy));
    match r.volume.as_mut() {
        Some(v) => {
            v.trades += 1;
            v.vol_usd += h.usd;
            v.vol_sol = v.vol_sol.map(|s| s + h.sol);
            v.buys = v.buys.map(|n| n + buys);
            v.sells = v.sells.map(|n| n + sells);
        }
        // Its first trade.
        None if !counted => {
            r.volume = Some(Stats {
                trades: 1,
                vol_usd: h.usd,
                vol_sol: Some(h.sol),
                buys: Some(buys),
                sells: Some(sells),
                ..Default::default()
            })
        }
        None => {}
    }
}

/// A board's row with the trades of `heard` since its state was read.
pub(crate) fn current<'a>(heard: &HashMap<String, VecDeque<Heard>>, r: &'a Row) -> Cow<'a, Row> {
    let Some(q) = heard.get(&r.id) else {
        return Cow::Borrowed(r);
    };
    let fresh: Vec<&Heard> = q.iter().filter(|h| h.after(r.state.as_ref())).collect();
    if fresh.is_empty() {
        return Cow::Borrowed(r);
    }
    let mut r = r.clone();
    for h in fresh {
        take(&mut r, h);
    }
    Cow::Owned(r)
}

pub(crate) fn board(list: BoardList) -> Query {
    Query::Board {
        list,
        limit: if list == BoardList::Migrating { MIGRATING } else { ROWS as u32 },
        window_secs: None,
        min_vol_usd: None,
    }
}

/// A board as the cache holds it, and whether its fetch is failing.
fn rows_of(engine: &Engine, list: BoardList) -> (Option<Arc<Answer>>, bool) {
    let s = engine.query(&board(list), EVERY);
    (s.value, s.error.is_some())
}

/// The rows of a board held.
fn rows_in(held: &Option<Arc<Answer>>) -> Option<&[Row]> {
    match held.as_deref() {
        Some(Answer::Board(b)) => Some(&b.tokens),
        _ => None,
    }
}

/// A row's supply: its deploy's; the launchpad's, where every coin mints
/// the same; else the chain's.
pub(crate) fn supply(engine: &Engine, r: &Row) -> Option<f64> {
    let d = r.deploy();
    if let Some(s) = d.and_then(|d| d.supply) {
        return Some(s);
    }
    match d.map(|d| d.platform.as_str()) {
        Some("Pumpfun") => Some(1e9),
        // Mayhem mints a second billion for its agent.
        Some("Mayhem") => Some(2e9),
        _ => match engine.query(&Query::Supply(r.id.clone()), Duration::MAX).value.as_deref() {
            Some(Answer::Supply(s)) => Some(*s),
            _ => None,
        },
    }
}

pub(crate) fn mcap(engine: &Engine, r: &Row) -> Option<f64> {
    fmt::mcap(r.price_usd(), supply(engine, r))
}

/// The instant a row's age counts from: the list's, the deploy's, the
/// state's.
fn when(r: &Row) -> i64 {
    r.time
        .or_else(|| r.deploy().map(|d| d.time))
        .or_else(|| r.state.as_ref().map(|s| s.updated))
        .unwrap_or(0)
}

/// A row's volume in dollars and its trades: its own, else those of the
/// column's window.
pub(crate) fn traded(r: &Row, window: Window) -> (Option<f64>, Option<u64>) {
    let change = r.changes.as_ref().and_then(|c| c.get(window));
    let vol = r
        .volume
        .as_ref()
        .map(|v| v.vol_usd)
        .filter(|v| *v > 0.)
        .or(change.map(|c| c.vol_usd));
    let trades = r
        .volume
        .as_ref()
        .map(|v| v.trades)
        .filter(|n| *n > 0)
        .or(change.map(|c| c.n));
    (vol, trades)
}

/// A launchpad or a venue as traders name it.
pub(crate) fn place(name: &str) -> &str {
    match name {
        "Pumpfun" => "Pump.fun",
        "Mayhem" => "Pump.fun Mayhem",
        "Pumpswap" => "PumpSwap",
        "MeteoraDBC" => "Meteora DBC",
        "MeteoraDammV2" => "Meteora DAMM v2",
        "RaydiumLaunchpad" => "LaunchLab",
        "RaydiumCPMM" => "Raydium CPMM",
        "JupiterStudio" => "Jupiter Studio",
        "Boopfun" => "Boop.fun",
        "MachineFun" => "Machine.fun",
        "HigherFun" => "Higher.fun",
        "TechFun" => "Tech.fun",
        "AmericaFun" => "America.fun",
        "Onlymeme" => "only.meme",
        "RingsLaunch" => "Rings",
        "MethMarkets" => "Meth Markets",
        "Protocol404" => "404 Protocol",
        "LaunchOnRise" => "Launch on Rise",
        "" => "An unknown launchpad",
        other => other,
    }
}

/// Whether the column's search keeps `r`: its ticker or name holds the
/// words, or its address starts with them.
pub(crate) fn found(r: &Row, find: &str, lower: &str) -> bool {
    find.is_empty()
        || r.id.starts_with(find)
        || r.symbol().is_some_and(|s| s.to_lowercase().contains(lower))
        || r.name().is_some_and(|s| s.to_lowercase().contains(lower))
}

impl Monitor {
    /// What the tape brought. Whether a trade of a token the columns show
    /// came: drawn again for it.
    pub fn tick(&mut self, engine: &Engine) -> bool {
        let boards: Vec<_> = COLUMNS.iter().map(|c| rows_of(engine, c.list).0).collect();
        let on_boards: HashSet<&str> = boards
            .iter()
            .filter_map(rows_in)
            .flatten()
            .map(|r| r.id.as_str())
            .collect();
        // The trades first: a launch below takes in those before it.
        let (trades, seq) = engine.tape(&Tape::AllTrades, self.seq_trades);
        self.seq_trades = seq;
        let mut heard = false;
        for e in trades {
            let mint = e.mint();
            if mint.is_empty() {
                continue;
            }
            let h = Heard::of(&e);
            heard |= on_boards.contains(mint.as_str());
            // Never fetched again, they take it in now.
            for r in self.live.iter_mut().chain(self.moved.iter_mut()).filter(|r| r.id == mint) {
                take(r, &h);
                heard = true;
            }
            let q = self.heard.entry(mint).or_default();
            if q.len() == HEARD_KEPT {
                q.pop_front();
            }
            q.push_back(h);
        }
        let (deploys, seq) = engine.tape(&Tape::Deploys, self.seq_deploys);
        self.seq_deploys = seq;
        for e in deploys {
            let mut r = e.deploy_row();
            if r.id.is_empty() || self.live.iter().any(|x| x.id == r.id) {
                continue;
            }
            // Its trades heard before it: those of its slot on, but the
            // creator's buy in the launch itself, which the row counts.
            if let Some(q) = self.heard.get(&r.id) {
                let from = r.state.as_ref().and_then(|s| s.slot);
                for h in q {
                    let since = from.zip(h.slot).is_none_or(|(from, slot)| slot >= from);
                    if since && h.signature != e.signature {
                        take(&mut r, h);
                    }
                }
            }
            self.live.insert(0, r);
        }
        self.live.truncate(ROWS);
        let (moves, seq) = engine.tape(&Tape::Migrations, self.seq_moves);
        self.seq_moves = seq;
        for e in moves {
            let (mint, migration) = e.migration();
            if mint.is_empty() || !self.moved_ids.insert(mint.clone()) {
                continue;
            }
            let known = self
                .live
                .iter()
                .find(|r| r.id == mint)
                .cloned()
                .or_else(|| {
                    // New's and Soon's, with their trades since.
                    boards.iter().take(2).find_map(|held| {
                        let r = rows_in(held)?.iter().find(|r| r.id == mint)?;
                        Some(self.current(r).into_owned())
                    })
                });
            if let Some(mut r) = known {
                r.time = Some(migration.time);
                if let Some(t) = r.token.as_mut() {
                    t.migration = Some(migration);
                }
                self.moved.insert(0, r);
            }
        }
        self.moved.truncate(ROWS);
        // What no column shows is let go, but for a little while.
        let Monitor { heard: kept, live, moved, .. } = self;
        kept.retain(|mint, q| {
            on_boards.contains(mint.as_str())
                || live.iter().chain(moved.iter()).any(|r| r.id == *mint)
                || q.back().is_some_and(|h| h.at.elapsed() < HEARD_UNKNOWN)
        });
        heard
    }

    /// A board's row with the trades heard since its state was read.
    fn current<'a>(&self, r: &'a Row) -> Cow<'a, Row> {
        current(&self.heard, r)
    }

    /// The cards `shown` in the same order, each as it is now: the tape's
    /// own row, else the board's with the trades since its fetch, else as
    /// it was drawn.
    fn refreshed(&self, list: BoardList, shown: &[Row], fetched: Option<&[Row]>) -> Vec<Row> {
        let head: &[Row] = match list {
            BoardList::New => &self.live,
            BoardList::Migrated => &self.moved,
            _ => &[],
        };
        let board: HashMap<&str, &Row> = fetched.into_iter().flatten().map(|r| (r.id.as_str(), r)).collect();
        shown
            .iter()
            .map(|r| {
                if let Some(now) = head.iter().find(|x| x.id == r.id) {
                    return now.clone();
                }
                match board.get(r.id.as_str()) {
                    Some(b) => self.current(b).into_owned(),
                    None => r.clone(),
                }
            })
            .collect()
    }
}

#[derive(Clone, Copy)]
struct Column {
    title: &'static str,
    hint: &'static str,
    list: BoardList,
    window: Window,
}

const COLUMNS: [Column; 3] = [
    Column {
        title: "New",
        hint: "Just launched",
        list: BoardList::New,
        window: Window::M5,
    },
    Column {
        title: "Soon",
        hint: "On the bonding curve, the highest market caps first",
        list: BoardList::Migrating,
        window: Window::H1,
    },
    Column {
        title: "Migrated",
        hint: "Moved to an AMM pool",
        list: BoardList::Migrated,
        window: Window::H1,
    },
];

impl Desk {
    /// The three columns, each a part of its own (`section.rs`): a row
    /// hovered, a column scrolled, a launch sliding in draw one column again.
    /// What changes them all draws one a frame. Their strips glide over them
    /// (`carousel.rs`), the columns kept.
    pub fn monitor_view(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let style = || StyleRefinement::default().flex_1().min_w_0().h_full();
        h_flex()
            .size_full()
            .relative()
            .child(self.section_deferred("monitor-0", style(), Desk::monitor_section::<0>, 0, cx))
            .child(self.section_deferred("monitor-1", style(), Desk::monitor_section::<1>, 1, cx))
            .child(self.section_deferred("monitor-2", style(), Desk::monitor_section::<2>, 2, cx))
            .child(div().absolute().inset_0().child(self.strips.clone()))
    }

    /// Column `I`.
    fn monitor_section<const I: usize>(&mut self, _: &mut gpui_kit::Window, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.pal();
        let col = COLUMNS[I];
        let (held, failing) = rows_of(&self.engine, col.list);
        let find = self.monitor_find[I].read(cx).value().trim().to_string();
        let filter = self.monitor_filter(I);
        let paused = self.monitor_paused(I);
        let gen = self.monitor.gen;
        let cards = self.monitor.cards[I]
            .as_ref()
            .filter(|c| c.gen == gen && c.paused == paused && c.find == find && c.filter == *filter);
        let rows = match cards {
            Some(c) => c.rows.clone(),
            None => {
                // Paused, the cards stay as they were, unless the search or
                // the filters changed under the pointer.
                // Held still, the cards keep their order, but each one as it
                // is now: its market cap and how it moved go on with the
                // trades.
                let kept = self.monitor.shown[I]
                    .as_ref()
                    .filter(|s| paused && s.find == find && s.filter == *filter)
                    .map(|s| Rc::new(self.monitor.refreshed(col.list, &s.rows, rows_in(&held))));
                let rows = match kept {
                    Some(rows) => Some(rows),
                    None => {
                        let rows = rows_in(&held).map(|fetched| Rc::new(self.monitor_rows(I, col, fetched, &find)));
                        self.monitor.shown[I] = rows.as_ref().map(|rows| Shown {
                            find: find.clone(),
                            filter: filter.clone(),
                            rows: Rc::clone(rows),
                        });
                        rows
                    }
                };
                let filter = self.monitor_filter(I).clone();
                self.monitor.cards[I] = Some(Cards { gen, find: find.clone(), filter, paused, rows: rows.clone() });
                rows
            }
        };
        let narrowed = !find.is_empty() || self.monitor_filter(I).is_active();
        self.monitor_column(I, col, rows, failing, narrowed, paused, &p, cx).into_any_element()
    }

    /// Whether column `i` holds still: the pointer is over it, and it
    /// pauses there.
    fn monitor_paused(&self, i: usize) -> bool {
        self.prefs.monitor_pause[i] && self.monitor.hovered[i]
    }

    /// A column's cards: what the tape heard on top, then the board, the
    /// graduated taken out of the first two, those the search and the
    /// filters keep.
    fn monitor_rows(&self, i: usize, col: Column, fetched: &[Row], find: &str) -> Vec<Row> {
        let d = &self.monitor;
        let head: &[Row] = match col.list {
            BoardList::New => &d.live,
            BoardList::Migrated => &d.moved,
            _ => &[],
        };
        // The tape's rows took in their trades as they came; the board's
        // take in those since their fetch.
        let mut ranked: Vec<Cow<Row>> = fetched.iter().map(|r| d.current(r)).collect();
        if col.list == BoardList::Migrating {
            // Highest market cap as it is now first, those without one last:
            // a trade moves its row.
            let mut keyed: Vec<(f64, Cow<Row>)> = ranked
                .into_iter()
                .map(|r| (mcap(&self.engine, &r).unwrap_or(f64::NEG_INFINITY), r))
                .collect();
            keyed.sort_by(|a, b| b.0.total_cmp(&a.0));
            ranked = keyed.into_iter().map(|(_, r)| r).collect();
        }
        let lower = find.to_lowercase();
        let filter = self.monitor_filter(i);
        let now = fmt::now_ms();
        let mut out: Vec<Row> = Vec::with_capacity(ROWS);
        let rows = head.iter().map(Cow::Borrowed).chain(ranked);
        for row in rows {
            let r: &Row = &row;
            let gone = col.list != BoardList::Migrated && d.moved_ids.contains(&r.id);
            if gone || !found(r, find, &lower) || out.iter().any(|x| x.id == r.id) {
                continue;
            }
            if filter.is_active() {
                let (vol, trades) = traded(r, col.window);
                let facts = Facts {
                    platform: r.deploy().map_or("", |d| d.platform.as_str()),
                    mc: mcap(&self.engine, r),
                    vol,
                    liq: r.state.as_ref().and_then(|s| s.liquidity_usd),
                    trades,
                    age_ms: now - when(r),
                    socials: filter.socials
                        && self.links_of(r).is_some_and(|l| l.any()),
                };
                if !filter.keeps(&facts) {
                    continue;
                }
            }
            out.push(row.into_owned());
            if out.len() == ROWS {
                break;
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn monitor_column(
        &self,
        i: usize,
        col: Column,
        rows: Option<Rc<Vec<Row>>>,
        failing: bool,
        narrowed: bool,
        paused: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tape = match col.list {
            BoardList::New => Some(Tape::Deploys),
            BoardList::Migrated => Some(Tape::Migrations),
            _ => None,
        };
        // Live unless the server refused its tape (the plan's caps).
        let refused = tape.as_ref().and_then(|t| self.engine.tape_refusal(t));
        let live = tape.is_some() && refused.is_none();
        let hint = match &refused {
            Some(why) => format!("{}\nLive off: {}", col.hint, fmt::first_line(why)),
            None if failing => format!("{}\nThe board does not answer", col.hint),
            None if live => format!("{}\nLive", col.hint),
            None => format!("{}\nEvery {}s", col.hint, EVERY.as_secs()),
        };
        let narrow = self.monitor.col_w[i] < MONITOR_SEARCH_INLINE_MIN;
        let search_expanded = narrow && self.monitor.search_open[i];
        let state = if refused.is_some() {
            Some(ui::Status::Idle)
        } else if failing {
            Some(ui::Status::Down)
        } else if live {
            Some(ui::Status::Live)
        } else {
            None
        };
        let title = h_flex()
            .id(("col-head", i))
            .flex_none()
            .gap(px(8.))
            .items_center()
            .tip(hint)
            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(col.title))
            .when_some(state, |d, s| d.child(ui::status_dot(s, p)));
        let head = if search_expanded {
            h_flex()
                .h(px(44.))
                .flex_none()
                .px(px(16.))
                .gap(px(10.))
                .items_center()
                .border_b_1()
                .border_color(p.border)
                .child(self.monitor_search_field(i, p, true))
        } else {
            h_flex()
                .h(px(44.))
                .flex_none()
                .px(px(16.))
                .gap(px(4.))
                .items_center()
                .border_b_1()
                .border_color(p.border)
                .child(title)
                .child(div().flex_1())
                .child(self.monitor_pause_button(i, paused, p, cx))
                .child(self.monitor_filter_button(i, p, cx))
                .when(narrow, |d| d.child(self.monitor_search_button(i, p, cx)))
                .when(!narrow, |d| d.child(self.monitor_search_field(i, p, false)))
        };
        let scroll = |list: Div| div().id(("col", i)).size_full().overflow_y_scroll().child(list).into_any_element();
        let body = match rows {
            None => {
                let mut list = v_flex().py(px(4.));
                for k in 0..9 {
                    list = list.child(
                        h_flex()
                            .id(("skeleton", i * 100 + k))
                            .h(px(ROW_H))
                            .px(px(16.))
                            .gap(px(12.))
                            .child(ui::skeleton(FACE, FACE, p).rounded(px(FACE * 0.26)))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap(px(8.))
                                    .child(ui::skeleton(130., 11., p))
                                    .child(ui::skeleton(190., 9., p)),
                            )
                            .child(ui::skeleton(56., 11., p)),
                    );
                }
                scroll(list)
            }
            Some(rows) if rows.is_empty() => scroll(v_flex().child(if narrowed {
                ui::empty("search", "No match", "Nothing here passes the search and the filters.", p)
            } else {
                ui::empty(
                    "radar",
                    "Nothing yet",
                    match col.list {
                        BoardList::New => "Launches show here as they happen.",
                        BoardList::Migrated => "Tokens show here as they move to a pool.",
                        _ => "Tokens close to migrating show here.",
                    },
                    p,
                )
            })),
            // Only the rows on screen are drawn.
            Some(rows) => {
                let p = *p;
                uniform_list(
                    ("rows", i),
                    rows.len(),
                    cx.processor(move |this, range: Range<usize>, _, cx| {
                        range
                            .map(|k| this.token_row(&rows[k], i, col, &p, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .size_full()
                .py(px(4.))
                .into_any_element()
            }
        };
        let view = cx.entity();
        let probe = canvas(
            move |bounds, _, cx| {
                let w = zoom::logical(bounds.size.width);
                view.update(cx, |this, cx| {
                    let col = &mut this.monitor;
                    if (col.col_w[i] - w).abs() <= 0.5 {
                        return;
                    }
                    col.col_w[i] = w;
                    if w >= MONITOR_SEARCH_INLINE_MIN {
                        col.search_open[i] = false;
                    }
                    cx.notify();
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        v_flex()
            .id(("column", i))
            .group("column")
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(strip_slots(i))
            .child(probe)
            // Watched whether it pauses or not: turned on under the pointer,
            // the column pauses at once.
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                this.monitor.hovered[i] = *hovered;
                if this.prefs.monitor_pause[i] {
                    cx.notify();
                }
            }))
            .when(i > 0, |d| d.border_l_1().border_color(p.border))
            .child(head)
            .child(div().flex_1().min_h_0().child(body))
            // Over the rows, and over the columns beside it too.
            .when(self.monitor.filter_open[i], |d| {
                d.child(
                    deferred(div().absolute().top(px(40.)).right(px(12.)).child(self.monitor_filter_panel(i, p, cx)))
                        .with_priority(1),
                )
            })
    }

    /// The search field in the column head. `expanded` fills the head; otherwise
    /// it shares the row up to a cap.
    fn monitor_search_field(&self, i: usize, p: &Palette, expanded: bool) -> impl IntoElement {
        h_flex()
            .id(("search-field", i))
            .when(expanded, |d| d.flex_1().min_w_0())
            .when(!expanded, |d| d.flex_1().min_w(px(70.)).max_w(px(180.)))
            .h(px(26.))
            .px(px(8.))
            .gap(px(6.))
            .items_center()
            .rounded(px(6.))
            .bg(p.wash(0.04))
            .border_1()
            .border_color(p.border_strong)
            .child(ui::icon("search").size(px(13.)).text_color(p.faint))
            .child(div().flex_1().min_w_0().child(Input::new(&self.monitor_find[i]).appearance(false).small()))
    }

    /// In a narrow column, opens the search field across the head.
    fn monitor_search_button(&self, i: usize, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let active = !self.monitor_find[i].read(cx).value().trim().is_empty();
        let hover = p.hover;
        div()
            .id(("search", i))
            .relative()
            .size(px(26.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .when(active, |d| d.bg(p.selected))
            .hover(move |s| s.bg(hover))
            .tip("Search")
            .on_click(cx.listener(move |this, _, window, cx| {
                this.monitor.search_open[i] = true;
                this.monitor.filter_open[i] = false;
                cx.notify();
                this.monitor_find[i].update(cx, |input, cx| input.focus(window, cx));
            }))
            .child(
                ui::icon("search")
                    .size(px(14.))
                    .text_color(if active { p.text } else { p.muted }),
            )
            .when(active, |d| d.child(div().absolute().top(px(3.)).right(px(3.)).child(ui::dot(p.accent))))
    }

    /// The pause button of column `i`'s head: whether the column holds still
    /// under the pointer, lit while it does. Turned off it shows play; with the
    /// pointer over the column it goes red while it pauses, green while not.
    fn monitor_pause_button(&self, i: usize, paused: bool, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let on = self.prefs.monitor_pause[i];
        let hover = p.hover;
        let color = if paused {
            p.text
        } else if on {
            p.muted
        } else {
            p.faint
        };
        let lit = if on { p.danger } else { p.success };
        div()
            .id(("pause", i))
            .size(px(26.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .when(paused, |d| d.bg(p.selected))
            .hover(move |s| s.bg(hover))
            .tip(if on {
                "Pauses under the pointer
Click to keep it live"
            } else {
                "Live under the pointer
Click to pause it there"
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.prefs.monitor_pause[i] = !this.prefs.monitor_pause[i];
                this.prefs.save();
                cx.notify();
            }))
            .child(
                ui::icon(if on { "pause" } else { "play" })
                    .size(px(14.))
                    .text_color(color)
                    .group_hover("column", |s| s.text_color(lit)),
            )
    }

    /// The token's links, once read.
    pub(crate) fn links_of(&self, r: &Row) -> Option<Links> {
        match self.engine.query(&Query::Links(r.id.clone()), Duration::MAX).value.as_deref() {
            Some(Answer::Links(l)) => Some(l.clone()),
            _ => None,
        }
    }

    /// A token's row. Its id is its mint: what moves in the list keeps its
    /// hover, its tooltips and its animations.
    fn token_row(
        &self,
        r: &Row,
        col_ix: usize,
        col: Column,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let facts = self.facts(&r.id, r.token.as_ref());
        let (name, symbol) = (facts.name, facts.symbol);
        let copy = imitates(&r.id, &name, &symbol);
        let (title, sub) = titled(name.clone(), symbol);
        let when = when(r);
        let age = fmt::now_ms() - when;
        let fresh = age < FRESH_MS && col.list != BoardList::Migrating;
        let change = r.changes.as_ref().and_then(|c| c.get(col.window)).copied();
        let (vol, trades) = traded(r, col.window);
        let liq = r.state.as_ref().and_then(|s| s.liquidity_usd);
        let mc = mcap(&self.engine, r);

        // The token's own links, always there, by its age.
        let socials = socials(self.links_of(r).as_ref(), p);

        // The address's, under the pointer only.
        let names = names(title, sub, copy, address_buttons(&r.id, ROW, p), p);

        let traded = vol.is_some() || trades.is_some();
        let figures = h_flex()
            .min_w_0()
            .w_full()
            .gap(px(8.))
            .items_center()
            .overflow_hidden()
            .text_size(px(12.))
            .font_features(tabular())
            .child(
                h_flex()
                    .flex_none()
                    .gap(px(4.))
                    .items_center()
                    .child(
                        div()
                            .text_color(if age < 60_000 { p.success } else { p.muted })
                            .child(fmt::ago(when)),
                    )
                    .child(socials),
            )
            .when(traded, |d| {
                let f = Figures {
                    items: [
                        ("chart-no-axes-column", fmt::opt_usd(vol).into()),
                        ("droplet", fmt::opt_usd(liq).into()),
                        ("arrow-left-right", trades.map_or_else(|| fmt::NONE.into(), fmt::count).into()),
                    ],
                    icon: p.faint,
                    text: p.muted,
                };
                // Sliding in, the row moves under the strip: its figures
                // stay in it till it stands.
                if age < SLIDE.as_millis() as i64 && fresh {
                    d.child(metrics_inline(&f))
                } else {
                    d.child(metrics_strip(col_ix, r.id.clone().into(), f))
                }
            })
            .when(!traded, |d| d.child(div().text_color(p.faint).child("No trades yet")));

        let right = v_flex()
            .flex_none()
            .items_end()
            .gap(px(5.))
            .font_features(tabular())
            .child(
                h_flex()
                    .gap(px(4.))
                    .items_baseline()
                    .child(div().text_size(px(11.)).font_weight(FontWeight::MEDIUM).text_color(p.faint).child("MC"))
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if mc.is_some() { p.text } else { p.faint })
                            .child(fmt::opt_usd(mc)),
                    ),
            )
            .child(ui::change(change.map(|c| c.pct), p).text_size(px(12.)));

        let hover = p.hover;
        let row = r.clone();
        let inner = h_flex()
            .id("row")
            .group(ROW)
            .size_full()
            .px(px(10.))
            .gap(px(12.))
            .items_center()
            .rounded(px(8.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .opens(cx, move |this, behind, window, cx| this.open_row(&row, behind, window, cx))
            .child(self.face_of(r, &name, p))
            .child(v_flex().flex_1().min_w_0().gap(px(5.)).child(names).child(figures))
            .child(right);
        let row = div()
            .id(SharedString::from(r.id.clone()))
            .w_full()
            .h(px(ROW_H))
            .px(px(6.))
            .py(px(1.))
            .child(inner);
        // A launch just heard slides in; the others stand, and ask for no
        // frames (an animation draws its view at every frame till it ends).
        if fresh {
            row.with_animation(
                "in",
                Animation::new(SLIDE).with_easing(ease_out_quint()).with_max_fps(ANIMATION_FPS),
                |d, t| d.opacity(t).pl(px(6. + 14. * (1. - t))),
            )
            .into_any_element()
        } else {
            row.into_any_element()
        }
    }

    /// The picture, faded in once it has come; till then the initials. The
    /// launchpad's flag on its bottom corner; the launchpad, and the venue
    /// it moved to, in the tooltip.
    pub(crate) fn face_of(&self, r: &Row, name: &str, p: &Palette) -> Stateful<Div> {
        let radius = px(FACE * 0.26);
        let picture = self.token_logo(&r.id, name, FACE, p);
        let platform = r.deploy().map_or("", |d| d.platform.as_str());
        let flag = launchpad_flag(platform, FLAG, p);
        let mut launch = place(platform).to_string();
        if let Some(v) = r.migration().and_then(|m| m.venue.as_deref()) {
            launch = format!("{launch}, now on {}", place(v));
        }
        div()
            .id("face")
            .relative()
            .flex_none()
            .size(px(FACE))
            .tip(launch)
            .child(picture)
            // A hairline over the picture's edge, framing the tile.
            .child(div().absolute().inset_0().rounded(radius).border_1().border_color(p.hairline(0.07)))
            .when_some(flag, |d, flag| {
                d.child(div().absolute().right(px(-3.)).bottom(px(-3.)).size(px(FLAG)).child(flag))
            })
    }

    /// Open a board's row, in a tab behind the one on screen or where it
    /// goes: what it knows goes in first, the page follows.
    pub fn open_row(&mut self, r: &Row, behind: bool, window: &mut gpui_kit::Window, cx: &mut Context<Self>) {
        self.engine
            .queries()
            .prime(Query::Token(r.id.clone()), Answer::Market(Box::new(market_of(r))));
        if let Some(d) = r.deploy() {
            self.remember(Recent {
                id: r.id.clone(),
                perp: false,
                name: d.name.clone(),
                symbol: d.symbol.clone(),
            });
        }
        self.go_to(Page::Token(r.id.clone()), behind, window, cx);
    }
}

/// A launchpad's flag, `size` a side: its own icon, else its first letter;
/// none for a launchpad not named.
pub fn launchpad_flag(platform: &str, size: f32, p: &Palette) -> Option<AnyElement> {
    match crate::assets::launchpad(platform) {
        Some((icon, tile)) => Some(
            img(icon)
                .size(px(size))
                .flex_none()
                .object_fit(ObjectFit::Contain)
                .when(tile, |i| i.rounded_full())
                .into_any_element(),
        ),
        None if !platform.is_empty() => Some(
            div()
                .size(px(size))
                .flex_none()
                .rounded_full()
                .bg(p.raised)
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(size * 0.53))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.muted)
                .child(place(platform).chars().take(1).collect::<String>().to_uppercase())
                .into_any_element(),
        ),
        None => None,
    }
}

/// A row's small icon button, washed on hover.
fn icon_button(id: &'static str, icon: &str, label: impl Into<SharedString>, p: &Palette) -> Stateful<Div> {
    icon_frame(id, label, p).child(ui::icon(icon).size(px(12.)).text_color(p.muted))
}

fn icon_frame(id: &'static str, label: impl Into<SharedString>, p: &Palette) -> Stateful<Div> {
    let hover = p.wash(0.1);
    div()
        .id(id)
        .flex_none()
        .size(px(20.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .hover(move |s| s.bg(hover))
        .tip(label.into())
}

/// A row's address, copied: a tick for a moment after, the row left alone.
pub(crate) fn copy_button(mint: &str, p: &Palette) -> Stateful<Div> {
    let mark: SharedString = format!("monitor-copy:{mint}").into();
    let mint = mint.to_string();
    icon_frame("copy", "Copy the address", p)
        .child(ui::copy_icon(ui::copied(&mark), 12., p.muted, p))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            ui::copy(mark.clone(), mint.clone(), window, cx);
        })
}

/// A token's title and the line under it: its symbol over its name, or its
/// name alone where it has no symbol or the two are the same.
pub(crate) fn titled(name: String, symbol: String) -> (String, Option<String>) {
    if symbol.is_empty() {
        (name, None)
    } else {
        let sub = (name != symbol).then_some(name);
        (symbol, sub)
    }
}

/// A token's own links, as its metadata names them: X, its site, Telegram.
pub(crate) fn socials(links: Option<&Links>, p: &Palette) -> Div {
    let mut socials = h_flex().flex_none().gap(px(1.)).my(px(-4.));
    if let Some(m) = links {
        for (id, icon, url) in [("x", "brand-x", &m.twitter), ("web", "globe", &m.website), ("tg", "send", &m.telegram)] {
            if let Some(url) = url {
                socials = socials.child(open_button(id, icon, url.clone(), url.clone(), p));
            }
        }
    }
    socials
}

/// A row's address buttons, copy and search on X, seen while the pointer
/// is over the row of group `row`.
pub(crate) fn address_buttons(mint: &str, row: &'static str, p: &Palette) -> Div {
    h_flex()
        .flex_none()
        .gap(px(2.))
        .opacity(0.)
        .group_hover(row, |s| s.opacity(1.))
        .child(copy_button(mint, p))
        .child(open_button("find", "search", "Search the address on X", format!("https://x.com/search?q={mint}"), p))
}

/// A row's names: its title, the line under it, then `address`.
pub(crate) fn names(title: String, sub: Option<String>, copy: Option<&'static str>, address: Div, p: &Palette) -> Div {
    h_flex()
        .min_w_0()
        .gap(px(6.))
        .items_center()
        .child(
            div()
                .flex_none()
                .max_w(px(140.))
                .truncate()
                .text_size(px(13.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text)
                .child(title),
        )
        .when_some(copy, |d, hub| d.child(not_the_hub(hub, p)))
        .when_some(sub, |d, s| d.child(div().min_w_0().truncate().text_size(px(12.5)).text_color(p.muted).child(s)))
        .child(address)
}

/// The tag of a token that takes a hub's name ([`imitates`]): it is not
/// SOL (or USDC, USDT), whatever its name and logo say.
pub(crate) fn not_the_hub(hub: &'static str, p: &Palette) -> Div {
    ui::badge_tone(format!("Not {hub}"), p.danger)
}

/// A row's link: opened in the browser, the row left alone. Web addresses
/// only: a token's links are its creator's words.
pub(crate) fn open_button(id: &'static str, icon: &str, label: impl Into<SharedString>, url: String, p: &Palette) -> Stateful<Div> {
    icon_button(id, icon, label, p).on_click(move |_, _, cx| {
        cx.stop_propagation();
        if dad_desktop_engine::connection::web_url(&url) {
            cx.open_url(&url);
        }
    })
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::time::Instant;

    use dad_desktop_engine::api::{Change, Changes, MintState, Row, Stats};

    use super::{take, Monitor, Heard};

    fn heard(slot: u64, price_usd: f64, usd: f64, buy: bool) -> Heard {
        Heard {
            signature: format!("sig{slot}"),
            slot: Some(slot),
            time: slot as i64 * 400,
            price_usd,
            liquidity_usd: Some(5_000.),
            usd,
            sol: usd / 100.,
            buy,
            at: Instant::now(),
        }
    }

    fn board_row() -> Row {
        Row {
            id: "M".into(),
            state: Some(MintState {
                price_usd: Some(1.),
                liquidity_usd: Some(1_000.),
                slot: Some(100),
                updated: 40_000,
                ..Default::default()
            }),
            changes: Some(Changes {
                m5: Some(Change { n: 10, pct: 100., vol_sol: 1., vol_usd: 100. }),
                ..Default::default()
            }),
            volume: Some(Stats { trades: 10, vol_usd: 100., buys: Some(6), sells: Some(4), ..Default::default() }),
            ..Default::default()
        }
    }

    #[test]
    fn a_board_row_takes_in_the_trades_after_its_state_only() {
        let mut d = Monitor::default();
        let trades = [heard(99, 0.5, 7., true), heard(100, 0.9, 7., true), heard(101, 1.5, 20., true), heard(102, 2., 30., false)];
        d.heard.insert("M".into(), trades.into_iter().collect::<VecDeque<_>>());
        let r = board_row();
        let now = d.current(&r);
        let s = now.state.as_ref().unwrap();
        assert_eq!(s.price_usd, Some(2.), "the last trade's price");
        assert_eq!(s.liquidity_usd, Some(5_000.));
        assert_eq!(s.slot, Some(102));
        let v = now.volume.as_ref().unwrap();
        assert_eq!((v.trades, v.vol_usd, v.buys, v.sells), (12, 150., Some(7), Some(5)), "slots 99 and 100 were fetched");
        let c = now.changes.as_ref().unwrap().m5.unwrap();
        assert_eq!(c.n, 12);
        // Opened at 0.5 (1.0 was +100%): 2.0 is +300%.
        assert!((c.pct - 300.).abs() < 1e-9, "{}", c.pct);

        // Fetched again with all of them: nothing is counted twice.
        let mut fetched = board_row();
        fetched.state.as_mut().unwrap().slot = Some(102);
        assert!(matches!(d.current(&fetched), std::borrow::Cow::Borrowed(_)));
    }

    #[test]
    fn a_late_trade_counts_but_moves_no_price() {
        let mut r = board_row();
        take(&mut r, &heard(90, 9., 5., true));
        assert_eq!(r.price_usd(), Some(1.));
        assert_eq!(r.volume.as_ref().unwrap().trades, 11);
    }

    #[test]
    fn a_token_never_traded_takes_its_first_trade() {
        let mut r = Row { id: "M".into(), ..Default::default() };
        take(&mut r, &heard(5, 0.25, 12., false));
        assert_eq!(r.price_usd(), Some(0.25));
        let v = r.volume.unwrap();
        assert_eq!((v.trades, v.vol_usd, v.buys, v.sells), (1, 12., Some(0), Some(1)));
    }

    #[test]
    fn a_window_without_trades_opens_at_the_price_before() {
        // A deploy's row: its price, no changes.
        let mut r = board_row();
        r.changes = None;
        take(&mut r, &heard(101, 1.5, 20., true));
        let c = r.changes.as_ref().unwrap();
        for c in [c.m5, c.h1, c.h6, c.h24] {
            let c = c.unwrap();
            assert_eq!((c.n, c.vol_usd), (1, 20.));
            assert!((c.pct - 50.).abs() < 1e-9, "{}", c.pct);
        }
        // A board's row quiet for the last 5m: its 5m opens at 1.5.
        let mut r = board_row();
        let c = r.changes.as_mut().unwrap();
        (c.h1, c.m5) = (c.m5, None);
        take(&mut r, &heard(101, 3., 20., true));
        let c = r.changes.as_ref().unwrap();
        assert!((c.m5.unwrap().pct - 200.).abs() < 1e-9);
        // Opened at 0.5: 3.0 is +500%.
        assert!((c.h1.unwrap().pct - 500.).abs() < 1e-9);
    }
}
