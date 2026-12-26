//! What the app keeps between runs, in `desktop.json` in the app's data
//! directory ([`settings_path`]): the solana.dad key and the trader's own
//! RPC (`dad`), the priority fee and how swaps are sent, the wallet file's place, set in Settings; the
//! theme, the sidebar and the wallets it picked to trade, the slippage, the
//! recent markets, the pages open as tabs.
//!
//! The solana.dad key is in the clear there, as a CLI keeps its token, in a
//! file only its owner reads (`0600` on Unix): it reads data, never a
//! wallet. The wallets' keys are in the vault,
//! encrypted. An older file's `session` and `dev` (the 0fees.trade
//! account's) are passed over and dropped at the next write; `dad.host`
//! holds solana.dad's host for development, which no window shows.

use std::path::{Path, PathBuf};

use dad_desktop_engine::dad_vault::{blank_beside, device, read_private, write_private, Policy};
use dad_desktop_engine::{settings_path, Config, Connection};
use serde::{Deserialize, Serialize};

use crate::fps::Badge;
use crate::order::{self, PresetSet};
use crate::pages::monitor_filter::BoardFilter;
use crate::sidebar::SidebarPage;
use crate::theme::Appearance;

pub const SIDEBAR_DEFAULT: f32 = 256.;
pub const SIDEBAR_MIN: f32 = 224.;
pub const SIDEBAR_MAX: f32 = 400.;
/// Recents kept for the search.
const RECENTS: usize = 8;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Recent {
    pub id: String,
    pub perp: bool,
    pub name: String,
    pub symbol: String,
}

/// A wallet the Tracker follows, and what of it is told.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Tracked {
    pub address: String,
    /// The trader's name for it; empty for its address, short.
    pub name: String,
    pub trades: bool,
    pub perps: bool,
    pub deploys: bool,
    /// Trades and fills worth less, in USD, are left out; 0 for all.
    pub min_usd: f64,
    /// Nothing of it is heard, nor asked of DAD.
    pub muted: bool,
}

impl Default for Tracked {
    fn default() -> Self {
        Tracked {
            address: String::new(),
            name: String::new(),
            trades: true,
            perps: true,
            deploys: true,
            min_usd: 0.,
            muted: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Prefs {
    /// Where the engine connects: a solana.dad key or none (free), an RPC
    /// of the trader's own or none.
    pub dad: Connection,
    /// The priority fee, the preflight, the protected path.
    pub connection: Config,
    /// The wallet file, when not the platform's.
    pub vault: Option<PathBuf>,
    pub appearance: Appearance,
    /// What the title bar's badge shows: the ping, or the frame rate.
    pub badge: Badge,
    /// The window's zoom, 1 for the design's size: Ctrl + and Ctrl −.
    pub zoom: f32,
    pub sidebar_open: bool,
    pub sidebar_width: f32,
    /// The sidebar's tab: the holdings of every wallet, or the wallets.
    pub sidebar_page: SidebarPage,
    /// The wallets that trade, by address: picked in the sidebar. An
    /// address the vault no longer holds is passed over.
    pub trading: Vec<String>,
    /// The order panel's slippage, in basis points.
    pub slippage_bps: u32,
    /// The order panel's quick amounts, five sets (`order.rs`), and the set
    /// in use.
    pub presets: Vec<PresetSet>,
    pub preset: usize,
    /// The perp panel's quick collaterals, in dollars.
    pub perp_quick: Vec<String>,
    /// Whether a swap waits in the device's review; off, it signs and sends at
    /// once, still within the signer's policy. A send and a perp order always
    /// wait.
    pub ask_review: bool,
    /// The signer's caps, set in Settings › Signing: the most a swap may bid
    /// in priority fee (lamports) and the most slippage it may allow (bps).
    pub max_fee_lamports: u64,
    pub max_slippage_bps: u16,
    pub recents: Vec<Recent>,
    /// The tabs of the title bar, in order, each its page's key
    /// (`Page::key`). A bare mint is a token's, as they were kept when only
    /// tokens had tabs.
    pub tabs: Vec<String>,
    /// Monitor's filters, a set a column.
    #[serde(alias = "discoverFilters")]
    pub monitor_filters: [BoardFilter; 3],
    /// Whether each of Monitor's columns holds still under the pointer.
    #[serde(alias = "discoverPause")]
    pub monitor_pause: [bool; 3],
    /// The wallets the Tracker follows, in the order added
    /// (`tracker.rs`): what they did is in `tracker.json`.
    pub tracked: Vec<Tracked>,
    /// Whether the Tracker's actions show as the system's notifications
    /// while the window is in the background.
    pub notify_os: bool,
    #[serde(skip)]
    path: PathBuf,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            dad: Connection::default(),
            connection: Config::default(),
            vault: None,
            appearance: Appearance::System,
            badge: Badge::default(),
            zoom: 1.,
            sidebar_open: true,
            sidebar_width: SIDEBAR_DEFAULT,
            sidebar_page: SidebarPage::default(),
            trading: Vec::new(),
            slippage_bps: 1_000,
            presets: order::default_sets(),
            preset: 0,
            perp_quick: order::PERP_QUICK.iter().map(|s| s.to_string()).collect(),
            ask_review: true,
            max_fee_lamports: Policy::default().max_priority_lamports,
            max_slippage_bps: Policy::default().max_slippage_bps,
            recents: Vec::new(),
            tabs: Vec::new(),
            monitor_filters: Default::default(),
            monitor_pause: [true; 3],
            tracked: Vec::new(),
            notify_os: true,
            path: PathBuf::new(),
        }
    }
}

impl Prefs {
    /// What [`settings_path`] holds, or the defaults.
    pub fn load() -> Prefs {
        let path = settings_path();
        let mut p = read_private::<Prefs>(&path).cleaned();
        p.path = path;
        p
    }

    /// A `desktop.json`'s bytes, cleaned: what does not read is the
    /// defaults.
    #[cfg(test)]
    fn read(bytes: &[u8]) -> Prefs {
        serde_json::from_slice::<Prefs>(bytes).unwrap_or_default().cleaned()
    }

    /// What was read, within what the app takes.
    fn cleaned(self) -> Prefs {
        let mut p = self;
        p.dad = p.dad.clean();
        let caps = clean_policy(p.max_fee_lamports, p.max_slippage_bps as u32);
        p.max_fee_lamports = caps.max_priority_lamports;
        p.max_slippage_bps = caps.max_slippage_bps;
        p.connection = clean(p.connection, caps.max_priority_lamports);
        p.vault = p.vault.and_then(|v| clean_vault(&v.to_string_lossy()));
        p.sidebar_width = p.sidebar_width.clamp(SIDEBAR_MIN, SIDEBAR_MAX);
        p.zoom = crate::zoom::set(p.zoom);
        p.slippage_bps = p
            .slippage_bps
            .clamp(SLIPPAGE_CAP_FLOOR, SLIPPAGE_CAP_CEILING)
            .min(caps.max_slippage_bps as u32);
        p.presets = order::clean_sets(p.presets);
        p.preset = p.preset.min(order::SETS - 1);
        p.perp_quick = order::clean_quick(p.perp_quick, &order::PERP_QUICK);
        p
    }

    /// The data directory moved from `from` to `to`
    /// ([`device::migrate_data_dir`]): a wallet file named inside it is
    /// named where it is now. Whether it was.
    pub fn moved(&mut self, from: &Path, to: &Path) -> bool {
        let Some(rest) = self.vault.as_deref().and_then(|v| v.strip_prefix(from).ok()) else {
            return false;
        };
        self.vault = clean_vault(&to.join(rest).to_string_lossy());
        true
    }

    /// The caps the signer holds: what Settings › Signing keeps.
    pub fn policy(&self) -> Policy {
        clean_policy(self.max_fee_lamports, self.max_slippage_bps as u32)
    }

    /// Written whole, through a file beside it, readable by its owner alone:
    /// it holds the solana.dad key.
    pub fn save(&self) {
        let Ok(json) = serde_json::to_vec_pretty(self) else { return };
        let _ = write_private(&self.path, &json);
    }

    /// Another key or RPC, kept. The one it takes the place of, or that was
    /// taken out, goes from the settings kept beside too (those that did not
    /// read): the key, and the RPC's address, which may hold a token.
    pub fn set_dad(&mut self, dad: Connection) {
        let old = std::mem::replace(&mut self.dad, dad);
        self.save();
        for (names, old, new) in [
            (&["key", "apiKey"][..], old.key, &self.dad.key),
            (&["rpc"][..], old.rpc, &self.dad.rpc),
        ] {
            if let Some(gone) = old.filter(|old| Some(old) != new.as_ref()) {
                let _ = blank_beside(&self.path, names, &gone);
            }
        }
    }

    /// The wallet file to open: the one Settings named, else the platform's.
    pub fn vault_path(&self) -> PathBuf {
        self.vault.clone().unwrap_or_else(device::default_path)
    }

    pub fn remember(&mut self, r: Recent) {
        self.recents.retain(|x| x.id != r.id);
        self.recents.insert(0, r);
        self.recents.truncate(RECENTS);
        self.save();
    }
}

/// The most the caps may be set to: a fee of a whole SOL, slippage of 100 %.
/// Past these a cap is no cap, and a mistyped digit would be a loss.
pub const FEE_CAP_CEILING: u64 = 1_000_000_000;
pub const SLIPPAGE_CAP_CEILING: u32 = 10_000;
/// The least: a swap must still be able to pay a fee and move a little.
pub const FEE_CAP_FLOOR: u64 = 1_000;
pub const SLIPPAGE_CAP_FLOOR: u32 = 10;

/// The caps as typed, held between what a swap needs and what a typo could
/// cost.
pub fn clean_policy(max_fee_lamports: u64, max_slippage_bps: u32) -> Policy {
    Policy {
        max_priority_lamports: max_fee_lamports.clamp(FEE_CAP_FLOOR, FEE_CAP_CEILING),
        max_slippage_bps: max_slippage_bps.clamp(SLIPPAGE_CAP_FLOOR, SLIPPAGE_CAP_CEILING) as u16,
    }
}

/// A slippage cap as typed, in percent (`12`, `12.5`, `12%`), into basis
/// points. Anything that does not read is none.
pub fn parse_percent_bps(s: &str) -> Option<u32> {
    let s = s.trim().trim_end_matches('%').trim().replace(',', ".");
    let v: f64 = s.parse().ok()?;
    (v.is_finite() && v > 0.).then(|| (v * 100.).round().min(u32::MAX as f64) as u32)
}

/// The sending settings as the engine wants them: a fee within `max_fee`,
/// the signer's cap.
pub fn clean(c: Config, max_fee: u64) -> Config {
    Config {
        priority_lamports: c.priority_lamports.min(max_fee),
        ..c
    }
}

/// A wallet file as typed: blanks and quotes off, a folder's `vault.json`.
/// Empty, or the platform's own: none.
pub fn clean_vault(s: &str) -> Option<PathBuf> {
    let s = s.trim().trim_matches(|c| c == '"' || c == '\'');
    if s.is_empty() {
        return None;
    }
    let p = Path::new(s);
    let p = if p.is_dir() || s.ends_with(['/', '\\']) { p.join("vault.json") } else { p.to_path_buf() };
    (p != device::default_path()).then_some(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fee_is_held_under_the_signers_cap() {
        let c = clean(
            Config { priority_lamports: u64::MAX, skip_preflight: true, mev_protection: true },
            Policy::default().max_priority_lamports,
        );
        assert!(c.skip_preflight);
        assert!(c.mev_protection);
        assert_eq!(c.priority_lamports, Policy::default().max_priority_lamports);
        let own = clean(Config { priority_lamports: 50_000, ..Config::default() }, 30_000);
        assert_eq!(own.priority_lamports, 30_000, "the fee follows the cap down");
    }

    /// A `desktop.json` of solana.dad's desktop, before the account.
    const OLD: &str = r#"{
        "connection": {"host": "rpc.solana.dad", "apiKey": "dad_0123", "priorityLamports": 50000,
                       "skipPreflight": true, "mevProtection": false},
        "trading": ["W1", "W2"], "slippageBps": 300, "appearance": "dark"
    }"#;

    #[test]
    fn an_old_file_keeps_its_choices_and_loses_its_key_and_host() {
        let p = Prefs::read(OLD.as_bytes());
        assert_eq!(p.connection.priority_lamports, 50_000);
        assert!(p.connection.skip_preflight);
        assert_eq!(p.trading, ["W1", "W2"]);
        assert_eq!(p.slippage_bps, 300);
        assert_eq!(p.dad, Connection::default(), "free until a key is typed in Settings");
        let written = serde_json::to_string(&p).unwrap();
        assert!(!written.contains("dad_0123") && !written.contains("apiKey"), "the key is not written back");
        assert!(!written.contains("rpc.solana.dad") && !written.contains("\"host\""));
    }

    #[test]
    fn a_0fees_session_is_dropped_and_a_key_and_rpc_are_kept() {
        let p = Prefs::read(
            br#"{"session": "s3ss", "dev": {"portal": "http://127.0.0.1:8787"},
                 "dad": {"key": " k3y ", "rpc": "https://node.example/t0k"}}"#,
        );
        assert_eq!(p.dad.key.as_deref(), Some("k3y"));
        assert_eq!(p.dad.rpc_url().as_deref(), Some("https://node.example/t0k"));
        let written = serde_json::to_string(&p).unwrap();
        assert!(!written.contains("s3ss") && !written.contains("\"dev\""), "the 0fees account is gone");
        let back = Prefs::read(written.as_bytes());
        assert_eq!(back.dad, p.dad);
        assert_eq!(Prefs::read(br#"{"dad": {"key": "  ", "rpc": "node"}}"#).dad, Connection::default());
        assert_eq!(Prefs::read(b"not json").dad, Connection::default());
    }

    /// It holds the solana.dad key: its owner's alone, whatever the file
    /// it replaces allowed.
    #[cfg(unix)]
    #[test]
    fn the_settings_are_written_for_their_owner_alone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("terminal-prefs-{}", std::process::id()));
        let path = dir.join("desktop.json");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, b"{}").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let dad = Connection { key: Some("k3y".into()), ..Connection::default() };
        Prefs { path: path.clone(), dad, ..Prefs::default() }.save();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(Prefs::read(&std::fs::read(&path).unwrap()).dad.key.as_deref(), Some("k3y"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Red: a key taken out in Settings stayed in the settings that had not
    /// read, kept beside.
    #[test]
    fn a_key_taken_out_is_in_no_file_kept_beside() {
        let dir = std::env::temp_dir().join(format!("terminal-key-out-{}", std::process::id()));
        let path = dir.join("desktop.json");
        std::fs::create_dir_all(&dir).unwrap();
        // Another version's: the zoom does not read.
        let kept = r#"{"dad":{"key":"dad_0123456","rpc":"https://node.example/t0k"},"zoom":"big","tabs":["monitor"]}"#;
        std::fs::write(&path, kept).unwrap();
        let mut p = Prefs { path: path.clone(), ..read_private::<Prefs>(&path) };
        assert_eq!(p.dad, Connection::default(), "it did not read");
        let beside = || std::fs::read_to_string(dir.join("desktop.unread")).unwrap();
        let typed = Connection { key: Some("dad_0123456".into()), ..Connection::default() };
        p.set_dad(typed);
        assert_eq!(beside(), kept, "nothing was taken out");
        p.set_dad(Connection::default());
        assert_eq!(beside(), kept.replace("dad_0123456", ""), "the key alone");
        p.set_dad(Connection { rpc: Some("https://other.example".into()), ..Connection::default() });
        p.set_dad(Connection::default());
        assert!(!beside().contains("t0k") && beside().contains("monitor"));
        assert!(!std::fs::read_to_string(&path).unwrap().contains("dad_0123456"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_wallet_file_in_the_moved_directory_follows_it() {
        let from = std::env::temp_dir().join("old-dir");
        let to = std::env::temp_dir().join("new-dir");
        let mut p = Prefs { vault: Some(from.join("other.json")), ..Prefs::default() };
        assert!(p.moved(&from, &to));
        assert_eq!(p.vault, Some(to.join("other.json")));
        let elsewhere = std::env::temp_dir().join("elsewhere.json");
        let mut p = Prefs { vault: Some(elsewhere.clone()), ..Prefs::default() };
        assert!(!p.moved(&from, &to));
        assert_eq!(p.vault, Some(elsewhere), "one outside it stays");
    }

    #[test]
    fn caps_are_held_within_bounds() {
        let p = clean_policy(0, 0);
        assert_eq!((p.max_priority_lamports, p.max_slippage_bps), (FEE_CAP_FLOOR, SLIPPAGE_CAP_FLOOR as u16));
        let p = clean_policy(u64::MAX, u32::MAX);
        assert_eq!(
            (p.max_priority_lamports, p.max_slippage_bps as u32),
            (FEE_CAP_CEILING, SLIPPAGE_CAP_CEILING)
        );
        assert_eq!(clean_policy(25_000_000, 1_500).max_priority_lamports, 25_000_000);
        assert_eq!(Prefs::default().policy(), Policy::default());
    }

    #[test]
    fn a_percent_reads_as_basis_points() {
        assert_eq!(parse_percent_bps("12"), Some(1_200));
        assert_eq!(parse_percent_bps(" 12.5 % "), Some(1_250));
        assert_eq!(parse_percent_bps("0,5"), Some(50));
        assert_eq!(parse_percent_bps("0"), None);
        assert_eq!(parse_percent_bps("-3"), None);
        assert_eq!(parse_percent_bps("lots"), None);
        assert_eq!(parse_percent_bps(""), None);
    }

    #[test]
    fn a_wallet_file_is_a_file() {
        assert_eq!(clean_vault("  "), None);
        assert_eq!(clean_vault(&device::default_path().display().to_string()), None, "the platform's is none");
        let dir = std::env::temp_dir();
        assert_eq!(clean_vault(&format!("\"{}\"", dir.display())), Some(dir.join("vault.json")));
        assert_eq!(clean_vault("nowhere/yet/"), Some(Path::new("nowhere/yet/").join("vault.json")));
        assert_eq!(clean_vault("w.json"), Some(PathBuf::from("w.json")));
    }

    #[test]
    fn old_files_read_with_the_defaults() {
        let p: Prefs = serde_json::from_str(r#"{"appearance":"dark","recents":[]}"#).unwrap();
        assert_eq!(p.connection, Config::default());
        assert_eq!(p.vault, None);
        assert_eq!(p.zoom, 1.);
        assert!(p.ask_review, "an order is reviewed unless told otherwise");
    }
}
