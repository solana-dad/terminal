//! **Portfolio**: every wallet of the vault at once, with no title of its
//! own. What they are worth together and where it sits; each wallet's part,
//! a click away from its dialog (`wallet.rs`), and the pill that picks it to
//! trade, as the sidebar's box does; their tokens summed by mint, with who
//! holds each; and their trades in one list. Under the worth, what a wallet
//! does with what it holds: send, receive, burn (`transfer.rs`), and the
//! same from each holding's row, from the wallet that holds the most of it.
//! New wallet and Import sit on the tabs' line, at the right of Activity.
//! The old app's Wallets and Settings tabs live in the sidebar and in
//! Settings here.

use std::collections::HashMap;

use dad_desktop_engine::api::{Holding, WalletPage};
use dad_desktop_engine::dad_vault::WalletInfo;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit::component::{h_flex, v_flex};

use crate::pages::column;
use crate::pages::wallet::{allocation, sum_known, worth_view, Priced, Worth};
use crate::shell::{pick, Desk};
use crate::sidebar::{field, take};
use crate::add_wallet::{AddKind, AddWallet};
use crate::theme::{Pal, Palette};
use crate::transfer::{Holder, Mode, Transfers};
use crate::ui::{self, Size, Tone, TipExt as _};
use crate::fmt;
use crate::zoom::px;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Wallets,
    Holdings,
    Activity,
}

#[derive(Default)]
pub struct Portfolio {
    pub tab: Tab,
    /// A wallet's page: its holdings or its trades.
    pub wallet_tab: Tab,
    /// Holdings under a dollar shown too.
    pub small: bool,
    /// The send, burn and receive dialog, and the send on its way.
    pub transfer: Transfers,
    /// The add-a-wallet dialog, while it is open (dd_wallet.rs).
    pub add: Option<AddWallet>,
    /// What it held is let go the next time the desk draws.
    pub add_stale: bool,
    /// The wallet whose name is being typed over in the list.
    pub renaming: Option<String>,
}

/// A wallet's part of the whole.
struct Part {
    info: WalletInfo,
    worth: Worth,
}

impl Desk {
    pub fn portfolio_view(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.pal();
        if self.dev.wallets.is_empty() {
            // The first wallet: the one thing to do here, said once.
            return column(
                "portfolio",
                960.,
                v_flex().pt(px(64.)).items_center().child(
                    ui::empty(
                        "wallet",
                        "No wallet yet",
                        "Create a wallet on this computer, or import one you own. Keys stay encrypted in your vault.",
                        &p,
                    )
                    .py(px(0.))
                    .child(
                        h_flex()
                            .mt(px(16.))
                            .gap(px(8.))
                            .child(
                                ui::button_icon("portfolio-first-wallet", "plus", "Create wallet", Tone::Solid, Size::Md, &p, true)
                                    .on_click(cx.listener(|this, _, window, cx| this.open_add(AddKind::New, window, cx))),
                            )
                            .child(
                                ui::button_icon("portfolio-first-import", "key-round", "Import a key", Tone::Outlined, Size::Md, &p, true)
                                    .on_click(cx.listener(|this, _, window, cx| this.open_add(AddKind::Import, window, cx))),
                            ),
                    ),
                ),
            );
        }
        let wallets = self.dev.wallets.clone();
        let sol_usd = self.engine.sol_usd();
        let held: Vec<Option<Vec<Holding>>> = wallets.iter().map(|w| self.holdings_of(&w.address)).collect();
        // One `getMarkets` for every mint of every wallet.
        let rows = self.names_of(held.iter().flatten().flatten().map(|h| h.mint.clone()).collect());
        let days: Vec<Option<WalletPage>> = wallets.iter().map(|w| self.day_of(&w.address)).collect();

        // Each mint summed over the wallets, and who holds how much of it.
        let mut summed: HashMap<String, (Holding, usize)> = HashMap::new();
        let mut holders: HashMap<String, Vec<(String, f64)>> = HashMap::new();
        let parts: Vec<Part> = wallets
            .iter()
            .zip(&held)
            .zip(&days)
            .map(|((w, held), day)| {
                if let Some(held) = held {
                    let name = self.own_label(&w.address).unwrap_or_else(|| fmt::short_key(&w.address, 4, 4));
                    for h in held {
                        let (sum, n) = summed.entry(h.mint.clone()).or_insert_with(|| {
                            (Holding { mint: h.mint.clone(), decimals: h.decimals, ..Holding::default() }, 0)
                        });
                        sum.atoms = sum.atoms.saturating_add(h.atoms);
                        sum.amount += h.amount;
                        *n += 1;
                        holders.entry(h.mint.clone()).or_default().push((name.clone(), h.amount));
                    }
                }
                let priced = held.clone().map(|h| self.priced(h.into_iter().map(|h| (h, 1)).collect(), &rows));
                let totals = day.as_ref().and_then(|d| d.totals.as_ref());
                Part {
                    info: w.clone(),
                    worth: Worth {
                        sol: self.lamports_of(&w.address).map(|l| l as f64 / 1e9),
                        tokens_usd: priced.as_ref().map(|v| v.iter().filter_map(Priced::value).sum()),
                        tokens: priced.as_ref().map(Vec::len),
                        vol_usd: totals.map(|t| t.vol_usd),
                        trades: totals.map(|t| t.trades),
                        pnl_usd: day.as_ref().and_then(|d| d.perp.as_ref()).and_then(|p| p.realized_pnl_usd),
                        perp_vol_usd: day.as_ref().and_then(|d| d.perp.as_ref()).and_then(|p| p.vol_usd),
                        spot_pnl_usd: self.spot_pnl_of(&w.address, sol_usd),
                    },
                }
            })
            .collect();
        // The tokens of every wallet, one row per mint, once any wallet's
        // are known.
        let priced = held.iter().any(Option::is_some).then(|| {
            let mut v = self.priced(summed.into_values().collect(), &rows);
            for x in &mut v {
                if let Some(mut h) = holders.remove(&x.h.mint) {
                    h.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                    x.holders = h;
                }
            }
            v
        });
        let all = Worth {
            sol: sum_known(parts.iter().map(|x| x.worth.sol)),
            tokens_usd: priced.as_ref().map(|v| v.iter().filter_map(Priced::value).sum()),
            tokens: priced.as_ref().map(Vec::len),
            vol_usd: sum_known(parts.iter().map(|x| x.worth.vol_usd)),
            trades: sum_known(parts.iter().map(|x| x.worth.trades)),
            pnl_usd: sum_known(parts.iter().map(|x| x.worth.pnl_usd)),
            perp_vol_usd: sum_known(parts.iter().map(|x| x.worth.perp_vol_usd)),
            spot_pnl_usd: sum_known(parts.iter().map(|x| x.worth.spot_pnl_usd)),
        };
        let sol_wallets = parts.iter().filter(|x| x.worth.sol.is_some_and(|s| s > 0.)).count();
        let split = allocation(all.sol_usd(sol_usd), priced.as_deref());

        let tab = self.portfolio.tab;
        let tabs = ui::tabs(
            "portfolio-tabs",
            vec![
                (Tab::Wallets, "Wallets".into(), Some(wallets.len().to_string().into())),
                (Tab::Holdings, "Holdings".into(), all.tokens.map(|n| (n + 1).to_string().into())),
                (Tab::Activity, "Activity".into(), None),
            ],
            &tab,
            &p,
            pick(cx, |this, t: &Tab, _, cx| {
                this.portfolio.tab = *t;
                cx.notify();
            }),
        );
        let body = match tab {
            Tab::Wallets => self.wallets_table(&parts, sol_usd, &p, cx).into_any_element(),
            Tab::Holdings => {
                let failure = self.holdings_failure(wallets.iter().map(|w| w.address.as_str()));
                self.holdings_table(priced, all.sol, Some(sol_wallets), sol_usd, failure, &Holder::Vault, &p, cx).into_any_element()
            }
            Tab::Activity => {
                let addresses: Vec<String> = wallets.iter().map(|w| w.address.clone()).collect();
                self.activity_table(&addresses, &p, cx).into_any_element()
            }
        };

        column(
            "portfolio",
            960.,
            v_flex()
                .gap(px(24.))
                .pt(px(8.))
                .child(worth_view(self.portfolio_actions(&p, cx), &all, sol_usd, &split, &p))
                .child(
                    v_flex()
                        .child(
                            h_flex()
                                .px(px(8.))
                                .gap(px(8.))
                                .items_center()
                                .justify_between()
                                .border_b_1()
                                .border_color(p.border)
                                .child(tabs)
                                .child(self.add_wallet_buttons(&p, cx)),
                        )
                        .child(div().pt(px(4.)).child(body)),
                ),
        )
    }

    /// A wallet's name turns into a field, with its own name in it.
    fn start_rename(&mut self, address: String, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.dev.wallets.iter().find(|w| w.address == address).map(|w| w.label.clone()).unwrap_or_default();
        self.rename.update(cx, |s, cx| s.set_value(current, window, cx));
        self.portfolio.renaming = Some(address);
        let focus = self.rename.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    /// The name typed is kept for the wallet; an empty one leaves it as it
    /// was.
    pub fn finish_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(address) = self.portfolio.renaming.take() else { return };
        let label = take(&self.rename, window, cx);
        let label = label.trim();
        if !label.is_empty() {
            self.device.rename(address, label.to_string());
        }
        cx.notify();
    }

    /// New wallet and Import, on the tabs' line and at the right of them:
    /// each opens the dialog that adds it (`add_wallet.rs`).
    fn add_wallet_buttons(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .gap(px(4.))
            .child(
                ui::button_icon("portfolio-new-wallet", "plus", "New wallet", Tone::Filled, Size::Sm, p, true)
                    .on_click(cx.listener(|this, _, window, cx| this.open_add(AddKind::New, window, cx))),
            )
            .child(
                ui::button_icon("portfolio-import-wallet", "key-round", "Import", Tone::Quiet, Size::Sm, p, true)
                    .on_click(cx.listener(|this, _, window, cx| this.open_add(AddKind::Import, window, cx))),
            )
    }
    /// Send, receive, burn: from the wallet that trades, another a click
    /// away in the dialog.
    fn portfolio_actions(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let action = |id: &'static str, icon: &'static str, label: &'static str, mode: Mode, hint: &'static str| {
            ui::button_icon(id, icon, label, Tone::Filled, Size::Md, p, true)
                .tip(hint)
                .on_click(cx.listener(move |this, _, window, cx| this.open_transfer(mode, None, None, window, cx)))
        };
        h_flex()
            .gap(px(8.))
            .child(action("portfolio-send", "send", "Send", Mode::Send, "SOL or a token to another wallet"))
            .child(action("portfolio-receive", "download", "Receive", Mode::Receive, "A wallet's address, to copy"))
            .child(action("portfolio-burn", "flame", "Burn", Mode::Burn, "Destroy tokens, and close their account for its rent"))
    }

    /// Each wallet's part: its pill picks it to trade, a click opens it.
    fn wallets_table(&self, parts: &[Part], sol_usd: Option<f64>, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let right = |w: f32, text: &'static str| div().w(px(w)).flex().justify_end().child(ui::th(text, p));
        let head = h_flex()
            .h(px(34.))
            .px(px(12.))
            .gap(px(12.))
            .items_center()
            .border_b_1()
            .border_color(p.border)
            .mb(px(4.))
            .child(div().flex_1().child(ui::th("Wallet", p)))
            .child(right(COL, "SOL"))
            .child(right(COL, "Tokens"))
            .child(right(DAY, "Spot PnL/Vol"))
            .child(right(DAY, "Perp PnL/Vol"))
            .child(right(COL, "Value"));
        let mut list = v_flex().child(head);
        let worth: Vec<Option<f64>> = parts.iter().map(|x| x.worth.total(sol_usd)).collect();
        let total = sum_known(worth.iter().copied()).filter(|t| *t > 0.);
        let faint = |text: String| div().text_size(px(12.)).text_color(p.muted).child(text);
        // A day's PnL over its volume, signed and toned.
        let pnl = |v: Option<f64>| {
            div()
                .text_color(v.map_or(p.faint, |v| p.tone(v)))
                .child(v.map_or_else(|| fmt::NONE.into(), |v| fmt::usd_signed(v, true)))
        };
        let vol = |v: Option<f64>| faint(v.map_or_else(|| fmt::NONE.into(), fmt::usd));
        for (i, x) in parts.iter().enumerate() {
            let address = x.info.address.clone();
            let name = self.own_label(&address).unwrap_or_default();
            let share = worth[i].zip(total).map(|(w, t)| w / t * 100.);
            let open = address.clone();
            let hover = p.hover;
            let text = p.text;
            let added = match fmt::ago(x.info.created as i64).as_str() {
                "now" => "· added just now".to_string(),
                a if a == fmt::NONE => String::new(),
                a => format!("· added {a} ago"),
            };
            let group: SharedString = format!("wallet-part-{i}").into();
            let renaming = self.portfolio.renaming.as_deref() == Some(address.as_str());
            let mark: SharedString = format!("wallet-copy:{address}").into();
            let done = ui::copied(&mark);
            let (copy_address, rename_address) = (address.clone(), address.clone());
            let title = if renaming {
                div()
                    .id(("wallet-rename", i))
                    .w(px(200.))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(field(&self.rename, p))
                    .into_any_element()
            } else {
                h_flex()
                    .gap(px(4.))
                    .items_center()
                    .min_w_0()
                    .child(div().truncate().font_weight(FontWeight::MEDIUM).child(name.clone()))
                    .child(
                        div()
                            .id(("wallet-rename-btn", i))
                            .size(px(20.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(4.))
                            .invisible()
                            .group_hover(group.clone(), |s| s.visible())
                            .hover(move |s| s.bg(hover))
                            .tip("Rename")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.start_rename(rename_address.clone(), window, cx);
                            }))
                            .child(ui::icon("pencil").size(px(12.)).text_color(p.muted)),
                    )
                    .into_any_element()
            };
            list = list.child(
                h_flex()
                    .id(("wallet-part", i))
                    .group(group.clone())
                    .h(px(56.))
                    .px(px(12.))
                    .gap(px(12.))
                    .items_center()
                    .rounded(px(6.))
                    .text_size(px(13.))
                    .font_features(ui::tabular())
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, _, cx| this.open_wallet(open.clone(), cx)))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(12.))
                            .child(ui::avatar(&address, &name, 32., p))
                            .child(
                                v_flex()
                                    .min_w_0()
                                    .gap(px(2.))
                                    .child(title)
                                    .child(
                                        h_flex()
                                            .min_w_0()
                                            .gap(px(8.))
                                            .text_size(px(11.5))
                                            .text_color(p.muted)
                                            .child(
                                                h_flex()
                                                    .id(("wallet-copy", i))
                                                    .flex_none()
                                                    .gap(px(4.))
                                                    .items_center()
                                                    .cursor_pointer()
                                                    .hover(move |s| s.text_color(text))
                                                    .tip(format!("{address}\nclick to copy"))
                                                    .on_click(move |_, window, cx| {
                                                        cx.stop_propagation();
                                                        ui::copy(mark.clone(), copy_address.clone(), window, cx);
                                                    })
                                                    .child(fmt::short_key(&address, 4, 4))
                                                    .child(
                                                        ui::copy_icon(done, 11., p.faint, p)
                                                            .when(!done, |d| {
                                                                d.invisible().group_hover(group.clone(), |s| s.visible())
                                                            }),
                                                    ),
                                            )
                                            .child(div().truncate().text_color(p.faint).invisible().group_hover(group, |s| s.visible()).child(added)),
                                    ),
                            ),
                    )
                    .child(
                        v_flex()
                            .w(px(COL))
                            .items_end()
                            .child(x.worth.sol.map_or_else(|| fmt::NONE.into(), fmt::sol_bare))
                            .child(faint(fmt::opt_usd(x.worth.sol_usd(sol_usd)))),
                    )
                    .child(
                        v_flex()
                            .w(px(COL))
                            .items_end()
                            .child(fmt::opt_usd(x.worth.tokens_usd))
                            .child(faint(x.worth.tokens.map_or_else(|| fmt::NONE.into(), |n| plural(n, "token", "tokens")))),
                    )
                    .child(
                        v_flex()
                            .id(("wallet-spot", i))
                            .w(px(DAY))
                            .items_end()
                            .when_some(x.worth.trades, |d, n| d.tip(plural(n as usize, "trade", "trades")))
                            .child(pnl(x.worth.spot_pnl_usd))
                            .child(vol(x.worth.vol_usd)),
                    )
                    .child(
                        v_flex()
                            .w(px(DAY))
                            .items_end()
                            .child(pnl(x.worth.pnl_usd))
                            .child(vol(x.worth.perp_vol_usd)),
                    )
                    .child(
                        v_flex()
                            .w(px(COL))
                            .items_end()
                            .child(div().font_weight(FontWeight::MEDIUM).child(fmt::opt_usd(worth[i])))
                            .when_some(share, |d, s| {
                                d.child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(p.faint)
                                        .child(if s < 1. { "<1%".to_string() } else { format!("{s:.0}%") }),
                                )
                            }),
                    ),
            );
        }
        list
    }
}

/// The width of a figure's column in the wallets' table.
const COL: f32 = 88.;
/// The width of a day's volume and PnL column.
const DAY: f32 = 104.;

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}
