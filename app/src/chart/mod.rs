//! **The chart on the window**: dad-chart's `Chart` (raze-charts' financial
//! widget, ported) painted through [`backend::GpuiBackend`], fed by
//! [`feed::ChartFeed`], and the chrome the widget built in the DOM, in
//! GPUI: the header (intervals, chart type, indicators, undo, the price
//! scale's toggles), the left toolbar (the drawing tools, magnet, stay in
//! drawing mode, hide, remove, fit), the canvas tooltip, the text tool's
//! editor, the legend's buttons, the context menu.
//!
//! The header, the toolbar and the selected drawing's bar keep their
//! buttons' sizes on a small window: each is a [`carousel`] that slides
//! when its buttons do not fit, and the header's menus open under their
//! buttons wherever the header has slid to.
//!
//! The chart takes its input as the DOM gave it to the widget: positions in
//! the canvas' CSS pixels, buttons, wheel deltas (down is positive), key
//! names (`ArrowLeft`, `Escape`).

pub mod backend;
pub mod feed;
pub mod saved;

use std::time::{Duration, Instant};

use dad_chart::chart::Chart;
use dad_chart::core::context::{
    create_chart_context, ChartContextInit, ChartOptions, ChartTypeChangeReason, PriceScaleMode, ThemeColors,
};
use dad_chart::core::theme::build_theme;
use dad_chart::engine::gestures::GestureController;
use dad_chart::engine::interaction::types::{Cursor, DeltaMode, KeyEvent, PointerEvent, PointerType, WheelEvent};
use dad_chart::studies::inputs::StudyInputControl;
use dad_chart::studies::label::{study_instance_label, study_label_tokens, study_short_title};
use dad_chart::studies::registry::builtin_studies;
use dad_chart::studies::types::{StudyInputPrimitive, StudyInputValues, StudyPane};
use dad_chart::types::{ChartStyleName, LibrarySymbolInfo, SidebarToolId, ThemeName, VolumeMode};
use dad_chart::util::time::zone::local_time_zone_id;
use dad_desktop_engine::api::Trade;
use dad_desktop_engine::Engine;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::assets;
use crate::carousel::carousel;
use crate::theme::{Pal, Palette};
use crate::ui::{self, TipExt as _};
use crate::zoom::{self, px};
use backend::GpuiBackend;
use feed::ChartFeed;

/// The intervals in the header; the rest are in its menu.
const FAVORITES: [&str; 7] = ["1S", "1", "5", "15", "60", "240", "1D"];
const HEADER_H: f32 = 34.;
const TOOLBAR_W: f32 = 38.;

/// An interval as the header writes it: `1s`, `5m`, `1h`, `1D`.
pub fn interval_label(res: &str) -> String {
    let (digits, unit) = res.split_at(res.trim_end_matches(char::is_alphabetic).len());
    let n: u64 = digits.parse().unwrap_or(1);
    match unit {
        "S" => format!("{n}s"),
        "D" => format!("{n}D"),
        "W" => format!("{n}W"),
        "M" => format!("{n}M"),
        _ if n >= 60 && n.is_multiple_of(60) => format!("{}h", n / 60),
        _ => format!("{n}m"),
    }
}

fn style_label(s: ChartStyleName) -> &'static str {
    match s {
        ChartStyleName::Candles => "Candles",
        ChartStyleName::Bars => "Bars",
        ChartStyleName::HollowCandles => "Hollow candles",
        ChartStyleName::HeikinAshi => "Heikin Ashi",
        ChartStyleName::Line => "Line",
        ChartStyleName::Area => "Area",
        ChartStyleName::Baseline => "Baseline",
        ChartStyleName::Columns => "Columns",
    }
}

/// The drawing tools, in the toolbar's order.
const TOOLS: [(SidebarToolId, &str); 9] = [
    (SidebarToolId::TrendLine, "Trend line"),
    (SidebarToolId::Ray, "Ray"),
    (SidebarToolId::ExtendedLine, "Extended line"),
    (SidebarToolId::HorizontalLine, "Horizontal line"),
    (SidebarToolId::VerticalLine, "Vertical line"),
    (SidebarToolId::FibRetracement, "Fib retracement"),
    (SidebarToolId::Rectangle, "Rectangle"),
    (SidebarToolId::Measure, "Measure"),
    (SidebarToolId::Text, "Text"),
];

/// A colour as the canvas reads it.
fn css(c: Hsla) -> String {
    let c: Rgba = c.into();
    format!(
        "rgba({},{},{},{})",
        (c.r * 255.).round(),
        (c.g * 255.).round(),
        (c.b * 255.).round(),
        (c.a * 1000.).round() / 1000.
    )
}

/// The chart's colours in the window's palette.
pub fn chart_theme(p: &Palette) -> ThemeColors {
    let mut t = build_theme(Some(if p.dark { ThemeName::Dark } else { ThemeName::Light }), &Default::default());
    t.pane_background = css(p.shell);
    t.scale_background = css(p.shell);
    t.scale_text = css(p.muted);
    t.scale_line = css(p.border);
    t.horz_grid = css(p.border.opacity(0.35));
    t.vert_grid = css(p.border.opacity(0.35));
    t.crosshair = css(p.faint);
    for (up, down) in [(&mut t.candle_up, &mut t.candle_down), (&mut t.border_up, &mut t.border_down), (&mut t.wick_up, &mut t.wick_down)] {
        *up = css(p.up());
        *down = css(p.down());
    }
    t.vol_up = css(p.up().opacity(0.28));
    t.vol_down = css(p.down().opacity(0.28));
    t.drawing_default = Some(css(p.accent));
    t.label_background = Some(css(p.raised));
    t.label_text = Some(css(p.text));
    t
}

/// Enough decimals for the price at hand: four significant digits under a
/// price of one, two above.
fn pricescale_for(price: f64) -> f64 {
    if !(price.is_finite() && price > 0.) {
        return 100.;
    }
    let decimals = if price >= 1. { 2. } else { ((-price.log10()).ceil() + 3.).min(18.) };
    10f64.powf(decimals)
}

/// The menus and panels that can be open over the chart.
#[derive(Debug, Clone, PartialEq)]
enum Menu {
    Intervals,
    Style,
    Indicators,
    /// The context menu, at a point of the canvas.
    Context { x: f32, y: f32 },
    /// A study's settings, by its id.
    StudySettings(String),
}

impl Menu {
    /// The header button a menu opens under, as a slot of `ChartView::anchors`.
    fn anchor(&self) -> Option<usize> {
        match self {
            Menu::Intervals => Some(0),
            Menu::Style => Some(1),
            Menu::Indicators => Some(2),
            Menu::Context { .. } | Menu::StudySettings(_) => None,
        }
    }
}

/// The colours a study or a drawing can take, as TradingView offers them.
const SWATCHES: [&str; 10] =
    ["#2962ff", "#ff9800", "#e91e63", "#4caf50", "#9c27b0", "#00bcd4", "#f44336", "#ffeb3b", "#ffffff", "#787b86"];

/// How often a chart checks whether its layout changed and keeps it.
const SAVE_EVERY: Duration = Duration::from_secs(2);

/// What the page hands the chart each tick.
pub struct ChartInput<'a> {
    /// The dollar price times this is shown (the market cap's factor: the
    /// supply), if known.
    pub scale: Option<f64>,
    /// SOL in dollars now, for a bucket or a trade that carries no rate.
    pub sol_usd: Option<f64>,
    /// The market's trades heard on the tape, newest first.
    pub trades: &'a [Trade],
    /// The active wallet's trades on this market, for the marks.
    pub mine: &'a [Trade],
    /// Launch time and migration (time, venue), for the time axis' badges.
    pub launched_ms: Option<i64>,
    pub migrated: Option<(i64, String)>,
}

pub struct ChartView {
    pub chart: Chart,
    pub feed: ChartFeed,
    symbol: String,
    focus: FocusHandle,
    /// The canvas' bounds in the window, as last laid out.
    canvas: Bounds<Pixels>,
    menu: Option<Menu>,
    /// The header's menu buttons in the window, as last laid out.
    anchors: [Bounds<Pixels>; 3],
    /// The text tool's editor, while one is open.
    editor: Option<(Option<String>, Entity<InputState>)>,
    dark: Option<bool>,
    /// The marks last handed to the chart (their count and last id).
    marks_key: (usize, Option<String>),
    /// The layout as last kept, and when it was last compared.
    saved: String,
    saved_at: Instant,
    /// The number fields of an open study's settings.
    settings_inputs: Vec<(String, Entity<InputState>)>,
    _subs: Vec<Subscription>,
}

impl ChartView {
    /// A chart of `market` (`kind` `Some("perp")` for a perp) opening on
    /// `resolution` (TradingView's spelling: `1S`, `1`, `60`, `1D`).
    pub fn new(
        market: String,
        kind: Option<&'static str>,
        symbol: String,
        resolution: &str,
        cx: &mut Context<Self>,
    ) -> ChartView {
        let p = cx.pal();
        let resolution = resolution.to_string();
        let mut context = create_chart_context(
            ChartContextInit {
                options: ChartOptions { timezone: Some(local_time_zone_id()), ..ChartOptions::default() },
                locale: "en".into(),
                font_family: assets::SANS.into(),
                symbol: symbol.clone(),
                resolution: resolution.clone(),
                theme: chart_theme(&p),
                chart_style: ChartStyleName::Candles,
                volume_mode: VolumeMode::Overlay,
            },
            None,
        );
        dad_chart::core::context::apply_symbol_info(&mut context, Some(symbol_info(&symbol, 1.)));
        let mut chart = Chart::new(context);
        // Each bar opens at the close before, but a bucket without a trade
        // has no bar: nothing is drawn while the market is quiet.
        chart.set_continuous(true);
        chart.set_fill(false);
        chart.apply_layout(&saved::layout_for(&saved::load(), &market));
        let kept = serde_json::to_string(&chart.layout()).unwrap_or_default();
        ChartView {
            chart,
            feed: ChartFeed::new(market, kind, resolution),
            symbol,
            focus: cx.focus_handle(),
            canvas: Bounds::default(),
            menu: None,
            anchors: Default::default(),
            editor: None,
            dark: Some(p.dark),
            marks_key: (0, None),
            saved: kept,
            saved_at: Instant::now(),
            settings_inputs: Vec::new(),
            _subs: Vec::new(),
        }
    }

    /// Keep the layout when it changed: the style, the indicators, the drawings.
    fn keep_layout(&mut self) {
        if self.saved_at.elapsed() < SAVE_EVERY || !self.chart.loaded() || self.chart.gestures.busy() {
            return;
        }
        self.saved_at = Instant::now();
        let layout = self.chart.layout();
        let Ok(json) = serde_json::to_string(&layout) else { return };
        if json != self.saved {
            saved::store(&self.feed.market, &layout);
            self.saved = json;
        }
    }

    /// The market's name as the legend writes it, once it is known.
    pub fn set_symbol(&mut self, symbol: &str) {
        if symbol.is_empty() || symbol == self.symbol {
            return;
        }
        self.symbol = symbol.to_string();
        self.chart.context.symbol = symbol.to_string();
        let last = self.chart.context.bars.last().map_or(1., |b| b.close);
        dad_chart::core::context::apply_symbol_info(&mut self.chart.context, Some(symbol_info(symbol, last)));
        self.chart.context.request_paint();
    }

    /// Fetch, apply the tape, poll the timers; draw again when the chart asks.
    pub fn tick(&mut self, engine: &Engine, input: ChartInput<'_>, cx: &mut Context<Self>) {
        self.feed.sol_usd = input.sol_usd;
        if let Some(scale) = input.scale {
            self.feed.set_scale(&mut self.chart, scale);
        }
        self.feed.tick(engine, &mut self.chart);
        self.feed.live(&mut self.chart, input.trades);
        // The symbol's precision follows the prices at hand: a switch between
        // price and market cap, or a token that runs, changes their size.
        if let Some(last) = self.chart.context.bars.last().map(|b| b.close) {
            let pricescale = pricescale_for(last);
            if self.chart.context.symbol_info.as_ref().is_none_or(|i| i.pricescale != pricescale) {
                let info = symbol_info(&self.symbol, last);
                dad_chart::core::context::apply_symbol_info(&mut self.chart.context, Some(info));
                self.chart.context.request_paint();
            }
        }
        let key = (input.mine.len(), input.mine.first().map(|t| t.signature.clone()));
        if key != self.marks_key {
            self.marks_key = key;
            self.chart.set_marks(feed::trade_marks(input.mine, &self.symbol));
        }
        self.chart.set_timescale_marks(feed::life_marks(input.launched_ms, input.migrated));
        GestureController::poll(&mut self.chart, Instant::now());
        self.chart.studies.poll_recompute(&self.chart.context);
        self.chart.pump();
        self.keep_layout();
        if self.chart.context.take_paint_request() {
            cx.notify();
        }
    }

    // ── input ───────────────────────────────────────────────────────────

    fn local(&self, at: Point<Pixels>) -> (f64, f64) {
        let x = zoom::logical(at.x - self.canvas.origin.x);
        let y = zoom::logical(at.y - self.canvas.origin.y);
        (x as f64, y as f64)
    }

    fn pointer(&self, at: Point<Pixels>, m: &Modifiers, button: i32, buttons: u32) -> PointerEvent {
        let (x, y) = self.local(at);
        PointerEvent {
            x,
            y,
            pointer_id: 1,
            pointer_type: PointerType::Mouse,
            button,
            buttons,
            shift: m.shift,
            ctrl: m.control,
            alt: m.alt,
            meta: m.platform,
        }
    }

    fn after_input(&mut self, cx: &mut Context<Self>) {
        self.chart.pump();
        self.chart.context.take_paint_request();
        cx.notify();
    }

    fn on_move(&mut self, e: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let buttons = match e.pressed_button {
            Some(MouseButton::Left) => 1,
            Some(MouseButton::Right) => 2,
            Some(MouseButton::Middle) => 4,
            _ => 0,
        };
        let ev = self.pointer(e.position, &e.modifiers, -1, buttons);
        GestureController::pointer_move(&mut self.chart, &ev);
        self.after_input(cx);
    }

    fn on_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        GestureController::focus(&mut self.chart);
        self.menu = None;
        let ev = self.pointer(e.position, &e.modifiers, 0, 1);
        if e.click_count == 2 {
            GestureController::dbl_click(&mut self.chart, &ev);
        } else {
            GestureController::pointer_down(&mut self.chart, &ev);
        }
        self.after_input(cx);
    }

    fn on_up(&mut self, e: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let ev = self.pointer(e.position, &e.modifiers, 0, 0);
        GestureController::pointer_up(&mut self.chart, &ev);
        self.after_input(cx);
    }

    fn on_wheel(&mut self, e: &ScrollWheelEvent, _: &mut Window, cx: &mut Context<Self>) {
        let (x, y) = self.local(e.position);
        // GPUI's deltas are positive away from the reader; the DOM's toward.
        let (delta_x, delta_y, delta_mode) = match e.delta {
            ScrollDelta::Pixels(d) => (-zoom::logical(d.x) as f64, -zoom::logical(d.y) as f64, DeltaMode::Pixel),
            ScrollDelta::Lines(d) => (-d.x as f64, -d.y as f64, DeltaMode::Line),
        };
        let m = &e.modifiers;
        let ev = WheelEvent { x, y, delta_x, delta_y, delta_mode, shift: m.shift, ctrl: m.control, alt: m.alt, meta: m.platform };
        if GestureController::wheel(&mut self.chart, &ev) {
            cx.stop_propagation();
        }
        self.after_input(cx);
    }

    fn on_key(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        let key = match k.key.as_str() {
            "left" => "ArrowLeft".to_string(),
            "right" => "ArrowRight".to_string(),
            "up" => "ArrowUp".to_string(),
            "down" => "ArrowDown".to_string(),
            "escape" => "Escape".to_string(),
            "delete" => "Delete".to_string(),
            "backspace" => "Backspace".to_string(),
            "enter" => "Enter".to_string(),
            "tab" => "Tab".to_string(),
            "home" => "Home".to_string(),
            "end" => "End".to_string(),
            "space" => " ".to_string(),
            other => k.key_char.clone().filter(|c| !c.is_empty()).unwrap_or_else(|| other.to_string()),
        };
        let m = &k.modifiers;
        let ev = KeyEvent { key, shift: m.shift, ctrl: m.control, alt: m.alt, meta: m.platform };
        if ev.key == "Escape" && self.menu.take().is_some() {
            cx.notify();
            return;
        }
        if GestureController::key_down(&mut self.chart, &ev) {
            cx.stop_propagation();
        }
        self.after_input(cx);
    }

    fn on_leave(&mut self, cx: &mut Context<Self>) {
        let ev = PointerEvent { pointer_type: PointerType::Mouse, pointer_id: 1, ..Default::default() };
        GestureController::pointer_leave(&mut self.chart, &ev);
        self.after_input(cx);
    }

    // ── the text tool's editor ──────────────────────────────────────────

    /// Open, move or close the editor to match the chart's text edit.
    fn sync_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = self.chart.gestures.text_edit().map(|t| (t.shape_id.clone(), t.text.clone()));
        match (wanted, &self.editor) {
            (Some((id, text)), None) => {
                let input = cx.new(|cx| InputState::new(window, cx));
                input.update(cx, |s, cx| s.set_value(text, window, cx));
                let sub = cx.subscribe_in(&input, window, |this, input, ev: &InputEvent, _, cx| {
                    match ev {
                        InputEvent::Change => {
                            let value = input.read(cx).value().to_string();
                            if let Some(t) = this.chart.gestures.text_edit_mut() {
                                t.text = value;
                            }
                        }
                        InputEvent::PressEnter { .. } | InputEvent::Blur => {
                            let value = input.read(cx).value().to_string();
                            GestureController::commit_text_edit(&mut this.chart, &value);
                            this.editor = None;
                            this.after_input(cx);
                        }
                        _ => {}
                    }
                });
                self._subs.push(sub);
                let f = input.read(cx).focus_handle(cx);
                window.focus(&f, cx);
                self.editor = Some((id, input));
            }
            (None, Some(_)) => self.editor = None,
            _ => {}
        }
    }

    // ── a study's settings ──────────────────────────────────────────────

    fn open_study_settings(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_inputs.clear();
        for field in self.chart.study_fields(&id) {
            if field.control != StudyInputControl::Number {
                continue;
            }
            let StudyInputPrimitive::Number(n) = field.value else { continue };
            let digits = field.precision.unwrap_or(2) as usize;
            let text = if digits == 0 { format!("{n:.0}") } else { format!("{n:.digits$}") };
            let input = cx.new(|cx| InputState::new(window, cx));
            input.update(cx, |st, cx| st.set_value(text, window, cx));
            let (study, field_id) = (id.clone(), field.id.clone());
            let sub = cx.subscribe_in(&input, window, move |this, input, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    let text = input.read(cx).value().trim().replace(',', "");
                    if let Ok(v) = text.parse::<f64>() {
                        this.chart.set_study_input(&study, &field_id, StudyInputPrimitive::Number(v));
                        this.after_input(cx);
                    }
                }
            });
            self._subs.push(sub);
            self.settings_inputs.push((field.id, input));
        }
        self.menu = Some(Menu::StudySettings(id));
        cx.notify();
    }

    fn study_settings(&mut self, id: &str, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(study) = self.chart.studies.get(id) else { return div().into_any_element() };
        let title = study.def.short_title.clone().unwrap_or_else(|| study.name.clone());
        let color = study.color.clone();
        let fields = self.chart.study_fields(id);
        let label = |t: String| div().w(px(110.)).flex_none().text_color(p.muted).child(t);
        let pill = |id: SharedString, text: String, on: bool| {
            let hover = p.hover;
            div()
                .id(id)
                .px(px(7.))
                .py(px(3.))
                .rounded(px(4.))
                .cursor_pointer()
                .text_color(if on { p.text } else { p.muted })
                .when(on, |d| d.bg(p.selected))
                .when(!on, |d| d.hover(move |s| s.bg(hover)))
                .child(text)
        };
        let mut col = v_flex().gap(px(8.)).child(
            h_flex()
                .justify_between()
                .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(p.text).child(title))
                .child(ui::tool("settings-close", "x", "Close", p, true).on_click(cx.listener(|this, _, _, cx| {
                    this.menu = None;
                    cx.notify();
                }))),
        );
        for field in fields {
            let row = h_flex().gap(px(8.)).items_center().child(label(field.title.clone()));
            let study_id = id.to_string();
            let field_id = field.id.clone();
            let text_of = |v: &StudyInputPrimitive| match v {
                StudyInputPrimitive::String(v) => v.clone(),
                StudyInputPrimitive::Number(n) => n.to_string(),
                StudyInputPrimitive::Bool(b) => b.to_string(),
            };
            let control = match field.control {
                StudyInputControl::Number => match self.settings_inputs.iter().find(|(f, _)| *f == field.id) {
                    Some((_, input)) => div()
                        .flex_1()
                        .h(px(26.))
                        .px(px(6.))
                        .rounded(px(6.))
                        .bg(p.wash(0.04))
                        .border_1()
                        .border_color(p.border)
                        .child(Input::new(input).appearance(false).small())
                        .into_any_element(),
                    None => div().into_any_element(),
                },
                StudyInputControl::Checkbox => {
                    let on = matches!(field.value, StudyInputPrimitive::Bool(true));
                    pill(format!("cb-{}", field.id).into(), if on { "On".into() } else { "Off".into() }, on)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.chart.set_study_input(&study_id, &field_id, StudyInputPrimitive::Bool(!on));
                            this.after_input(cx);
                        }))
                        .into_any_element()
                }
                StudyInputControl::Select => {
                    let mut pills = h_flex().flex_wrap().gap(px(2.));
                    let current = text_of(&field.value);
                    for (i, o) in field.options.clone().unwrap_or_default().into_iter().enumerate() {
                        let (sid, fid, value) = (study_id.clone(), field_id.clone(), o.value.clone());
                        pills = pills.child(
                            pill(format!("opt-{}-{i}", field.id).into(), o.title.clone(), o.value == current)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.chart.set_study_input(&sid, &fid, StudyInputPrimitive::String(value.clone()));
                                    this.after_input(cx);
                                })),
                        );
                    }
                    pills.into_any_element()
                }
                StudyInputControl::Color => {
                    let mut swatches = h_flex().gap(px(3.));
                    for c in SWATCHES {
                        let (sid, fid) = (study_id.clone(), field_id.clone());
                        swatches = swatches.child(swatch(format!("sw-{}-{c}", field.id).into(), c, p).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.chart.set_study_input(&sid, &fid, StudyInputPrimitive::String(c.to_string()));
                                this.after_input(cx);
                            }),
                        ));
                    }
                    swatches.into_any_element()
                }
                StudyInputControl::Text | StudyInputControl::Datetime => {
                    div().text_color(p.text).child(text_of(&field.value)).into_any_element()
                }
            };
            col = col.child(row.child(control));
        }
        let mut swatches = h_flex().gap(px(3.));
        for c in SWATCHES {
            let sid = id.to_string();
            let on = color.eq_ignore_ascii_case(c);
            swatches = swatches.child(
                swatch(format!("sc-{c}").into(), c, p).when(on, |d| d.border_color(p.text)).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.chart.set_study_color(&sid, c);
                        this.after_input(cx);
                    },
                )),
            );
        }
        let rid = id.to_string();
        col.child(h_flex().gap(px(8.)).items_center().child(label("Colour".into())).child(swatches))
            .child(h_flex().justify_end().child(
                ui::button("study-remove", "Remove", ui::Tone::Danger, p, true).h(px(26.)).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.chart.remove_study(&rid);
                        this.menu = None;
                        this.after_input(cx);
                    },
                )),
            ))
            .into_any_element()
    }

    /// The selected drawing's bar: colour, width, style, remove.
    fn drawing_bar(&mut self, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let id = self.chart.context.selected_shape_id.clone()?;
        let shape = self.chart.shapes.get(&id)?;
        let props = &shape.overrides;
        let color = props.get("linecolor").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let width = props.get("linewidth").and_then(|v| v.as_f64()).unwrap_or(1.);
        let style = props.get("linestyle").and_then(|v| v.as_f64()).unwrap_or(0.);
        let sep = || div().flex_none().w(px(1.)).h(px(16.)).mx(px(2.)).bg(p.border);
        let mut bar = h_flex().h(px(30.)).gap(px(4.)).px(px(6.)).items_center().text_size(px(12.));
        for c in SWATCHES.iter().take(8).copied() {
            let sid = id.clone();
            bar = bar.child(
                swatch(format!("dc-{c}").into(), c, p)
                    .when(color.eq_ignore_ascii_case(c), |d| d.border_color(p.text))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.chart.set_drawing_property(&sid, "linecolor", serde_json::json!(c));
                        this.after_input(cx);
                    })),
            );
        }
        bar = bar.child(sep());
        for w in [1., 2., 3., 4.] {
            let sid = id.clone();
            let on = (width - w).abs() < 0.01;
            let hover = p.hover;
            bar = bar.child(
                div()
                    .id(SharedString::from(format!("dw-{w}")))
                    .w(px(22.))
                    .h(px(20.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .cursor_pointer()
                    .tip(format!("{w}px"))
                    .when(on, |d| d.bg(p.selected))
                    .when(!on, |d| d.hover(move |s| s.bg(hover)))
                    .child(div().w(px(12.)).h(px(w as f32)).bg(p.text))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.chart.set_drawing_property(&sid, "linewidth", serde_json::json!(w));
                        this.after_input(cx);
                    })),
            );
        }
        bar = bar.child(sep());
        // TradingView's numbering: 0 solid, 1 dotted, 2 dashed.
        for (value, name) in [(0., "Solid"), (2., "Dashed"), (1., "Dotted")] {
            let sid = id.clone();
            let on = (style - value).abs() < 0.01;
            let hover = p.hover;
            bar = bar.child(
                div()
                    .id(SharedString::from(format!("ds-{value}")))
                    .px(px(6.))
                    .h(px(20.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .rounded(px(4.))
                    .cursor_pointer()
                    .text_color(if on { p.text } else { p.muted })
                    .when(on, |d| d.bg(p.selected))
                    .when(!on, |d| d.hover(move |s| s.bg(hover)))
                    .child(name)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.chart.set_drawing_property(&sid, "linestyle", serde_json::json!(value));
                        this.after_input(cx);
                    })),
            );
        }
        bar = bar.child(sep()).child(
            ui::tool("drawing-remove", "trash", "Remove (Delete)", p, true).on_click(cx.listener(|this, _, _, cx| {
                this.chart.remove_selected_drawing();
                this.after_input(cx);
            })),
        );
        let room = (zoom::logical(self.canvas.size.width) - 16.).max(0.);
        let strip = carousel("drawing-bar", Axis::Horizontal, bar, p.overlay, p, window, cx)
            .max_w(px(room))
            .rounded(px(8.))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.overlay)
            .shadow(float_shadow(p))
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        // Centred over the plot, clear of the legend in its top-left
        // corner; the row around it takes no input.
        Some(div().absolute().top(px(8.)).left_0().right_0().flex().justify_center().child(strip).into_any_element())
    }

    /// The legend rows' controls: settings and remove, after each study's row.
    fn legend_buttons(&mut self, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(model) = self.chart.renderer.legend.as_ref() else { return Vec::new() };
        let rows: Vec<(String, f32, f32, bool)> = model
            .studies
            .iter()
            .filter_map(|s| s.rect.map(|r| (s.id.clone(), (r.x + r.w) as f32 + 4., r.y as f32, s.removable)))
            .collect();
        rows.into_iter()
            .map(|(id, x, y, removable)| {
                let (sid, rid) = (id.clone(), id.clone());
                h_flex()
                    .absolute()
                    .left(px(x))
                    .top(px(y - 3.))
                    .gap(px(1.))
                    .occlude()
                    .child(
                        ui::tool(SharedString::from(format!("lg-set-{id}")), "settings", "Settings", p, true)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_study_settings(sid.clone(), window, cx)
                            })),
                    )
                    .when(removable, |d| {
                        d.child(ui::tool(SharedString::from(format!("lg-rm-{id}")), "x", "Remove", p, true).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.chart.remove_study(&rid);
                                this.after_input(cx);
                            }),
                        ))
                    })
                    .into_any_element()
            })
            .collect()
    }

    // ── chrome ──────────────────────────────────────────────────────────

    fn set_interval(&mut self, res: &str, cx: &mut Context<Self>) {
        self.feed.set_resolution(&mut self.chart, res);
        self.menu = None;
        cx.notify();
    }

    fn header(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = cx.pal();
        let current = self.feed.resolution.clone();
        let sep = || div().flex_none().w(px(1.)).h(px(18.)).mx(px(6.)).bg(p.border);
        let mut row = h_flex().h_full().px(px(8.)).gap(px(2.)).items_center();
        for res in FAVORITES {
            let on = res == current;
            let (hover, text) = (p.hover, p.text);
            row = row.child(
                div()
                    .id(SharedString::from(format!("iv-{res}")))
                    .h(px(24.))
                    .px(px(7.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .rounded(px(6.))
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .font_features(ui::tabular())
                    .cursor_pointer()
                    .when(on, |d| d.bg(p.selected).text_color(p.text))
                    .when(!on, |d| d.text_color(p.muted).hover(move |s| s.bg(hover).text_color(text)))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_interval(res, cx)))
                    .child(interval_label(res)),
            );
        }
        let more_label = if FAVORITES.contains(&current.as_str()) { "More".to_string() } else { interval_label(&current) };
        row = row
            .child(self.menu_button("iv-more", more_label, Menu::Intervals, &p, cx))
            .child(sep())
            .child(self.menu_button("style", style_label(self.chart.context.chart_style).to_string(), Menu::Style, &p, cx))
            .child(self.menu_button("indicators", "Indicators".to_string(), Menu::Indicators, &p, cx))
            .child(sep())
            .child(
                ui::tool("undo", "undo-2", "Undo", &p, self.chart.can_undo())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.chart.undo();
                        this.after_input(cx);
                    })),
            )
            .child(
                ui::tool("redo", "redo-2", "Redo", &p, self.chart.can_redo())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.chart.redo();
                        this.after_input(cx);
                    })),
            )
            // The room left, while there is some; a gap once the header slides.
            .child(div().flex_1().min_w(px(12.)));
        // The price scale's toggles, as the widget's scale bar.
        let state = self.chart.context.scale_state();
        let toggle = |id: &'static str, label: &'static str, on: bool, title: &'static str| {
            let (hover, text) = (p.hover, p.text);
            div()
                .id(id)
                .h(px(22.))
                .px(px(7.))
                .flex_none()
                .flex()
                .items_center()
                .rounded(px(6.))
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .tip(title)
                .when(on, |d| d.bg(p.selected).text_color(p.text))
                .when(!on, |d| d.text_color(p.muted).hover(move |s| s.bg(hover).text_color(text)))
                .child(label)
        };
        row = row
            .child(
            toggle("scale-auto", "Auto", state.auto_scale, "Fit the price scale to the bars on screen")
                .on_click(cx.listener(move |this, _, _, cx| {
                    let on = this.chart.context.scale_state().auto_scale;
                    this.chart.set_auto_scale(!on);
                    this.after_input(cx);
                })),
        )
        .child(
            toggle("scale-log", "Log", state.mode == PriceScaleMode::Log, "Logarithmic price scale")
                .on_click(cx.listener(move |this, _, _, cx| {
                    let mode = if this.chart.context.scale_state().mode == PriceScaleMode::Log {
                        PriceScaleMode::Normal
                    } else {
                        PriceScaleMode::Log
                    };
                    this.chart.set_price_scale_mode(mode);
                    this.after_input(cx);
                })),
        )
        .child(
            toggle("scale-pct", "%", state.mode == PriceScaleMode::Percent, "Percent from the first bar on screen")
                .on_click(cx.listener(move |this, _, _, cx| {
                    let mode = if this.chart.context.scale_state().mode == PriceScaleMode::Percent {
                        PriceScaleMode::Normal
                    } else {
                        PriceScaleMode::Percent
                    };
                    this.chart.set_price_scale_mode(mode);
                    this.after_input(cx);
                })),
        );
        carousel("chart-header", Axis::Horizontal, row, p.shell, &p, window, cx).w_full().h(px(HEADER_H))
    }

    fn menu_button(
        &self,
        id: &'static str,
        label: String,
        menu: Menu,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let open = self.menu.as_ref() == Some(&menu);
        let mark = if matches!(menu, Menu::Indicators) { self.chart.studies.list().len() } else { 0 };
        let (hover, text) = (p.hover, p.text);
        // Where the button is, for its menu to open under it.
        let view = cx.entity();
        let probe = menu.anchor().map(|slot| {
            canvas(
                move |bounds, window, cx| {
                    view.update(cx, |this, _| {
                        if this.anchors[slot] != bounds {
                            this.anchors[slot] = bounds;
                            // The header slid under an open menu: move it along.
                            if this.menu.as_ref().and_then(Menu::anchor) == Some(slot) {
                                window.request_animation_frame();
                            }
                        }
                    })
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        });
        div()
            .id(id)
            .h(px(24.))
            .px(px(8.))
            .flex_none()
            .flex()
            .gap(px(4.))
            .items_center()
            .rounded(px(6.))
            .text_size(px(12.5))
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .text_color(if open { p.text } else { p.muted })
            .when(open, |d| d.bg(p.selected))
            .hover(move |s| s.bg(hover).text_color(text))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.menu = if this.menu.as_ref() == Some(&menu) { None } else { Some(menu.clone()) };
                cx.notify();
            }))
            .child(label)
            .when(mark > 0, |d| d.child(ui::count_chip(mark.to_string(), true, p)))
            .child(ui::icon("chevron-down").size(px(12.)).text_color(p.faint))
            .children(probe)
    }

    fn toolbar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = cx.pal();
        let tool_now = self.chart.context.drawing_tool;
        let tool_button = |id: SharedString, icon: SharedString, label: &'static str, on: bool, p: &Palette| {
            let hover = p.hover;
            div()
                .id(id)
                .size(px(28.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .cursor_pointer()
                .tip(label)
                .when(on, |d| d.bg(p.selected))
                .when(!on, |d| d.hover(move |s| s.bg(hover)))
                .child(svg().path(icon).size(px(16.)).text_color(if on { p.text } else { p.muted }))
        };
        let mut col = v_flex().w_full().py(px(6.)).gap(px(2.)).items_center();
        col = col.child(
            tool_button("tool-cursor".into(), assets::path("mouse-pointer-2"), "Cursor", tool_now == SidebarToolId::Cursor, &p)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.chart.select_tool(SidebarToolId::Cursor);
                    this.after_input(cx);
                })),
        );
        for (tool, label) in TOOLS {
            col = col.child(
                tool_button(
                    SharedString::from(format!("tool-{}", tool.as_str())),
                    assets::chart_icon(tool.as_str()),
                    label,
                    tool_now == tool,
                    &p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let next = if this.chart.context.drawing_tool == tool { SidebarToolId::Cursor } else { tool };
                    this.chart.select_tool(next);
                    this.after_input(cx);
                })),
            );
        }
        let c = &self.chart.context;
        col = col
            .child(div().flex_none().h(px(1.)).w(px(20.)).my(px(4.)).bg(p.border))
            .child(
                tool_button("magnet".into(), assets::path("magnet"), "Magnet: snap to the bars' prices", c.magnet, &p)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.chart.context.magnet = !this.chart.context.magnet;
                        this.after_input(cx);
                    })),
            )
            .child(
                tool_button("stay".into(), assets::path("lock"), "Stay in drawing mode", c.stay_in_drawing_mode, &p)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.chart.context.stay_in_drawing_mode = !this.chart.context.stay_in_drawing_mode;
                        this.after_input(cx);
                    })),
            )
            .child(
                tool_button(
                    "hide".into(),
                    assets::path(if c.drawings_hidden { "eye-off" } else { "eye" }),
                    "Hide drawings",
                    c.drawings_hidden,
                    &p,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.chart.context.drawings_hidden = !this.chart.context.drawings_hidden;
                    this.after_input(cx);
                })),
            )
            .child(
                tool_button("remove-all".into(), assets::path("trash"), "Remove every drawing", false, &p)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.chart.remove_all_drawings();
                        this.after_input(cx);
                    })),
            )
            .child(
                tool_button("fit".into(), assets::path("maximize-2"), "Fit every bar (F)", false, &p)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.chart.fit_content();
                        this.after_input(cx);
                    })),
            );
        carousel("chart-tools", Axis::Vertical, col, p.shell, &p, window, cx)
            .w(px(TOOLBAR_W))
            .h_full()
            .flex_none()
            .border_r_1()
            .border_color(p.border)
    }

    /// Where a panel `w` wide opens, from the chart's left edge: under its
    /// header button for the header's menus, and inside the chart always.
    fn menu_x(&self, menu: &Menu, want: f32, w: f32) -> f32 {
        let left = zoom::logical(self.canvas.origin.x) - TOOLBAR_W;
        let room = zoom::logical(self.canvas.size.width) + TOOLBAR_W;
        let x = menu.anchor().map_or(want, |slot| zoom::logical(self.anchors[slot].left()) - left);
        x.min(room - w - 6.).max(6.)
    }

    /// The open header menu's button slid out of the header: the menu goes.
    fn menu_left_behind(&self) -> bool {
        let Some(slot) = self.menu.as_ref().and_then(Menu::anchor) else { return false };
        let a = self.anchors[slot];
        let left = zoom::logical(self.canvas.origin.x) - TOOLBAR_W;
        let right = left + zoom::logical(self.canvas.size.width) + TOOLBAR_W;
        a.size.width > px(0.) && (zoom::logical(a.right()) < left + 12. || zoom::logical(a.left()) > right - 12.)
    }

    fn menu_panel(&mut self, menu: &Menu, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.pal();
        // Drawn over the page under the chart too, down to the window's edge.
        let tall = (zoom::logical(window.viewport_size().height) - zoom::logical(self.canvas.origin.y) - 12.).max(120.);
        // A press outside closes it; on its own button, the button does.
        let anchor = menu.anchor().map(|slot| self.anchors[slot]);
        let view = cx.entity();
        let panel = |x: f32, y: f32, w: f32| {
            let view = view.clone();
            v_flex()
                .id("chart-menu")
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(w))
                .max_h(px(tall - y))
                .overflow_y_scroll()
                .p(px(4.))
                .gap(px(1.))
                .rounded(px(8.))
                .border_1()
                .border_color(p.border_strong)
                .bg(p.overlay)
                .shadow(float_shadow(&p))
                .text_size(px(12.5))
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down_out(move |e: &MouseDownEvent, _, cx| {
                    if anchor.is_some_and(|a| a.contains(&e.position)) {
                        return;
                    }
                    view.update(cx, |this, cx| {
                        this.menu = None;
                        cx.notify();
                    });
                })
        };
        let item = |id: SharedString, label: String, on: bool| {
            let hover = p.hover;
            div()
                .id(id)
                .flex_none()
                .px(px(8.))
                .py(px(5.))
                .rounded(px(6.))
                .cursor_pointer()
                .text_color(if on { p.text } else { p.muted })
                .when(on, |d| d.bg(p.selected))
                .hover(move |s| s.bg(hover).text_color(p.text))
                .child(label)
        };
        match menu {
            Menu::Intervals => {
                let current = self.feed.resolution.clone();
                let mut list = panel(self.menu_x(menu, 0., 120.), 2., 120.);
                for res in feed::RESOLUTIONS {
                    list = list.child(
                        item(format!("ivm-{res}").into(), interval_label(res), res == current)
                            .on_click(cx.listener(move |this, _, _, cx| this.set_interval(res, cx))),
                    );
                }
                list.into_any_element()
            }
            Menu::Style => {
                let current = self.chart.context.chart_style;
                let mut list = panel(self.menu_x(menu, 0., 160.), 2., 160.);
                for style in ChartStyleName::ALL.iter().copied() {
                    list = list.child(
                        item(format!("style-{}", style.as_str()).into(), style_label(style).to_string(), style == current)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.chart.context.set_chart_type(style, ChartTypeChangeReason::Header);
                                this.menu = None;
                                this.after_input(cx);
                            })),
                    );
                }
                list.into_any_element()
            }
            Menu::Indicators => {
                let active: Vec<(String, String, String)> = self
                    .chart
                    .studies
                    .list()
                    .iter()
                    .map(|s| (s.id.clone(), study_instance_label(s.into(), true), s.color.clone()))
                    .collect();
                let mut list = panel(self.menu_x(menu, 0., 292.), 2., 292.).p(px(6.)).gap(px(1.));
                let section = |text: &str, first: bool| {
                    div()
                        .flex_none()
                        .px(px(8.))
                        .pt(px(if first { 4. } else { 8. }))
                        .pb(px(2.))
                        .text_size(px(11.5))
                        .line_height(px(14.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.muted)
                        .child(text.to_string())
                };
                let mut first_group = active.is_empty();
                if !active.is_empty() {
                    list = list.child(section("On the chart", true));
                    for (id, label, color) in active {
                        let (rid, sid) = (id.clone(), id.clone());
                        let hover = p.hover;
                        list = list.child(
                            h_flex()
                                .id(SharedString::from(format!("on-{id}")))
                                .flex_none()
                                .h(px(32.))
                                .px(px(8.))
                                .gap(px(8.))
                                .items_center()
                                .rounded(px(6.))
                                .hover(move |s| s.bg(hover))
                                .child(color_mark(&color))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.text)
                                        .child(label),
                                )
                                .child(
                                    ui::tool(SharedString::from(format!("set-{id}")), "settings", "Settings", &p, true).on_click(
                                        cx.listener(move |this, _, window, cx| this.open_study_settings(sid.clone(), window, cx)),
                                    ),
                                )
                                .child(
                                    ui::tool(SharedString::from(format!("rm-{id}")), "x", "Remove", &p, true).on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.chart.remove_study(&rid);
                                            this.after_input(cx);
                                        }),
                                    ),
                                ),
                        );
                    }
                    list = list.child(div().flex_none().h(px(1.)).mx(px(6.)).my(px(4.)).bg(p.border));
                }
                let defs = builtin_studies();
                for (title, pane) in [("On price", StudyPane::Overlay), ("Separate pane", StudyPane::Pane)] {
                    let group: Vec<_> = defs.iter().filter(|def| def.pane == pane).collect();
                    if group.is_empty() {
                        continue;
                    }
                    list = list.child(section(title, first_group));
                    first_group = false;
                    for def in group {
                        let name = def.name.clone();
                        let short = study_short_title(def);
                        let blurb = study_blurb(&name);
                        let params = study_label_tokens(def, &StudyInputValues::new()).join(" ");
                        let color = def.defaults.get("color").and_then(StudyInputPrimitive::as_str).unwrap_or("#787b86").to_string();
                        let count = self.chart.studies.list().iter().filter(|s| s.name == name).count();
                        let hover = p.hover;
                        list = list.child(
                            h_flex()
                                .id(SharedString::from(format!("add-{name}")))
                                .flex_none()
                                .px(px(8.))
                                .py(px(6.))
                                .gap(px(10.))
                                .items_center()
                                .rounded(px(6.))
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.chart.add_study(&name);
                                    this.menu = None;
                                    this.after_input(cx);
                                }))
                                .child(color_mark(&color))
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .gap(px(1.))
                                        .child(
                                            h_flex().items_center().gap(px(6.)).child(
                                                div()
                                                    .flex_none()
                                                    .text_size(px(12.5))
                                                    .line_height(px(16.))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(p.text)
                                                    .child(short),
                                            )
                                            .when(count > 0, |row| {
                                                row.child(
                                                    ui::count_chip(count.to_string(), true, &p),
                                                )
                                            })
                                            .child(div().flex_1())
                                            .when(!params.is_empty(), |row| {
                                                row.child(
                                                    div()
                                                        .flex_none()
                                                        .font_family(assets::MONO)
                                                        .text_size(px(11.))
                                                        .text_color(p.muted)
                                                        .whitespace_nowrap()
                                                        .child(params),
                                                )
                                            }),
                                        )
                                        .when(!blurb.is_empty(), |col| {
                                            col.child(
                                                div()
                                                    .text_size(px(11.))
                                                    .line_height(px(14.))
                                                    .text_color(p.faint)
                                                    .child(blurb),
                                            )
                                        }),
                                ),
                        );
                    }
                }
                list.into_any_element()
            }
            Menu::StudySettings(id) => {
                let body = self.study_settings(id, &p, cx);
                panel(self.menu_x(menu, TOOLBAR_W + 60., 340.), 40., 340.).p(px(12.)).child(body).into_any_element()
            }
            Menu::Context { x, y } => {
                let has_drawings = !self.chart.shapes.list().is_empty();
                let has_studies = !self.chart.studies.list().is_empty();
                let selected = self.chart.context.selected_shape_id.is_some();
                let room = zoom::logical(self.canvas.size.width);
                let mut list = panel(x.min(room - 204.).max(4.), *y, 200.);
                list = list.child(
                    item("ctx-reset".into(), "Reset chart view".into(), false).on_click(cx.listener(|this, _, _, cx| {
                        this.chart.reset_view();
                        this.menu = None;
                        this.after_input(cx);
                    })),
                );
                if selected {
                    list = list.child(
                        item("ctx-rm-sel".into(), "Remove drawing".into(), false).on_click(cx.listener(|this, _, _, cx| {
                            this.chart.remove_selected_drawing();
                            this.menu = None;
                            this.after_input(cx);
                        })),
                    );
                }
                if has_drawings {
                    list = list.child(
                        item("ctx-rm-draw".into(), "Remove drawings".into(), false).on_click(cx.listener(|this, _, _, cx| {
                            this.chart.remove_all_drawings();
                            this.menu = None;
                            this.after_input(cx);
                        })),
                    );
                }
                if has_studies {
                    list = list.child(
                        item("ctx-rm-std".into(), "Remove indicators".into(), false).on_click(cx.listener(|this, _, _, cx| {
                            this.chart.remove_all_studies();
                            this.menu = None;
                            this.after_input(cx);
                        })),
                    );
                }
                list.into_any_element()
            }
        }
    }

    fn surface(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.pal();
        let view = cx.entity();
        let paint_view = view.clone();
        let cursor = match self.chart.gestures.cursor() {
            Cursor::Default => CursorStyle::Arrow,
            Cursor::Pointer => CursorStyle::PointingHand,
            Cursor::Move | Cursor::Grab => CursorStyle::OpenHand,
            Cursor::Text => CursorStyle::IBeam,
            Cursor::Crosshair => CursorStyle::Crosshair,
            Cursor::EwResize => CursorStyle::ResizeLeftRight,
            Cursor::NsResize => CursorStyle::ResizeUpDown,
            Cursor::NwseResize => CursorStyle::ResizeUpLeftDownRight,
            Cursor::NeswResize => CursorStyle::ResizeUpRightDownLeft,
        };
        self.sync_editor(window, cx);
        let tooltip = self.chart.gestures.tooltip().map(|t| {
            let w = (t.text.chars().count() as f64 * 6.2 + 16.).min(260.);
            let (x, y) = t.place(w, 23., Some(zoom::logical(self.canvas.size.width) as f64));
            (t.text.clone(), x as f32, y as f32)
        });
        let editor = self.editor.as_ref().zip(self.chart.gestures.text_edit()).map(|((_, input), t)| {
            let w = (t.text.chars().count() as f64 * t.font_size * 0.6 + 40.).max(120.);
            let r = t.editor_rect(w, Some(zoom::logical(self.canvas.size.width) as f64));
            (input.clone(), r)
        });
        div()
            .id("chart-surface")
            .relative()
            .flex_1()
            .h_full()
            .min_w_0()
            .overflow_hidden()
            .track_focus(&self.focus)
            .cursor(cursor)
            .on_mouse_move(cx.listener(Self::on_move))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_up))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    let (x, y) = this.local(e.position);
                    this.menu = Some(Menu::Context { x: x as f32, y: y as f32 });
                    cx.notify();
                }),
            )
            .on_scroll_wheel(cx.listener(Self::on_wheel))
            .on_key_down(cx.listener(Self::on_key))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !hovered {
                    this.on_leave(cx);
                }
            }))
            .child(
                canvas(
                    move |bounds, _, cx| {
                        view.update(cx, |this, _| this.canvas = bounds);
                    },
                    move |bounds, _, window, cx| {
                        paint_view.update(cx, |this, cx| {
                            let w = zoom::logical(bounds.size.width);
                            let h = zoom::logical(bounds.size.height);
                            let mut backend = GpuiBackend { window, cx, origin: bounds.origin };
                            this.chart.paint(&mut backend, w as f64, h as f64);
                            if this.chart.context.take_paint_request() {
                                window.request_animation_frame();
                            }
                        });
                    },
                )
                .size_full(),
            )
            .children(self.legend_buttons(&p, cx))
            .children(self.drawing_bar(&p, window, cx))
            .when_some(tooltip, |d, (text, x, y)| {
                d.child(ui::tip_box(&p).absolute().left(px(x)).top(px(y)).child(text))
            })
            .when_some(editor, |d, (input, r)| {
                d.child(
                    div()
                        .absolute()
                        .left(px(r.x as f32))
                        .top(px(r.y as f32))
                        .w(px(r.w as f32))
                        .px(px(6.))
                        .rounded(px(6.))
                        .bg(p.overlay)
                        .border_1()
                        .border_color(p.accent)
                        .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                            if e.keystroke.key == "escape" {
                                GestureController::cancel_text_edit(&mut this.chart);
                                this.editor = None;
                                this.after_input(cx);
                                cx.stop_propagation();
                            }
                        }))
                        .child(Input::new(&input).appearance(false).small()),
                )
            })
    }
}

/// What the chart knows of the market: 24/7, in the machine's zone, with
/// the precision of the price at hand and 6K / 1M labels from a thousand on.
fn symbol_info(symbol: &str, price: f64) -> LibrarySymbolInfo {
    LibrarySymbolInfo {
        name: symbol.to_string(),
        ticker: Some(symbol.to_string()),
        session: "24x7".into(),
        timezone: local_time_zone_id(),
        pricescale: pricescale_for(price),
        minmov: 1.,
        format: Some("volume".into()),
        supported_resolutions: Some(feed::RESOLUTIONS.iter().map(|r| r.to_string()).collect()),
        ..LibrarySymbolInfo::default()
    }
}

impl Render for ChartView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.pal();
        if self.dark != Some(p.dark) {
            self.dark = Some(p.dark);
            self.chart.context.theme = chart_theme(&p);
        }
        if self.menu_left_behind() {
            self.menu = None;
        }
        let menu = self.menu.clone();
        let header = self.header(window, cx);
        let toolbar = self.toolbar(window, cx);
        let surface = self.surface(window, cx);
        v_flex()
            .size_full()
            .relative()
            .child(div().border_b_1().border_color(p.border).child(header))
            .child(h_flex().flex_1().min_h_0().child(toolbar).child(surface))
            .when_some(menu, |d, m| {
                // A context menu is placed in the canvas; the header's under the header.
                let left = if matches!(m, Menu::Context { .. }) { TOOLBAR_W } else { 0. };
                let panel = self.menu_panel(&m, window, cx);
                // Over everything after the chart too: the page under it.
                d.child(deferred(div().absolute().top(px(HEADER_H)).left(px(left)).child(panel)).with_priority(1))
            })
    }
}

impl Focusable for ChartView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// One line under an indicator's short title in the picker.
fn study_blurb(name: &str) -> &'static str {
    match name {
        "EMA" => "Exponential average",
        "SMA" => "Simple average",
        "RSI" => "Relative strength",
        "VWAP" => "Volume average",
        "Bollinger Bands" => "Volatility bands",
        "MACD" => "Momentum",
        _ => "",
    }
}

/// The study's own colour, as an 8px dot.
fn color_mark(color: &str) -> Div {
    div().size(px(8.)).flex_none().rounded_full().bg(fill_of(color))
}

fn fill_of(color: &str) -> Hsla {
    let c = dad_chart::canvas::parse_color(color).unwrap_or(dad_chart::canvas::Rgba { r: 0.47, g: 0.48, b: 0.53, a: 1. });
    Rgba { r: c.r, g: c.g, b: c.b, a: 1. }.into()
}

/// A colour to pick: a 16px square with a hairline.
fn swatch(id: SharedString, color: &'static str, p: &Palette) -> Stateful<Div> {
    let c = dad_chart::canvas::parse_color(color).unwrap_or(dad_chart::canvas::Rgba::TRANSPARENT);
    let fill: Hsla = Rgba { r: c.r, g: c.g, b: c.b, a: c.a }.into();
    div().id(id).size(px(16.)).flex_none().rounded(px(4.)).bg(fill).border_1().border_color(p.border).cursor_pointer()
}

/// A floating layer's shadow (a menu, the drawing bar): weak and close,
/// never a glow.
fn float_shadow(p: &Palette) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: hsla(0., 0., 0., if p.dark { 0.45 } else { 0.12 }),
        offset: point(px(0.), px(6.)),
        blur_radius: px(16.),
        spread_radius: px(-2.),
        inset: false,
    }]
}
