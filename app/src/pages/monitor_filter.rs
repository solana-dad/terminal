//! Monitor's filters, a set a column, kept between runs: the launchpads
//! kept, bounds on the market cap, the volume, the liquidity, the trades
//! and the age, and whether a token must have its links. The bounds are
//! typed as traders type them (`10k`, `$1.5m`; an age as `30`, `2h`).

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::{Deserialize, Serialize};

use crate::pages::monitor::launchpad_flag;
use crate::shell::Desk;
use crate::theme::Palette;
use crate::ui::{self, Size, TipExt as _, Tone};
use crate::zoom::px;

/// The launchpads offered, as the tape names them, and as traders do.
pub const LAUNCHPADS: &[(&str, &str)] = &[
    ("Pumpfun", "Pump.fun"),
    ("Mayhem", "Mayhem"),
    ("LetsBonk", "Bonk"),
    ("Bags", "Bags"),
    ("Believe", "Believe"),
    ("JupiterStudio", "Studio"),
    ("Moonshot", "Moonshot"),
    ("Moonit", "Moonit"),
    ("Heaven", "Heaven"),
    ("Boopfun", "Boop.fun"),
    ("RaydiumLaunchpad", "LaunchLab"),
    ("MeteoraDBC", "Dynamic BC"),
    ("Bonkers", "Bonkers"),
    ("StonkFun", "StonkFun"),
    ("Float", "Float"),
    ("RingsLaunch", "Rings"),
    ("Basket", "Basket"),
    ("Onlymeme", "only.meme"),
    ("Bond", "Bond"),
    ("MachineFun", "Machine.fun"),
    ("PvE", "PvE"),
    ("Tendies", "Tendies"),
    ("Noah", "Noah"),
    ("Memehub", "Memehub"),
    ("Steady", "Steady"),
    ("MethMarkets", "Meth Markets"),
    ("Slwppad", "Slwppad"),
    ("HigherFun", "Higher.fun"),
    ("MemeLand", "MemeLand"),
    ("TechFun", "Tech.fun"),
    ("Commodities", "Commodities"),
    ("Charm", "Charm"),
    ("Axis", "Axis"),
    ("Protocol404", "404 Protocol"),
    ("LaunchOnRise", "Launch on Rise"),
    ("Coinbarrel", "Coinbarrel"),
    ("Coded", "Coded"),
    ("Etchy", "Etchy"),
    ("Hold", "Hold"),
    ("Leash", "Leash"),
    ("TRiX", "TRiX"),
    ("Surge", "Surge"),
    ("Swarms", "Swarms"),
    ("AmericaFun", "America.fun"),
    ("Comet", "Comet"),
    ("Nyraa", "Nyraa"),
    ("Rise", "Rise"),
];

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BoardFilter {
    /// The launchpads kept; none picked keeps them all.
    pub launchpads: Vec<String>,
    pub mc_min: Option<f64>,
    pub mc_max: Option<f64>,
    pub vol_min: Option<f64>,
    pub liq_min: Option<f64>,
    pub tx_min: Option<f64>,
    /// In minutes.
    pub age_max: Option<f64>,
    /// Only tokens with a link: X, a website, Telegram.
    pub socials: bool,
    /// Only tokens with at least one trade on the column's window.
    pub with_trades: bool,
}

/// What a filter reads of a row.
pub struct Facts<'a> {
    pub platform: &'a str,
    pub mc: Option<f64>,
    pub vol: Option<f64>,
    pub liq: Option<f64>,
    pub trades: Option<u64>,
    pub age_ms: i64,
    pub socials: bool,
}

impl BoardFilter {
    pub fn is_active(&self) -> bool {
        *self != BoardFilter::default()
    }

    /// Whether `f` passes. A figure not known fails a bound on it, but for
    /// the volume and the trades, which are none yet.
    pub fn keeps(&self, f: &Facts) -> bool {
        let at_least = |v: Option<f64>, min: Option<f64>| min.is_none_or(|m| v.is_some_and(|v| v >= m));
        (self.launchpads.is_empty() || self.launchpads.iter().any(|l| l == f.platform))
            && at_least(f.mc, self.mc_min)
            && self.mc_max.is_none_or(|m| f.mc.is_some_and(|v| v <= m))
            && at_least(Some(f.vol.unwrap_or(0.)), self.vol_min)
            && at_least(f.liq, self.liq_min)
            && at_least(Some(f.trades.unwrap_or(0) as f64), self.tx_min)
            && self.age_max.is_none_or(|m| f.age_ms as f64 <= m * 60_000.)
            && (!self.socials || f.socials)
            && (!self.with_trades || f.trades.is_some_and(|n| n > 0))
    }
}

/// A bound of the filter, typed in a field of its own.
#[derive(Clone, Copy, PartialEq)]
pub enum Bound {
    McMin,
    McMax,
    VolMin,
    LiqMin,
    TxMin,
    AgeMax,
}

pub const BOUNDS: usize = 6;

impl Bound {
    pub const ALL: [Bound; BOUNDS] = [Bound::McMin, Bound::McMax, Bound::VolMin, Bound::LiqMin, Bound::TxMin, Bound::AgeMax];

    pub fn label(self) -> &'static str {
        match self {
            Bound::McMin => "Market cap from",
            Bound::McMax => "Market cap to",
            Bound::VolMin => "Volume from",
            Bound::LiqMin => "Liquidity from",
            Bound::TxMin => "Trades from",
            Bound::AgeMax => "Age up to",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Bound::McMin | Bound::VolMin => "$10k",
            Bound::McMax => "$1m",
            Bound::LiqMin => "$5k",
            Bound::TxMin => "50",
            Bound::AgeMax => "30m, 2h",
        }
    }

    pub fn get(self, f: &BoardFilter) -> Option<f64> {
        match self {
            Bound::McMin => f.mc_min,
            Bound::McMax => f.mc_max,
            Bound::VolMin => f.vol_min,
            Bound::LiqMin => f.liq_min,
            Bound::TxMin => f.tx_min,
            Bound::AgeMax => f.age_max,
        }
    }

    pub fn set(self, f: &mut BoardFilter, v: Option<f64>) {
        *match self {
            Bound::McMin => &mut f.mc_min,
            Bound::McMax => &mut f.mc_max,
            Bound::VolMin => &mut f.vol_min,
            Bound::LiqMin => &mut f.liq_min,
            Bound::TxMin => &mut f.tx_min,
            Bound::AgeMax => &mut f.age_max,
        } = v;
    }

    /// The field's words as a bound: an age in minutes, else a figure.
    pub fn parse(self, s: &str) -> Option<f64> {
        if self == Bound::AgeMax {
            parse_age(s)
        } else {
            parse_figure(s)
        }
    }

    /// The bound as its field shows it again.
    pub fn text(self, v: f64) -> String {
        if self == Bound::AgeMax {
            if v >= 60. && v % 60. == 0. {
                format!("{}h", trim(v / 60.))
            } else {
                format!("{}m", trim(v))
            }
        } else if v >= 1e9 {
            format!("{}b", trim(v / 1e9))
        } else if v >= 1e6 {
            format!("{}m", trim(v / 1e6))
        } else if v >= 1e3 {
            format!("{}k", trim(v / 1e3))
        } else {
            trim(v)
        }
    }
}

fn trim(v: f64) -> String {
    let s = format!("{v:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// `10k`, `$1.5m`, `2,500`: a figure, never below zero.
pub fn parse_figure(s: &str) -> Option<f64> {
    let s: String = s
        .chars()
        .filter(|c| !matches!(c, '$' | ',' | '_' | ' '))
        .collect::<String>()
        .to_ascii_lowercase();
    let (num, mul) = match s.chars().last()? {
        'k' => (&s[..s.len() - 1], 1e3),
        'm' => (&s[..s.len() - 1], 1e6),
        'b' => (&s[..s.len() - 1], 1e9),
        _ => (s.as_str(), 1.),
    };
    num.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.).map(|v| v * mul)
}

/// `30`, `30m`, `45s`, `2h`, `1d`: in minutes.
pub fn parse_age(s: &str) -> Option<f64> {
    let s = s.trim().to_ascii_lowercase();
    let (num, mul) = match s.chars().last()? {
        's' => (&s[..s.len() - 1], 1. / 60.),
        'm' => (&s[..s.len() - 1], 1.),
        'h' => (&s[..s.len() - 1], 60.),
        'd' => (&s[..s.len() - 1], 1_440.),
        _ => (s.as_str(), 1.),
    };
    num.trim().parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.).map(|v| v * mul)
}

impl Desk {
    /// Column `i`'s filters, what its bounds' fields say.
    pub fn monitor_filter(&self, i: usize) -> &BoardFilter {
        &self.prefs.monitor_filters[i]
    }

    /// A bound's field changed: the filter reads it at once.
    pub fn monitor_bound_typed(&mut self, i: usize, b: usize, cx: &mut Context<Self>) {
        let bound = Bound::ALL[b];
        let v = bound.parse(&self.monitor_bounds[i][b].read(cx).value());
        bound.set(&mut self.prefs.monitor_filters[i], v);
        cx.notify();
    }

    /// The filter button of column `i`'s head: lit while a filter is on.
    pub fn monitor_filter_button(&self, i: usize, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let (open, active) = (self.monitor.filter_open[i], self.monitor_filter(i).is_active());
        let hover = p.hover;
        let button = div()
            .id(("filters", i))
            .relative()
            .size(px(26.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .when(open, |d| d.bg(p.selected))
            .when(!open, |d| d.hover(move |s| s.bg(hover)))
            .on_hover(cx.listener(move |this, hot: &bool, _, _| this.monitor.filter_hot[i] = *hot))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.monitor.filter_open[i] = !this.monitor.filter_open[i];
                if this.monitor.filter_open[i] {
                    this.monitor.search_open[i] = false;
                }
                cx.notify();
            }))
            .child(
                ui::icon("sliders-horizontal")
                    .size(px(14.))
                    .text_color(if active || open { p.text } else { p.muted }),
            )
            .when(active, |d| d.child(div().absolute().top(px(3.)).right(px(3.)).child(ui::dot(p.accent))));
        // The button's own hover is taken: the tooltip hangs on a wrapper.
        div().id(("filters-tip", i)).flex_none().tip("Filters").child(button)
    }

    /// Column `i`'s filters, a popup under its head while open; a press
    /// outside it closes it.
    pub fn monitor_filter_panel(&self, i: usize, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let f = self.monitor_filter(i).clone();
        let label = |text: &'static str| ui::field_label(text, p);

        let mut pads = h_flex().flex_wrap().gap(px(4.));
        for (k, (value, name)) in LAUNCHPADS.iter().enumerate() {
            let on = f.launchpads.iter().any(|l| l == value);
            let hover = p.hover;
            pads = pads.child(
                div()
                    .id(("pad", i * 100 + k))
                    .h(px(24.))
                    .pl(px(5.))
                    .pr(px(8.))
                    .flex()
                    .gap(px(6.))
                    .items_center()
                    .rounded(px(4.))
                    .border_1()
                    .text_size(px(12.))
                    .cursor_pointer()
                    .when(on, |d| d.bg(p.accent_wash).border_color(p.accent.opacity(0.35)).text_color(p.text))
                    .when(!on, |d| d.border_color(p.border).text_color(p.muted).hover(move |s| s.bg(hover)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let pads = &mut this.prefs.monitor_filters[i].launchpads;
                        if let Some(at) = pads.iter().position(|l| l == value) {
                            pads.remove(at);
                        } else {
                            pads.push(value.to_string());
                        }
                        this.prefs.save();
                        cx.notify();
                    }))
                    .children(launchpad_flag(value, 13., p))
                    .child(*name),
            );
        }

        let field = |b: usize| {
            v_flex().flex_1().min_w_0().gap(px(4.)).child(label(Bound::ALL[b].label())).child(
                h_flex()
                    .h(px(28.))
                    .px(px(8.))
                    .items_center()
                    .rounded(px(6.))
                    .bg(p.wash(0.04))
                    .border_1()
                    .border_color(p.border_strong)
                    .child(div().flex_1().min_w_0().child(Input::new(&self.monitor_bounds[i][b]).appearance(false).small())),
            )
        };
        let mut bounds = v_flex().gap(px(8.));
        for pair in [[0, 1], [2, 3], [4, 5]] {
            bounds = bounds.child(h_flex().gap(px(8.)).child(field(pair[0])).child(field(pair[1])));
        }

        let toggle = |id: &'static str, on: bool, label: &'static str, flip: fn(&mut BoardFilter)| {
            h_flex()
                .id((id, i))
                .gap(px(8.))
                .items_center()
                .cursor_pointer()
                .text_size(px(12.5))
                .text_color(if on { p.text } else { p.muted })
                .on_click(cx.listener(move |this, _, _, cx| {
                    flip(&mut this.prefs.monitor_filters[i]);
                    this.prefs.save();
                    cx.notify();
                }))
                .child(ui::check(on, p))
                .child(label)
        };
        let toggles = h_flex()
            .flex_wrap()
            .gap_x(px(16.))
            .gap_y(px(6.))
            .child(toggle("socials", f.socials, "With links only", |f| f.socials = !f.socials))
            .child(toggle("with-trades", f.with_trades, "With trades only", |f| f.with_trades = !f.with_trades));
        let reset = ui::button_sized(("reset", i), "Reset", Tone::Quiet, Size::Xs, p, f.is_active())
            .when(f.is_active(), |d| d.on_click(cx.listener(move |this, _, window, cx| this.monitor_filter_reset(i, window, cx))));

        let view = cx.entity();
        v_flex()
            .id(("filter-panel", i))
            .w(px(340.))
            .p(px(14.))
            .gap(px(14.))
            .rounded(px(8.))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.overlay)
            .shadow(vec![BoxShadow {
                color: hsla(0., 0., 0., if p.dark { 0.40 } else { 0.10 }),
                offset: point(px(0.), px(8.)),
                blur_radius: px(24.),
                spread_radius: px(0.),
                inset: false,
            }])
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(move |_, _, cx| {
                view.update(cx, |this, cx| {
                    if !this.monitor.filter_hot[i] {
                        this.monitor.filter_open[i] = false;
                        cx.notify();
                    }
                })
            })
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(p.text).child("Filters"))
                    .child(reset),
            )
            .child(v_flex().gap(px(6.)).child(label("Launchpad")).child(pads))
            .child(bounds)
            .child(ui::separator(p))
            .child(toggles)
    }

    fn monitor_filter_reset(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.prefs.monitor_filters[i] = BoardFilter::default();
        self.prefs.save();
        for input in &self.monitor_bounds[i] {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        cx.notify();
    }
}

/// The bounds' fields of the three columns, filled with what was kept.
pub fn bound_inputs(
    filters: &[BoardFilter; 3],
    window: &mut Window,
    cx: &mut Context<Desk>,
) -> [[Entity<InputState>; BOUNDS]; 3] {
    std::array::from_fn(|i| {
        std::array::from_fn(|b| {
            let bound = Bound::ALL[b];
            let value = bound.get(&filters[i]).map(|v| bound.text(v)).unwrap_or_default();
            cx.new(|cx| InputState::new(window, cx).placeholder(bound.hint()).default_value(value))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::{parse_age, parse_figure, BoardFilter, Bound, Facts};

    #[test]
    fn figures_read_as_traders_type_them() {
        assert_eq!(parse_figure("10k"), Some(10_000.));
        assert_eq!(parse_figure(" $1.5M "), Some(1_500_000.));
        assert_eq!(parse_figure("2,500"), Some(2_500.));
        assert_eq!(parse_figure(""), None);
        assert_eq!(parse_figure("-3"), None);
        assert_eq!(parse_age("2h"), Some(120.));
        assert_eq!(parse_age("30"), Some(30.));
        assert_eq!(parse_age("90s"), Some(1.5));
        assert_eq!(Bound::McMin.text(1_500_000.), "1.5m");
        assert_eq!(Bound::AgeMax.text(120.), "2h");
        assert_eq!(Bound::AgeMax.text(45.), "45m");
    }

    #[test]
    fn a_filter_keeps_what_passes_its_bounds() {
        let row = Facts {
            platform: "Pumpfun",
            mc: Some(20_000.),
            vol: None,
            liq: Some(8_000.),
            trades: Some(3),
            age_ms: 90_000,
            socials: false,
        };
        assert!(BoardFilter::default().keeps(&row));
        let f = |edit: fn(&mut BoardFilter)| {
            let mut f = BoardFilter::default();
            edit(&mut f);
            f.keeps(&row)
        };
        assert!(f(|f| f.launchpads = vec!["Pumpfun".into()]));
        assert!(!f(|f| f.launchpads = vec!["Bags".into()]));
        assert!(f(|f| f.mc_min = Some(10_000.)));
        assert!(!f(|f| f.mc_max = Some(10_000.)));
        assert!(!f(|f| f.vol_min = Some(1.)), "no volume yet is none");
        assert!(f(|f| f.tx_min = Some(3.)));
        assert!(f(|f| f.age_max = Some(2.)));
        assert!(!f(|f| f.age_max = Some(1.)));
        assert!(!f(|f| f.socials = true));
        assert!(f(|f| f.with_trades = true));
        assert!(!f(|f| {
            f.with_trades = true;
            f.tx_min = Some(10.);
        }));
    }
}
