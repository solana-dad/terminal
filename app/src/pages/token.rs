//! **A token's desk** (`/m/:mint` in the old app): its head, the chart
//! over the trades, and on the right the order panel and what is known of
//! the token. `getMarket` every 30 s, `getCandles` every 10 s, `getTrades`
//! every 30 s, and `tradeSubscribe {mints: [mint]}` for what happens in
//! between: the price, the last candle, the feed.
//!
//! The feed under the chart: the market's trades, the vault's wallets' own
//! (Mine), and its top traders. Its columns give way to its width, least
//! needed first; a trade just heard lights its row a moment; and while the
//! pointer is over the rows they hold still, the newer waiting above them.
//! A trader opens their wallet's page (`wallet.rs`).

use std::collections::{HashSet, VecDeque};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dad_desktop_engine::api::{Answer, Market, Row, Trade, TraderAgg};
use dad_desktop_engine::{hub_of, imitates, Address, Engine, Link, Query, Snapshot, Tape};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit::component::input::Input;
use gpui_kit::component::{h_flex, v_flex, Sizable as _};

use crate::carousel::carousel;
use crate::chart::{ChartInput, ChartView};
use crate::nav::Page;
use crate::pages::monitor::{launchpad_flag, not_the_hub, open_button, place, take, Heard};
use crate::prefs::Recent;
use crate::shell::{pick, Desk};
use crate::theme::{Pal, Palette};
use crate::ui::{self, tabular, TipExt as _};
use crate::{assets, fmt};
use crate::zoom::{self, px};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Feed {
    #[default]
    Trades,
    Mine,
    Top,
}

/// Trades kept from the tape.
const LIVE: usize = 300;
/// How long a trade just heard lights its row.
const FRESH: Duration = Duration::from_millis(1600);
/// Trades kept for the head's numbers: those since the market's last fetch,
/// 30 s ago at most.
const HEARD_KEPT: usize = 4096;

#[derive(Default)]
pub struct TokenDesk {
    pub mint: String,
    /// The tape's trades of this mint, newest first.
    pub live: Vec<Trade>,
    seq: u64,
    /// The chart, opened once the token's age is known (a young token
    /// opens on one-second bars).
    pub chart: Option<Entity<ChartView>>,
    pub feed: Feed,
    /// Only this wallet's trades.
    pub filter: Option<String>,
    /// The wallet search's field is open next to the tabs, not only its icon.
    pub search_open: bool,
    remembered: bool,
    /// The tape read once: what it brings after is heard, not history.
    primed: bool,
    /// The trades heard on the tape a moment ago, and when.
    heard: Vec<(String, Instant)>,
    /// The trades heard lately, oldest first: the market's volume, trades
    /// and liquidity take in those after its state, as the boards' rows do.
    tape: VecDeque<Heard>,
    /// The feed's width as last laid out: which columns fit.
    feed_w: f32,
    /// While the pointer is over the rows: the newest trade shown then.
    paused: Option<i64>,
    /// The newest trade the feed showed.
    newest: i64,
}

impl TokenDesk {
    pub fn open(mint: String) -> TokenDesk {
        TokenDesk {
            mint,
            ..TokenDesk::default()
        }
    }

    pub fn tick(&mut self, engine: &Engine, mint: &str) {
        let (events, seq) = engine.tape(&Tape::Trades(vec![mint.to_string()]), self.seq);
        self.seq = seq;
        for e in events {
            let t = e.trade();
            if t.signature.is_empty() || self.live.iter().any(|x| x.signature == t.signature) {
                continue;
            }
            if self.primed {
                self.heard.push((t.signature.clone(), Instant::now()));
            }
            if self.tape.len() == HEARD_KEPT {
                self.tape.pop_front();
            }
            self.tape.push_back(Heard::of(&e));
            self.live.insert(0, t);
        }
        self.primed = true;
        self.live.truncate(LIVE);
        self.heard.retain(|(_, at)| at.elapsed() < FRESH);
    }

    /// Whether a row is still lit: the feed is drawn again until none is.
    pub fn lit(&self) -> bool {
        !self.heard.is_empty()
    }

    /// How lit a trade's row is, from one as it is heard to nothing.
    fn glow(&self, signature: &str) -> f32 {
        self.heard
            .iter()
            .find(|(s, _)| s == signature)
            .map_or(0., |(_, at)| 1. - at.elapsed().as_secs_f32() / FRESH.as_secs_f32())
            .max(0.)
    }

    /// The pointer left the rows, or the desk was opened again.
    pub fn resume(&mut self) {
        self.paused = None;
    }

    /// The market held with the trades heard since its state was read: its
    /// price, liquidity, volume and trades, in every window. The next fetch
    /// counts those, and the ones before its state are not counted twice.
    fn current(&self, held: Option<Arc<Answer>>) -> Option<Arc<Answer>> {
        let now = match held.as_deref() {
            Some(Answer::Market(m)) => {
                let fresh: Vec<&Heard> = self.tape.iter().filter(|h| h.after(m.state.as_ref())).collect();
                if fresh.is_empty() {
                    None
                } else {
                    let mut m = m.clone();
                    let mut row = Row {
                        state: m.state.take(),
                        changes: m.changes.take(),
                        volume: m.volume.take(),
                        ..Row::default()
                    };
                    for h in &fresh {
                        take(&mut row, h);
                        if let Some(s) = m.stats.as_mut() {
                            s.trades += 1;
                            s.vol_usd += h.usd();
                            s.vol_sol = s.vol_sol.map(|v| v + h.sol());
                            s.buys = s.buys.map(|n| n + u64::from(h.is_buy()));
                            s.sells = s.sells.map(|n| n + u64::from(!h.is_buy()));
                        }
                    }
                    m.state = row.state;
                    m.changes = row.changes;
                    m.volume = row.volume;
                    Some(Arc::new(Answer::Market(m)))
                }
            }
            _ => None,
        };
        now.or(held)
    }
}

/// What the desk's parts read of the token (`Desk::token_facts`).
struct TokenFacts {
    held: Option<Arc<Answer>>,
    name: String,
    symbol: String,
    supply: Option<f64>,
}

/// The market in an answer held.
fn market_in(held: &Option<Arc<Answer>>) -> Option<&Market> {
    match held.as_deref() {
        Some(Answer::Market(m)) => Some(m),
        _ => None,
    }
}

impl Desk {
    /// The Transactions tab's wallet search and [`TokenDesk::filter`].
    pub fn token_set_filter(&mut self, wallet: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let text = wallet.as_deref().unwrap_or("").to_string();
        self.token.filter = wallet;
        self.token_find.update(cx, |s, cx| s.set_value(&text, window, cx));
        cx.notify();
    }

    pub fn token_clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.token.search_open = false;
        self.token_set_filter(None, window, cx);
    }

    pub fn token_filter_from_find(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.token_find.read(cx).value().trim().to_string();
        let next = (!raw.is_empty()).then_some(raw);
        if self.token.filter.as_ref() != next.as_ref() {
            self.token.filter = next;
            cx.notify();
        }
    }

    /// The answer held for a market's query: shared with the cache, not
    /// copied at every draw ([`market_in`] reads it).
    fn market(&self, q: &Query, every: Duration) -> Option<Arc<Answer>> {
        self.engine.query(q, every).value
    }

    fn supply_of(&self, mint: &str, m: Option<&Market>) -> Option<f64> {
        if let Some(s) = m.and_then(|m| m.token.as_ref()).and_then(|t| t.supply()) {
            return Some(s);
        }
        match self
            .engine
            .query(&Query::Supply(mint.to_string()), Duration::from_secs(300))
            .value
            .as_deref()
        {
            Some(Answer::Supply(s)) => Some(*s),
            _ => None,
        }
    }

    /// What every part of the desk reads of the token: the market held, its
    /// name and symbol, its supply.
    fn token_facts(&self, mint: &str) -> TokenFacts {
        let held = self.market(&Query::Token(mint.to_string()), Duration::from_secs(30));
        // The trades heard since its fetch, in its volume and its trades.
        let held = if self.token.mint == mint { self.token.current(held) } else { held };
        let m = market_in(&held);
        let facts = self.facts(mint, m.and_then(|m| m.token.as_ref()));
        let symbol = Some(facts.symbol.clone())
            .filter(|s| !s.is_empty())
            .or_else(|| mint.parse().ok().and_then(|a| self.engine.symbol(&a)))
            .unwrap_or_else(|| mint.chars().take(4).collect());
        let supply = facts.supply.or_else(|| self.supply_of(mint, m));
        TokenFacts { held, name: facts.name, symbol, supply }
    }

    /// A token's symbol, as its desk shows it.
    pub fn token_symbol(&self, mint: &str) -> String {
        self.token_facts(mint).symbol
    }

    /// What a token's tab shows (`tabs.rs`): its name, its symbol, and its
    /// market cap at the price the tape last heard, else the market's.
    pub fn token_tab_facts(&self, mint: &str, live_usd: Option<f64>) -> (String, String, Option<f64>) {
        let TokenFacts { held, name, symbol, supply } = self.token_facts(mint);
        let price_usd = live_usd.or_else(|| market_in(&held).and_then(|m| m.state.as_ref()).and_then(|s| s.price_usd));
        (name, symbol, fmt::mcap(price_usd, supply))
    }

    /// A token's name, once its market is known: none for an address that
    /// is not a token's, or not yet answered (the clipboard's, `tabs.rs`).
    pub fn token_known(&self, mint: &str) -> Option<String> {
        let held = self.market(&Query::Token(mint.to_string()), Duration::from_secs(30));
        let m = market_in(&held)?;
        Some(self.facts(mint, m.token.as_ref()).name)
    }

    /// The desk: its head, the chart (kept as drawn till it changes), and
    /// the feed and the rail, each a part of its own (`section.rs`).
    pub fn token_view(&mut self, mint: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.pal();
        let TokenFacts { held, name, symbol, .. } = self.token_facts(mint);
        let m = market_in(&held);
        let deploy = m.and_then(|m| m.deploy());
        if !self.token.remembered && m.is_some() {
            self.token.remembered = true;
            self.remember(Recent {
                id: mint.to_string(),
                perp: false,
                name,
                symbol: symbol.clone(),
            });
        }
        // SOL, USDC and USDT are the quote side of every market: the server
        // keeps no candles of their own.
        let hub = hub_of(mint);
        if self.token.chart.is_none() && m.is_some() && hub.is_none() {
            let young = deploy.as_ref().is_some_and(|d| fmt::now_ms() - d.time < 30 * 60_000);
            let (market, sym) = (mint.to_string(), symbol.clone());
            let res = if young { "1S" } else { "1" };
            self.token.chart = Some(cx.new(|cx| ChartView::new(market, None, sym, res, cx)));
        }
        if let Some(view) = &self.token.chart {
            view.update(cx, |v, _| v.set_symbol(&symbol));
        }

        let head = self.part("token-head", Desk::token_head_part, cx);
        let chart = v_flex()
            .h(relative(0.58))
            .min_h(px(300.))
            .border_b_1()
            .border_color(p.border)
            .child(match (&self.token.chart, hub) {
                (_, Some(hub)) => v_flex()
                    .size_full()
                    .justify_center()
                    .child(ui::empty(
                        "chart-candlestick",
                        format!("{hub} has no chart of its own"),
                        format!("{hub} is the other side of every market: its moves are on each token's chart."),
                        &p,
                    ))
                    .into_any_element(),
                (Some(view), None) => view.clone().cached(StyleRefinement::default().size_full()).into_any_element(),
                (None, None) => v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap(px(10.))
                    .child(ui::icon("chart-candlestick").size(px(20.)).text_color(p.faint))
                    .child(div().text_size(px(12.)).text_color(p.muted).child("Loading the market…"))
                    .into_any_element(),
            });
        let feed = self.section(
            "token-feed",
            StyleRefinement::default().flex_1().min_h_0().w_full(),
            Desk::token_feed_section,
            cx,
        );
        let rail = self.section(
            "token-rail",
            StyleRefinement::default().w(px(ui::RAIL_W)).flex_none().h_full(),
            Desk::token_rail_section,
            cx,
        );

        v_flex()
            .size_full()
            .child(head)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(chart)
                            .child(feed),
                    )
                    .child(rail),
            )
    }

    /// The head, as a part of its own: drawn with the desk, its hovers its own.
    fn token_head_part(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Page::Token(mint) = self.page().clone() else { return Empty.into_any_element() };
        let p = cx.pal();
        let TokenFacts { held, name, symbol, supply } = self.token_facts(&mint);
        let m = market_in(&held);
        let price_usd = self
            .token
            .live
            .first()
            .map(|t| t.price_usd)
            .filter(|p| *p > 0.)
            .or_else(|| m.and_then(|m| m.state.as_ref()).and_then(|s| s.price_usd));
        self.token_head(&mint, &name, &symbol, m, price_usd, supply, &p).into_any_element()
    }

    /// The feed under the chart, as a part of its own.
    fn token_feed_section(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Page::Token(mint) = self.page().clone() else { return Empty.into_any_element() };
        let p = cx.pal();
        let TokenFacts { supply, symbol, .. } = self.token_facts(&mint);
        self.token_feed(&mint, supply, &symbol, &p, window, cx).into_any_element()
    }

    /// The order panel and what is known of the token, as a part of its own.
    fn token_rail_section(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Page::Token(mint) = self.page().clone() else { return Empty.into_any_element() };
        let p = cx.pal();
        let TokenFacts { held, symbol, .. } = self.token_facts(&mint);
        let panel = self.trade_panel(&mint, &symbol, window, cx);
        let changes = self.token_changes(market_in(&held), &p);
        let info = self.token_info(&mint, market_in(&held), &p, cx);
        div()
            .id("rail")
            .size_full()
            .overflow_y_scroll()
            .bg(p.shell)
            .border_l_1()
            .border_color(p.border)
            .child(changes)
            .child(v_flex().p(px(12.)).gap(px(12.)).child(panel).child(info))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn token_head(
        &self,
        mint: &str,
        name: &str,
        symbol: &str,
        m: Option<&Market>,
        price_usd: Option<f64>,
        supply: Option<f64>,
        p: &Palette,
    ) -> impl IntoElement {
        let deploy = m.and_then(|m| m.deploy());
        let migrated = m.and_then(|m| m.token.as_ref()).and_then(|t| t.migration.clone());
        let state = m.and_then(|m| m.state.as_ref());
        let day = m.and_then(|m| m.changes.as_ref()).and_then(|c| c.h24);
        let mc = fmt::mcap(price_usd, supply);
        // The token's own links, as the monitor shows them: only the ones it has.
        let mut socials = h_flex().flex_none().gap(px(2.)).my(px(-4.));
        let mut has_socials = false;
        if let Some(Answer::Links(l)) = self.market(&Query::Links(mint.to_string()), Duration::MAX).as_deref() {
            for (id, icon, url) in [("x", "brand-x", &l.twitter), ("web", "globe", &l.website), ("tg", "send", &l.telegram)] {
                if let Some(url) = url {
                    socials = socials.child(open_button(id, icon, url.clone(), url.clone(), p));
                    has_socials = true;
                }
            }
        }
        let status = match (&migrated, deploy) {
            (Some(mg), _) => Some(ui::badge_tone("Migrated", p.success).into_any_element()).map(|b| {
                div()
                    .id("migrated")
                    .tip(format!(
                        "Trading on {}",
                        mg.venue.clone().unwrap_or_else(|| "an AMM pool".into())
                    ))
                    .child(b)
                    .into_any_element()
            }),
            (None, Some(_)) => Some(ui::badge_tone("Bonding", p.warning).into_any_element()),
            _ => None,
        };
        // The headline: the market cap, the day's move beside it.
        let headline = v_flex()
            .flex_none()
            .items_end()
            .gap(px(2.))
            .child(div().text_size(px(12.)).text_color(p.muted).whitespace_nowrap().child("Market cap"))
            .child(
                h_flex()
                    .gap(px(8.))
                    .items_baseline()
                    .font_features(tabular())
                    .child(
                        div()
                            .text_size(px(20.))
                            .line_height(px(24.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if mc.is_some() { p.text } else { p.faint })
                            .whitespace_nowrap()
                            .child(fmt::opt_usd(mc)),
                    )
                    .when_some(day.map(|c| c.pct), |d, pct| {
                        d.child(
                            div()
                                .id("head-day")
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .tip("The price's change over 24 hours")
                                .child(ui::change(Some(pct), p)),
                        )
                    }),
            );
        // A figure the head has not heard yet is a gray bar, not a dash.
        let figure = |label: &'static str, value: Option<String>| match value {
            Some(v) => ui::stat(label, v, None, p).into_any_element(),
            None if m.is_none() => v_flex()
                .gap(px(6.))
                .pb(px(3.))
                .child(div().text_size(px(12.)).text_color(p.muted).whitespace_nowrap().child(label))
                .child(ui::skeleton(48., 12., p))
                .into_any_element(),
            None => ui::stat(label, fmt::NONE, None, p).into_any_element(),
        };
        // A hub's own market is the few pools of two hubs: its liquidity,
        // volume and trades are its markets', not those.
        let own = hub_of(mint).is_none();
        let stats = h_flex()
            .flex_none()
            .gap(px(20.))
            .items_end()
            .child(figure("Price", price_usd.map(fmt::price_usd)))
            .child(figure("Liquidity", state.and_then(|s| s.liquidity_usd).filter(|_| own).map(fmt::usd)))
            .child(figure("Volume 24h", day.filter(|_| own).map(|c| fmt::usd(c.vol_usd))))
            .child(figure("Trades 24h", day.filter(|_| own).map(|c| fmt::count(c.n))))
            .child(figure("Age", deploy.map(|d| fmt::ago(d.time))));
        h_flex()
            .h(px(64.))
            .flex_none()
            .px(px(20.))
            .gap(px(20.))
            .items_center()
            .border_b_1()
            .border_color(p.border)
            .child({
                let platform = deploy.map_or("", |d| d.platform.as_str());
                div()
                    .id("face")
                    .relative()
                    .flex_none()
                    .size(px(40.))
                    .when(!platform.is_empty(), |d| d.tip(place(platform).to_string()))
                    .child(self.token_logo(mint, name, 40., p))
                    .when_some(launchpad_flag(platform, 16., p), |d, flag| {
                        d.child(div().absolute().right(px(-3.)).bottom(px(-3.)).size(px(16.)).child(flag))
                    })
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(5.))
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap(px(8.))
                            .items_baseline()
                            .child(
                                div()
                                    .id("token-name")
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(16.))
                                    .line_height(px(20.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text)
                                    .tip(name.to_string())
                                    .child(name.to_string()),
                            )
                            .when(symbol != name, |d| {
                                d.child(div().flex_none().text_size(px(13.)).text_color(p.muted).child(symbol.to_string()))
                            })
                            .when_some(imitates(mint, name, symbol), |d, hub| {
                                d.child(div().id("not-the-hub").tip(format!("A copy: {hub}'s mint is another")).child(not_the_hub(hub, p)))
                            }),
                    )
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .items_center()
                            .child(ui::copy_key("mint-key", mint, 4, p))
                            .when(has_socials, |d| d.child(ui::vseparator(12., p)).child(socials))
                            .children(status),
                    ),
            )
            .child(headline)
            .child(ui::vseparator(32., p))
            .child(stats)
    }

    /// Feed the token's chart: its candles, the tape's trades, the vault's
    /// wallets' own trades as marks, the launch and the migration, the
    /// market cap's factor (the supply) once known, and SOL's price now.
    pub fn token_chart_tick(&mut self, mint: &str, cx: &mut Context<Self>) {
        let Some(view) = self.token.chart.clone() else { return };
        let held = self.market(&Query::Token(mint.to_string()), Duration::from_secs(30));
        let m = market_in(&held);
        let deploy = m.and_then(|m| m.deploy());
        let supply = self.supply_of(mint, m);
        let (scale, sol_usd) = (supply, self.engine.sol_usd());
        let launched_ms = deploy.map(|d| d.time);
        let migrated = m
            .and_then(|m| m.token.as_ref())
            .and_then(|t| t.migration.as_ref())
            .map(|mg| (mg.time, mg.venue.clone().unwrap_or_else(|| mg.platform.clone())));
        // The query Mine makes too.
        let (mine, _) = self.feed_rows(mint, Some(&self.own_wallets()), 100);
        let engine = self.engine.clone();
        let trades = self.token.live.clone();
        view.update(cx, |v, cx| {
            v.tick(&engine, ChartInput { scale, sol_usd, trades: &trades, mine: &mine, launched_ms, migrated }, cx)
        });
    }

    fn token_feed(
        &mut self,
        mint: &str,
        supply: Option<f64>,
        symbol: &str,
        p: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let feed = self.token.feed;
        let cols = Cols::fit(self.token.feed_w);
        let filter = self.token.filter.clone();
        // The vault's wallets' trades, for Mine and its count: the queries
        // the chart's marks make too.
        let mine = self.feed_rows(mint, Some(&self.own_wallets()), 100);
        let mine_count = Some(mine.0.len()).filter(|n| *n > 0);
        let (mut rows, loading) = match feed {
            Feed::Trades => match filter.as_deref() {
                None => self.feed_rows(mint, None, 60),
                Some(w) if w.parse::<Address>().is_ok() => {
                    let ws = [w.to_string()];
                    self.feed_rows(mint, Some(&ws), 60)
                }
                Some(w) => {
                    let (mut rows, loading) = self.feed_rows(mint, None, 60);
                    rows.retain(|t| wallet_matches(&t.signer, w));
                    (rows, loading)
                }
            },
            Feed::Mine => mine,
            Feed::Top => (Vec::new(), false),
        };
        // Over the rows, they hold still: the newer wait above them.
        let mut waiting = 0;
        if let Some(cut) = self.token.paused.filter(|_| feed != Feed::Top) {
            waiting = rows.iter().take_while(|t| t.time > cut).count();
            rows.drain(..waiting);
        }
        self.token.newest = rows.first().map_or(0, |t| t.time);

        // At the bar's far right: the filters' icon, which opens the wallet field. A
        // whole address filters as a chip, at the right, instead.
        let whole = filter.as_deref().is_some_and(|w| w.parse::<Address>().is_ok());
        let field_open = self.token.search_open || filter.is_some();
        let wallet_search = (feed == Feed::Trades && !whole).then(|| {
            if field_open {
                self.feed_wallet_search(filter.is_some(), p, cx).into_any_element()
            } else {
                self.feed_search_button(p, cx).into_any_element()
            }
        });
        let tabs = ui::tabs(
            "feed",
            vec![
                (Feed::Trades, "Transactions".into(), None),
                (Feed::Mine, "Mine".into(), mine_count.map(|n| n.to_string().into())),
                (Feed::Top, "Top traders".into(), None),
            ],
            &feed,
            p,
            pick(cx, |this, f: &Feed, window, cx| {
                this.token.feed = *f;
                this.token.resume();
                if *f == Feed::Trades {
                    this.token_filter_from_find(window, cx);
                }
                cx.notify();
            }),
        );
        let status = match feed {
            Feed::Top => None,
            _ => match self.engine.tape_refusal(&Tape::Trades(vec![mint.to_string()])) {
                Some(why) => Some(ui::live_off("token-live-off", why, p).into_any_element()),
                None if self.token.paused.is_some() => Some(paused_chip(waiting, p)),
                None => live_chip(&self.status.link, p),
            },
        };
        // A whole address filters as the old chip; anything else is typed in
        // the search.
        let chip = filter.clone().filter(|w| feed == Feed::Trades && w.parse::<Address>().is_ok()).map(|w| {
            let (name, own) = self.trader_name(&w);
            let hover = p.hover;
            let target = w.clone();
            h_flex()
                .id("feed-filter")
                .flex_none()
                .h(px(24.))
                .pl(px(8.))
                .pr(px(6.))
                .gap(px(6.))
                .items_center()
                .rounded(px(6.))
                .bg(p.wash(0.06))
                .text_size(px(12.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .tip("Show everyone's trades")
                .on_click(cx.listener(|this, _, window, cx| this.token_clear_filter(window, cx)))
                .child(trader_dot(&w, own, p))
                .child(div().text_color(p.text).when(!own, |d| d.font_family(assets::MONO).text_size(px(11.5))).child(name))
                .child(
                    div()
                        .id("feed-filter-open")
                        .size(px(18.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .hover(move |s| s.bg(hover))
                        .tip("Open the wallet")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_wallet(target.clone(), cx);
                        }))
                        .child(ui::icon("wallet").size(px(12.)).text_color(p.muted)),
                )
                .child(ui::icon("x").size(px(12.)).text_color(p.muted))
        });
        let bar = h_flex()
            .h_full()
            .px(px(16.))
            .gap(px(12.))
            .items_center()
            .child(tabs)
            .children(status)
            .child(div().flex_1().min_w(px(12.)))
            .children(chip)
            .children(wallet_search);
        // 36 for the tabs, and the hairline under them.
        let bar = carousel("feed-bar", Axis::Horizontal, bar, p.shell, p, window, cx)
            .w_full()
            .h(px(37.))
            .flex_none()
            .border_b_1()
            .border_color(p.border);

        let body = match feed {
            Feed::Top => self.top_traders(mint, p, cx),
            Feed::Trades | Feed::Mine => {
                let empty = if !rows.is_empty() || loading {
                    None
                } else if feed == Feed::Mine && self.dev.wallets.is_empty() {
                    Some(ui::empty("wallet", "No wallet yet", "Your wallets' buys and sells show here.", p).child(
                        ui::button_sized("feed-new-wallet", "New wallet", ui::Tone::Filled, ui::Size::Sm, p, true)
                            .mt(px(10.))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_add(crate::add_wallet::AddKind::New, window, cx)
                            })),
                    ))
                } else if feed == Feed::Mine {
                    Some(ui::empty("wallet", "No trades of yours yet", format!("Your wallets' buys and sells of {symbol} show here."), p))
                } else if filter.is_some() {
                    Some(ui::empty("activity", "No trades from this trader", "Their buys and sells show here.", p))
                } else {
                    Some(ui::empty("activity", "No trades yet", "They show here as they land.", p))
                };
                let summary = (feed == Feed::Mine && !rows.is_empty()).then(|| mine_summary(&rows, cols, p));
                // Nothing to line up: no column heads over an empty list.
                let head = empty.is_none().then(|| feed_head(symbol, cols, p));
                let table = match empty {
                    Some(e) => div().id("feed-list").flex_1().min_h_0().overflow_y_scroll().child(e).into_any_element(),
                    None if rows.is_empty() => skeleton_rows(8, p).into_any_element(),
                    None => self.trade_rows(rows, supply, cols, feed == Feed::Mine, p, cx),
                };
                v_flex()
                    .id("feed-body")
                    .size_full()
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        let newest = this.token.newest;
                        this.token.paused = (*hovered && newest > 0).then_some(newest);
                        cx.notify();
                    }))
                    .children(summary)
                    .children(head)
                    .child(table)
                    .into_any_element()
            }
        };

        // The feed's width, for the columns that fit it.
        let view = cx.entity();
        let probe = canvas(
            move |bounds, window, cx| {
                let w = zoom::logical(bounds.size.width);
                view.update(cx, |this, _| {
                    if (this.token.feed_w - w).abs() > 0.5 {
                        this.token.feed_w = w;
                        window.request_animation_frame();
                    }
                })
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        v_flex()
            .relative()
            .flex_1()
            .min_h_0()
            .child(probe)
            .child(bar)
            .child(div().flex_1().min_h_0().child(body))
    }

    /// The search's icon, by the tabs: it opens the wallet field.
    fn feed_search_button(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let hover = p.hover;
        div()
            .id("feed-search")
            .size(px(24.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .tip("Filter by wallet address")
            .on_click(cx.listener(|this, _, window, cx| {
                this.token.search_open = true;
                cx.notify();
                this.token_find.update(cx, |input, cx| input.focus(window, cx));
            }))
            .child(ui::icon("sliders-horizontal").size(px(13.)).text_color(p.muted))
    }

    fn feed_wallet_search(&self, active: bool, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let hover = p.hover;
        h_flex()
            .id("feed-wallet-search")
            .flex_none()
            .w(px(200.))
            .h(px(24.))
            .pl(px(8.))
            .pr(px(4.))
            .gap(px(6.))
            .items_center()
            .rounded(px(6.))
            .bg(if active { p.selected } else { p.wash(0.06) })
            .border_1()
            .border_color(if active { p.border_strong } else { p.wash(0.) })
            .child(ui::icon("sliders-horizontal").size(px(12.)).text_color(if active { p.text } else { p.faint }))
            .child(div().flex_1().min_w_0().child(Input::new(&self.token_find).appearance(false).small()))
            .when(active, |d| {
                d.child(
                    div()
                        .id("feed-wallet-search-clear")
                        .size(px(18.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .tip("Clear")
                        .on_click(cx.listener(|this, _, window, cx| this.token_clear_filter(window, cx)))
                        .child(ui::icon("x").size(px(12.)).text_color(p.muted)),
                )
            })
    }

    /// The feed's trades, newest first: the tape's, then those of the fetch
    /// it has not heard; only `wallets`' if they are given, a fetch each.
    /// And whether a fetch is still out.
    fn feed_rows(&self, mint: &str, wallets: Option<&[String]>, limit: u32) -> (Vec<Trade>, bool) {
        let ask = |wallet: Option<&String>| Query::Trades { market: Some(mint.to_string()), wallet: wallet.cloned(), kind: None, limit };
        let queries: Vec<Query> = match wallets {
            None => vec![ask(None)],
            Some(ws) => ws.iter().map(|w| ask(Some(w))).collect(),
        };
        let snaps: Vec<Snapshot> = queries.iter().map(|q| self.engine.query(q, Duration::from_secs(30))).collect();
        // Only the rows shown are copied.
        let mut rows: Vec<&Trade> = self.token.live.iter().filter(|t| wallets.is_none_or(|ws| ws.contains(&t.signer))).collect();
        let mut heard: HashSet<&str> = rows.iter().map(|t| t.signature.as_str()).collect();
        for snap in &snaps {
            if let Some(Answer::Trades(t)) = snap.value.as_deref() {
                rows.extend(t.trades.iter().filter(|t| heard.insert(t.signature.as_str())));
            }
        }
        rows.sort_by_key(|t| std::cmp::Reverse(t.time));
        rows.truncate(120);
        (rows.into_iter().cloned().collect(), snaps.iter().any(|s| s.value.is_none()))
    }

    /// The rows, in a list that draws only those on screen.
    fn trade_rows(
        &self,
        rows: Vec<Trade>,
        supply: Option<f64>,
        cols: Cols,
        mine: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (rows, p) = (Rc::new(rows), *p);
        uniform_list(
            "feed-rows",
            rows.len(),
            cx.processor(move |this, range: Range<usize>, _, cx| {
                range.map(|i| this.trade_row(i, &rows[i], supply, cols, mine, &p, cx)).collect::<Vec<_>>()
            }),
        )
        .flex_1()
        .w_full()
        .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn trade_row(
        &self,
        i: usize,
        t: &Trade,
        supply: Option<f64>,
        cols: Cols,
        mine: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let buy = t.is_buy();
        let tone = if buy { p.up() } else { p.down() };
        let spot = t.spot.clone().unwrap_or_default();
        let (who, own) = self.trader_name(&t.signer);
        let glow = self.token.glow(&t.signature);
        let signer = t.signer.clone();
        let wallet = t.signer.clone();
        let url = format!("https://solscan.io/tx/{}", t.signature);
        // The value's bar: a sliver at $10, the cell's width from $10k.
        let weight = ((t.value_usd.max(1.).log10() - 1.) / 3.).clamp(0.12, 1.) as f32;
        let flag = |key: &'static str, name: &str, color: Hsla, label: &'static str| {
            div().id((key, i)).flex_none().tip(label).child(ui::icon(name).size(px(12.)).text_color(color))
        };
        let mut flags = h_flex().flex_none().gap(px(4.));
        if spot.flags.sniper {
            flags = flags.child(flag("sniper", "crosshair", p.warning, "Sniper"));
        }
        if spot.flags.bundle {
            flags = flags.child(flag("bundle", "package", p.muted, "Bundled"));
        }
        if spot.flags.mev {
            flags = flags.child(flag("mev", "bot", p.down(), "MEV bot"));
        }
        if spot.flags.pro {
            flags = flags.child(flag("pro", "star", p.muted, "Pro trader"));
        }
        let cell = |w: f32| div().w(px(w)).flex_none().text_right().whitespace_nowrap();
        let (hover, text) = (p.hover, p.text);
        // A button of the row's end, seen while the pointer is on the row.
        let action = |id: (&'static str, usize), icon: &'static str, tip: &'static str| {
            div()
                .id(id)
                .flex_none()
                .size(px(20.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .opacity(0.)
                .group_hover("feed-row", |s| s.opacity(1.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .tip(tip)
                .child(ui::icon(icon).size(px(12.)).text_color(p.muted))
        };
        h_flex()
            .id(("trade", i))
            .group("feed-row")
            .w_full()
            .h(px(ROW_H))
            .px(px(16.))
            .gap(px(10.))
            .items_center()
            .text_size(px(12.))
            .font_features(tabular())
            .map(|d| match (glow > 0., own && !mine) {
                (true, _) => d.bg(tone.opacity(0.10 * glow)),
                (false, true) => d.bg(p.accent_wash.opacity(0.45)),
                _ => d,
            })
            .hover(move |s| s.bg(hover))
            .child(
                div()
                    .id(("age", i))
                    .w(px(AGE_W))
                    .flex_none()
                    .text_color(p.faint)
                    .tip(fmt::clock(t.time))
                    .child(fmt::ago(t.time)),
            )
            .child(
                div()
                    .w(px(SIDE_W))
                    .flex_none()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tone)
                    .child(if buy { "Buy" } else { "Sell" }),
            )
            .child(
                div()
                    .relative()
                    .w(px(VALUE_W))
                    .h(px(18.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_end()
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right(px(-4.))
                            .w(relative(weight))
                            .rounded(px(2.))
                            .bg(tone.opacity(0.10)),
                    )
                    .child(
                        div()
                            .relative()
                            .text_color(tone)
                            .when(t.value_usd >= 1_000., |d| d.font_weight(FontWeight::MEDIUM))
                            .child(fmt::usd(t.value_usd)),
                    ),
            )
            .when(cols.amount, |d| d.child(cell(AMOUNT_W).text_color(p.text).child(fmt::num(spot.tokens))))
            .when(cols.sol, |d| d.child(cell(SOL_W).text_color(p.muted).child(fmt::sol_bare(spot.sol))))
            .when(cols.mc, |d| {
                d.child(cell(MC_W).text_color(p.muted).child(fmt::opt_usd(fmt::mcap(Some(t.price_usd), supply))))
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .pl(px(8.))
                    .gap(px(6.))
                    .items_center()
                    .child(div().flex_1())
                    .child(action(("trader", i), "wallet", "Open the wallet").on_click(cx.listener(move |this, _, _, cx| this.open_wallet(wallet.clone(), cx))))
                    .child(action(("tx", i), "external-link", "Open the transaction on Solscan").on_click(move |_, _, cx| cx.open_url(&url)))
                    .child(flags)
                    .child(trader_dot(&t.signer, own, p))
                    .child(
                        div()
                            .id(("who", i))
                            .min_w_0()
                            .truncate()
                            .when(!own, |d| d.font_family(assets::MONO).text_size(px(11.5)))
                            .text_color(if own { p.text } else { p.muted })
                            .cursor_pointer()
                            .hover(move |s| s.text_color(text))
                            .tip(format!("{signer}\nclick: only this trader's trades"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.token.feed = Feed::Trades;
                                this.token_set_filter(Some(signer.clone()), window, cx);
                            }))
                            .child(who),
                    ),
            )
            .into_any_element()
    }

    /// The wallets that made the most on the token in the server's window, in
    /// the server's order: their PnL, their volume, and their buys against
    /// their sells.
    fn top_traders(&self, mint: &str, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let held = self.market(&Query::Traders(mint.to_string()), Duration::from_secs(30));
        let traders: Option<&[TraderAgg]> = market_in(&held).map(|m| m.traders.as_deref().unwrap_or_default());
        let w = if self.token.feed_w > 0. { self.token.feed_w } else { f32::MAX };
        let vol = w >= 460.;
        let right = |w: f32, text: &'static str| div().w(px(w)).flex_none().child(ui::th(text, p).w_full().text_right());
        let head = h_flex()
            .flex_none()
            .h(px(30.))
            .px(px(16.))
            .gap(px(12.))
            .items_center()
            .border_b_1()
            .border_color(p.border)
            .child(div().w(px(RANK_W)).flex_none().child(ui::th("#", p).text_right()))
            .child(div().w(px(TRADER_W)).flex_none().child(ui::th("Trader", p)))
            .child(div().flex_1().min_w_0())
            .child(right(TOP_PNL_W, "PnL").id("top-pnl").tip(
                "The window's trades marked to market: sold less bought, plus the tokens left at the last price",
            ))
            .when(vol, |d| d.child(right(TOP_VOL_W, "Volume")))
            .child(right(TOP_TRADES_W, "Buys / sells"));
        let Some(traders) = traders else {
            return v_flex().size_full().child(head).child(skeleton_rows(8, p)).into_any_element();
        };
        if traders.is_empty() {
            return v_flex()
                .size_full()
                .child(head)
                .child(ui::empty("activity", "No traders yet", "The wallets that make the most on it show here.", p))
                .into_any_element();
        }
        let mut list = v_flex().flex_none().py(px(2.)).font_features(tabular());
        // The PnL's bar is on a log scale against the best trader's, so one
        // whale does not flatten the rest.
        let best = traders.iter().map(|t| t.pnl_usd.abs()).fold(0., f64::max);
        for (i, t) in traders.iter().enumerate() {
            let (name, own) = self.trader_name(&t.signer);
            let signer = t.signer.clone();
            let wallet = t.signer.clone();
            let sol = format!("{}{}", if t.pnl_sol > 0. { "+" } else { "" }, fmt::sol(t.pnl_sol));
            let (hover, text) = (p.hover, p.text);
            let tone = p.tone(t.pnl_usd);
            let weight = if best > 0. { ((1. + t.pnl_usd.abs()).ln() / (1. + best).ln()).clamp(0.04, 1.) as f32 } else { 0. };
            let total = (t.buys + t.sells).max(1) as f32;
            let bought = t.buys as f32 / total;
            list = list.child(
                h_flex()
                    .id(("top", i))
                    .group("top-row")
                    .h(px(TOP_ROW_H))
                    .px(px(16.))
                    .gap(px(12.))
                    .items_center()
                    .text_size(px(12.))
                    .when(own, |d| d.bg(p.accent_wash.opacity(0.45)))
                    .hover(move |s| s.bg(hover))
                    .child(
                        div()
                            .w(px(RANK_W))
                            .flex_none()
                            .text_right()
                            .text_color(if i < 3 { p.text } else { p.faint })
                            .when(i < 3, |d| d.font_weight(FontWeight::MEDIUM))
                            .child((i + 1).to_string()),
                    )
                    .child(
                        h_flex()
                            .w(px(TRADER_W))
                            .flex_none()
                            .gap(px(6.))
                            .items_center()
                            .child(
                                div()
                                    .id(("top-who", i))
                                    .min_w_0()
                                    .truncate()
                                    .when(!own, |d| d.font_family(assets::MONO).text_size(px(11.5)))
                                    .text_color(if own { p.text } else { p.muted })
                                    .cursor_pointer()
                                    .hover(move |s| s.text_color(text))
                                    .tip(format!("{signer}\nclick: their trades on this token"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.token.feed = Feed::Trades;
                                        this.token_set_filter(Some(signer.clone()), window, cx);
                                    }))
                                    .child(name),
                            )
                            .child(
                                div()
                                    .id(("top-link", i))
                                    .flex_none()
                                    .size(px(20.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(5.))
                                    .opacity(0.)
                                    .group_hover("top-row", |s| s.opacity(1.))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover))
                                    .tip("Open the wallet")
                                    .on_click(cx.listener(move |this, _, _, cx| this.open_wallet(wallet.clone(), cx)))
                                    .child(ui::icon("wallet").size(px(12.)).text_color(p.muted)),
                            ),
                    )
                    .child(div().flex_1().min_w_0())
                    .child(
                        div()
                            .id(("top-pnl", i))
                            .relative()
                            .w(px(TOP_PNL_W))
                            .h(px(20.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_end()
                            .tip(sol)
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .right(px(-4.))
                                    .w(relative(weight))
                                    .rounded(px(2.))
                                    .bg(tone.opacity(0.10)),
                            )
                            .child(div().relative().text_color(tone).font_weight(FontWeight::MEDIUM).child(fmt::usd_signed(t.pnl_usd, true))),
                    )
                    .when(vol, |d| {
                        d.child(
                            div().w(px(TOP_VOL_W)).flex_none().text_right().text_color(p.muted).child(fmt::usd(t.vol_usd)),
                        )
                    })
                    .child(
                        v_flex()
                            .w(px(TOP_TRADES_W))
                            .flex_none()
                            .items_end()
                            .gap(px(4.))
                            .child(
                                h_flex()
                                    .gap(px(3.))
                                    .child(div().text_color(p.up()).child(fmt::count(t.buys)))
                                    .child(div().text_color(p.faint).child("/"))
                                    .child(div().text_color(p.down()).child(fmt::count(t.sells))),
                            )
                            // Buys against sells, as a share of the trades.
                            .child(
                                h_flex()
                                    .w_full()
                                    .h(px(2.))
                                    .rounded(px(1.))
                                    .overflow_hidden()
                                    .bg(p.down().opacity(0.45))
                                    .child(div().h_full().w(relative(bought)).bg(p.up().opacity(0.7))),
                            ),
                    ),
            );
        }
        v_flex()
            .size_full()
            .child(head)
            .child(div().id("top-list").flex_1().min_h_0().overflow_y_scroll().child(list))
            .into_any_element()
    }

    /// The price's change over each window, above the order panel.
    fn token_changes(&self, m: Option<&Market>, p: &Palette) -> impl IntoElement {
        let changes = m.and_then(|m| m.changes.clone()).unwrap_or_default();
        // Flush to the top of the rail, on its black: only hairlines divide it.
        let mut grid = h_flex().flex_none().border_b_1().border_color(p.border).font_features(tabular());
        let last = dad_desktop_engine::api::Window::ALL.len() - 1;
        for (i, w) in dad_desktop_engine::api::Window::ALL.into_iter().enumerate() {
            let c = changes.get(w);
            grid = grid.child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .py(px(7.))
                    .gap(px(2.))
                    .when(i < last, |d| d.border_r_1().border_color(p.border))
                    .child(div().text_size(px(11.)).text_color(p.faint).child(w.label()))
                    .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).child(ui::change(c.map(|c| c.pct), p))),
            );
        }
        grid
    }

    fn token_info(&self, mint: &str, m: Option<&Market>, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let deploy = m.and_then(|m| m.deploy());
        let migration = m.and_then(|m| m.token.as_ref()).and_then(|t| t.migration.as_ref());
        let state = m.and_then(|m| m.state.as_ref());
        let fact = |k: &str, v: AnyElement| {
            h_flex()
                .h(px(30.))
                .justify_between()
                .items_center()
                .gap(px(12.))
                .text_size(px(12.5))
                .child(div().flex_none().text_color(p.muted).child(k.to_string()))
                .child(div().min_w_0().flex().justify_end().text_color(p.text).child(v))
        };
        let words = |s: String| div().truncate().child(s).into_any_element();
        let mut facts = v_flex()
            .px(px(12.))
            .pt(px(10.))
            .pb(px(6.))
            .rounded(px(8.))
            .border_1()
            .border_color(p.border)
            .bg(p.wash(0.015))
            .child(div().pb(px(4.)).text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(p.text).child("Token"))
            .child(fact("Address", ui::copy_key("fact-mint", mint, 5, p).into_any_element()));
        if let Some(d) = deploy {
            facts = facts
                .child(fact("Creator", self.wallet_link("fact-creator", &d.signer, p, cx).into_any_element()))
                .child(fact("Launchpad", words(place(&d.platform).to_string())))
                .child(fact("Launched", words(format!("{} ago", fmt::ago(d.time)))));
        }
        if let Some(pool) = state.and_then(|s| s.pool.clone()) {
            facts = facts.child(fact("Pool", ui::copy_key("fact-pool", &pool, 5, p).into_any_element()));
        }
        facts = facts.child(fact(
            "Status",
            words(match migration {
                Some(mg) => format!(
                    "Migrated to {} · {} ago",
                    place(mg.venue.as_deref().unwrap_or(&mg.platform)),
                    fmt::ago(mg.time)
                ),
                None if deploy.is_some() => "Bonding curve".into(),
                None => fmt::NONE.into(),
            }),
        ));
        if let Some(v) = state.and_then(|s| s.venue.clone()) {
            facts = facts.child(fact("Last venue", words(place(&v).to_string())));
        }
        if let Some(d) = deploy.filter(|d| d.is_cashback || d.is_holder_reward) {
            let mut r = Vec::new();
            if d.is_cashback {
                r.push("Cashback");
            }
            if d.is_holder_reward {
                r.push("Holder rewards");
            }
            facts = facts.child(fact("Rewards", words(r.join(" · "))));
        }

        facts
    }
}

// ── the feed's pieces ───────────────────────────────────────────────────

fn wallet_matches(signer: &str, filter: &str) -> bool {
    if filter.parse::<Address>().is_ok() {
        signer == filter
    } else {
        let f = filter.to_ascii_lowercase();
        signer.to_ascii_lowercase().contains(&f)
    }
}

/// A trade's row, and its columns as wide as they are drawn.
const ROW_H: f32 = 30.;
const AGE_W: f32 = 40.;
const SIDE_W: f32 = 36.;
const VALUE_W: f32 = 84.;
const AMOUNT_W: f32 = 80.;
const SOL_W: f32 = 64.;
const MC_W: f32 = 72.;
/// A top trader's row.
const TOP_ROW_H: f32 = 38.;
const RANK_W: f32 = 20.;
const TRADER_W: f32 = 132.;
const TOP_PNL_W: f32 = 80.;
const TOP_VOL_W: f32 = 72.;
const TOP_TRADES_W: f32 = 72.;

/// The feed's columns that fit its width: a trade's age, side, value and
/// trader always, then its market cap, its amount and its SOL as the room
/// allows.
#[derive(Clone, Copy)]
struct Cols {
    mc: bool,
    amount: bool,
    sol: bool,
}

impl Cols {
    fn fit(w: f32) -> Cols {
        // Not laid out yet: as wide as it gets.
        let w = if w > 0. { w } else { f32::MAX };
        Cols { mc: w >= 470., amount: w >= 560., sol: w >= 640. }
    }
}

/// Figures of one width, so a column's digits line up.
/// A trader's own colour, of their address: the same trader is the same
/// dot in every row. The vault's wallets are in the accent.
fn trader_dot(signer: &str, own: bool, p: &Palette) -> Div {
    let color = if own { p.accent } else { hsla(fmt::hue(signer), 0.5, if p.dark { 0.62 } else { 0.46 }, 1.) };
    div().size(px(6.)).flex_none().rounded_full().bg(color)
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The trades' head, over the columns that fit.
fn feed_head(symbol: &str, cols: Cols, p: &Palette) -> Div {
    let right = |w: f32, text: String| div().w(px(w)).flex_none().child(ui::th(text, p).w_full().text_right().truncate());
    h_flex()
        .flex_none()
        .h(px(30.))
        .px(px(16.))
        .gap(px(10.))
        .items_center()
        .border_b_1()
        .border_color(p.border)
        .child(div().w(px(AGE_W)).flex_none().child(ui::th("Age", p)))
        .child(div().w(px(SIDE_W)).flex_none().child(ui::th("Side", p)))
        .child(right(VALUE_W, "Value".into()))
        .when(cols.amount, |d| d.child(right(AMOUNT_W, symbol.to_string())))
        .when(cols.sol, |d| d.child(right(SOL_W, "SOL".into())))
        .when(cols.mc, |d| d.child(right(MC_W, "MC".into())))
        .child(div().flex_1().min_w_0().pl(px(8.)).child(ui::th("Trader", p).w_full().text_right()))
}

/// Rows coming: gray bars where their figures will be, fading down.
fn skeleton_rows(n: usize, p: &Palette) -> Div {
    v_flex().flex_none().children((0..n).map(|i| {
        let w = [56., 40., 64., 48.][i % 4];
        h_flex()
            .h(px(ROW_H))
            .px(px(16.))
            .gap(px(10.))
            .items_center()
            .opacity(1. - i as f32 * 0.1)
            .child(div().w(px(AGE_W)).flex_none().child(ui::skeleton(22., 8., p)))
            .child(div().w(px(SIDE_W)).flex_none().child(ui::skeleton(26., 8., p)))
            .child(div().w(px(VALUE_W)).flex_none().flex().justify_end().child(ui::skeleton(w, 8., p)))
            .child(div().flex_1().pl(px(8.)).flex().justify_end().child(ui::skeleton(96., 8., p)))
    }))
}

/// What the vault's wallets' trades here add up to: bought, sold, and the
/// cash they moved, out (+) or in (−).
fn mine_summary(rows: &[Trade], cols: Cols, p: &Palette) -> Div {
    let (mut bought, mut sold, mut buys, mut sells) = (0., 0., 0, 0);
    for t in rows {
        if t.is_buy() {
            bought += t.value_usd;
            buys += 1;
        } else {
            sold += t.value_usd;
            sells += 1;
        }
    }
    let net = sold - bought;
    let cell = |key: &'static str, value: String, sub: Option<String>, color: Hsla| {
        h_flex()
            .id(key)
            .flex_none()
            .gap(px(6.))
            .items_baseline()
            .child(div().text_size(px(11.5)).text_color(p.muted).child(key))
            .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(color).child(value))
            // The counts, while there is room for them.
            .when_some(sub.filter(|_| cols.mc), |d, s| d.child(div().text_size(px(11.5)).text_color(p.faint).child(s)))
    };
    h_flex()
        .flex_none()
        .h(px(32.))
        .px(px(16.))
        .gap(px(20.))
        .items_center()
        .border_b_1()
        .border_color(p.border)
        .font_features(tabular())
        .child(cell("Bought", fmt::usd(bought), Some(plural(buys, "buy", "buys")), p.up()))
        .child(cell("Sold", fmt::usd(sold), Some(plural(sells, "sell", "sells")), p.down()))
        .child(
            cell("Net", fmt::usd_signed(net, true), None, p.tone(net))
                .tip("Sold less bought: what these trades took out (+) or put in (−)"),
        )
}

/// The tape as the feed hears it: nothing while it is live.
fn live_chip(link: &Link, p: &Palette) -> Option<AnyElement> {
    let (status, word, why) = match link {
        Link::Live => return None,
        Link::Connecting => (ui::Status::Degraded, "Connecting", "Reaching the live tape: new trades show once it answers".to_string()),
        Link::Down(e) => (ui::Status::Down, "Offline", format!("The live tape is down: the list is the last fetch, read again every 30 s\n{e}")),
        Link::Polled => (ui::Status::Degraded, "Free", "solana.dad free has no live tape: the list is read again every 30 s. A solana.dad key streams it.".to_string()),
    };
    let chip = h_flex()
        .id("feed-link")
        .flex_none()
        .gap(px(6.))
        .items_center()
        .text_size(px(12.))
        .text_color(p.muted)
        .tip(why)
        .child(ui::status_dot(status, p))
        .child(word)
        .into_any_element();
    Some(chip)
}

/// The rows held still under the pointer, and how many wait above them.
fn paused_chip(waiting: usize, p: &Palette) -> AnyElement {
    let color = if waiting > 0 { p.accent } else { p.muted };
    h_flex()
        .flex_none()
        .h(px(22.))
        .px(px(8.))
        .gap(px(5.))
        .items_center()
        .rounded(px(4.))
        .font_features(tabular())
        .when(waiting > 0, |d| d.bg(p.accent_wash))
        .text_size(px(12.))
        .text_color(color)
        .child(ui::icon("pause").size(px(11.)).text_color(color))
        .child(if waiting > 0 { format!("Paused · {waiting} new") } else { "Paused".into() })
        .into_any_element()
}
