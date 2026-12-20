//! What the window draws with that is not code: Geist (the face, OFL),
//! Lucide icons redrawn at a 1.5 stroke (ISC) and the launchpads' own
//! icons, as their sites serve them. All are in the binary; the components'
//! own icons come from gpui-kit's set behind them.

use std::borrow::Cow;
use std::sync::{Arc, OnceLock};

use gpui_kit::{App, AssetSource, Image, ImageFormat, Result, SharedString};

macro_rules! icons {
    ($($name:literal),* $(,)?) => {
        const ICONS: &[(&str, &[u8])] = &[
            $((concat!("app/", $name, ".svg"), include_bytes!(concat!("../assets/icons/", $name, ".svg")))),*
        ];
    };
}

icons!(
    "activity", "arrow-down", "arrow-left", "arrow-left-right", "arrow-right", "arrow-up-down", "bot", "brand-x", "briefcase",
    "chart-candlestick", "chart-no-axes-column", "check", "chevron-down", "chevron-left", "chevron-right", "chevron-up", "circle-alert",
    "clock", "coins", "copy", "crosshair", "download", "droplet", "ellipsis", "external-link", "eye-off", "eye",
    "flame", "fuel", "globe", "house", "key-round", "layers", "lock-open", "lock", "log-in", "magnet", "maximize-2", "minus",
    "monitor", "moon", "mouse-pointer-2", "package", "panel-left", "pause", "pencil", "play", "plus", "radar",
    "redo-2", "refresh-cw", "search", "send", "settings", "shield-check", "sliders-horizontal", "star", "sun", "trash",
    "trending-down", "trending-up", "undo-2", "user-round", "wallet", "x", "zap", "corner-down-left",
);

const FONTS: [&[u8]; 6] = [
    include_bytes!("../assets/fonts/Geist.ttf"),
    include_bytes!("../assets/fonts/Geist-Medium.ttf"),
    include_bytes!("../assets/fonts/Geist-SemiBold.ttf"),
    include_bytes!("../assets/fonts/Geist-Bold.ttf"),
    include_bytes!("../assets/fonts/GeistMono.ttf"),
    include_bytes!("../assets/fonts/GeistMono-Medium.ttf"),
];

pub const SANS: &str = "Geist";
pub const MONO: &str = "Geist Mono";

pub fn register_fonts(cx: &App) {
    let fonts = FONTS.iter().map(|f| Cow::Borrowed(*f)).collect();
    if let Err(e) = cx.text_system().add_fonts(fonts) {
        eprintln!("fonts: {e}");
    }
}

/// terminal's mark, 256 px a side: the violet to green tile.
pub const BRAND_PNG: &[u8] = include_bytes!("../assets/brand/terminal.png");

static BRAND: OnceLock<Arc<Image>> = OnceLock::new();

/// terminal's mark, made once, kept for the run.
pub fn brand() -> Arc<Image> {
    BRAND.get_or_init(|| Arc::new(Image::from_bytes(ImageFormat::Png, BRAND_PNG.to_vec()))).clone()
}

/// The window's icon (X11 shows it): the mark, decoded.
pub fn window_icon() -> Option<Arc<image::RgbaImage>> {
    image::load_from_memory_with_format(BRAND_PNG, image::ImageFormat::Png).ok().map(|i| Arc::new(i.to_rgba8()))
}

/// An icon of this app's set, by name: `icon("wallet")`.
pub fn path(name: &str) -> SharedString {
    format!("app/{name}.svg").into()
}

/// The launchpads' icons, 64 px a side, by file, and whether each is a
/// tile, to be cut round, rather than a mark drawn on nothing. Mayhem's is
/// Pump.fun's pill in red; Bonkers runs on LetsBonk's and the coins that
/// leave LaunchLab for Raydium's CPMM keep Raydium's.
const LAUNCHPADS: &[(&str, ImageFormat, bool, &[u8])] = &[
    ("pump", ImageFormat::Png, false, include_bytes!("../assets/launchpads/pump.png")),
    ("mayhem", ImageFormat::Png, false, include_bytes!("../assets/launchpads/mayhem.png")),
    ("bonk", ImageFormat::Png, true, include_bytes!("../assets/launchpads/bonk.png")),
    ("bags", ImageFormat::Png, true, include_bytes!("../assets/launchpads/bags.png")),
    ("jupiter", ImageFormat::Png, true, include_bytes!("../assets/launchpads/jupiter.png")),
    ("moonshot", ImageFormat::Png, true, include_bytes!("../assets/launchpads/moonshot.png")),
    ("moonit", ImageFormat::Png, true, include_bytes!("../assets/launchpads/moonit.png")),
    ("heaven", ImageFormat::Png, true, include_bytes!("../assets/launchpads/heaven.png")),
    ("boop", ImageFormat::Png, true, include_bytes!("../assets/launchpads/boop.png")),
    ("raydium", ImageFormat::Png, false, include_bytes!("../assets/launchpads/raydium.png")),
    ("rise", ImageFormat::Png, true, include_bytes!("../assets/launchpads/rise.png")),
    ("stonkfun", ImageFormat::Png, true, include_bytes!("../assets/launchpads/stonkfun.png")),
    ("float", ImageFormat::Png, true, include_bytes!("../assets/launchpads/float.png")),
    ("onlymeme", ImageFormat::Png, true, include_bytes!("../assets/launchpads/onlymeme.png")),
    ("bond", ImageFormat::Png, true, include_bytes!("../assets/launchpads/bond.png")),
    ("machinefun", ImageFormat::Png, true, include_bytes!("../assets/launchpads/machinefun.png")),
    ("pve", ImageFormat::Png, false, include_bytes!("../assets/launchpads/pve.png")),
    ("tendies", ImageFormat::Png, true, include_bytes!("../assets/launchpads/tendies.png")),
    ("noah", ImageFormat::Png, true, include_bytes!("../assets/launchpads/noah.png")),
    ("memehub", ImageFormat::Png, false, include_bytes!("../assets/launchpads/memehub.png")),
    ("steady", ImageFormat::Png, true, include_bytes!("../assets/launchpads/steady.png")),
    ("meth", ImageFormat::Png, true, include_bytes!("../assets/launchpads/meth.png")),
    ("techfun", ImageFormat::Png, true, include_bytes!("../assets/launchpads/techfun.png")),
    ("charm", ImageFormat::Png, false, include_bytes!("../assets/launchpads/charm.png")),
    ("axis", ImageFormat::Png, true, include_bytes!("../assets/launchpads/axis.png")),
    ("protocol404", ImageFormat::Png, true, include_bytes!("../assets/launchpads/protocol404.png")),
    ("coinbarrel", ImageFormat::Png, true, include_bytes!("../assets/launchpads/coinbarrel.png")),
    ("etchy", ImageFormat::Png, false, include_bytes!("../assets/launchpads/etchy.png")),
    ("leash", ImageFormat::Png, true, include_bytes!("../assets/launchpads/leash.png")),
    ("higherfun", ImageFormat::Png, false, include_bytes!("../assets/launchpads/higherfun.png")),
    ("comet", ImageFormat::Png, true, include_bytes!("../assets/launchpads/comet.png")),
    ("nyraa", ImageFormat::Png, true, include_bytes!("../assets/launchpads/nyraa.png")),
    ("swarms", ImageFormat::Png, true, include_bytes!("../assets/launchpads/swarms.png")),
    ("americafun", ImageFormat::Png, false, include_bytes!("../assets/launchpads/americafun.png")),
    ("trix", ImageFormat::Png, true, include_bytes!("../assets/launchpads/trix.png")),
    ("surge", ImageFormat::Png, false, include_bytes!("../assets/launchpads/surge.png")),
    ("memeland", ImageFormat::Png, true, include_bytes!("../assets/launchpads/memeland.png")),
    ("commodities", ImageFormat::Png, true, include_bytes!("../assets/launchpads/commodities.png")),
    ("meteora", ImageFormat::Svg, false, include_bytes!("../assets/launchpads/meteora.svg")),
    ("rings", ImageFormat::Svg, false, include_bytes!("../assets/launchpads/rings.svg")),
    ("basket", ImageFormat::Svg, true, include_bytes!("../assets/launchpads/basket.svg")),
    ("launchonrise", ImageFormat::Svg, false, include_bytes!("../assets/launchpads/launchonrise.svg")),
    ("hold", ImageFormat::Svg, true, include_bytes!("../assets/launchpads/hold.svg")),
];

static LAUNCHPAD_IMAGES: OnceLock<Vec<Arc<Image>>> = OnceLock::new();

/// The file of a launchpad's icon, by the name the tape gives it.
fn launchpad_file(platform: &str) -> Option<&'static str> {
    Some(match platform {
        "Pumpfun" | "Pumpswap" => "pump",
        "Mayhem" => "mayhem",
        "LetsBonk" | "Bonkers" => "bonk",
        "Bags" => "bags",
        "JupiterStudio" => "jupiter",
        "Moonshot" => "moonshot",
        "Moonit" => "moonit",
        "Heaven" => "heaven",
        "Boopfun" => "boop",
        "RaydiumLaunchpad" | "RaydiumCPMM" => "raydium",
        "MeteoraDBC" | "MeteoraDammV2" => "meteora",
        "Rise" => "rise",
        "StonkFun" => "stonkfun",
        "Float" => "float",
        "RingsLaunch" => "rings",
        "Basket" => "basket",
        "Onlymeme" => "onlymeme",
        "Bond" => "bond",
        "MachineFun" => "machinefun",
        "PvE" => "pve",
        "Tendies" => "tendies",
        "Noah" => "noah",
        "Memehub" => "memehub",
        "Steady" => "steady",
        "MethMarkets" => "meth",
        "HigherFun" => "higherfun",
        "MemeLand" => "memeland",
        "TechFun" => "techfun",
        "Commodities" => "commodities",
        "Charm" => "charm",
        "Axis" => "axis",
        "Protocol404" => "protocol404",
        "LaunchOnRise" => "launchonrise",
        "Coinbarrel" => "coinbarrel",
        "Etchy" => "etchy",
        "Hold" => "hold",
        "Leash" => "leash",
        "TRiX" => "trix",
        "Surge" => "surge",
        "Swarms" => "swarms",
        "AmericaFun" => "americafun",
        "Comet" => "comet",
        "Nyraa" => "nyraa",
        _ => return None,
    })
}

/// A launchpad's icon, by the name the tape gives it, and whether it is a
/// tile, to be cut round; made once, kept for the run.
pub fn launchpad(platform: &str) -> Option<(Arc<Image>, bool)> {
    let file = launchpad_file(platform)?;
    let images = LAUNCHPAD_IMAGES.get_or_init(|| {
        LAUNCHPADS
            .iter()
            .map(|(_, format, _, bytes)| Arc::new(Image::from_bytes(*format, bytes.to_vec())))
            .collect()
    });
    let at = LAUNCHPADS.iter().position(|(name, ..)| *name == file)?;
    Some((Arc::clone(&images[at]), LAUNCHPADS[at].2))
}

static SOLANA_IMAGE: OnceLock<Arc<Image>> = OnceLock::new();

/// Solana's own logo, on a transparent background: SOL has no logo on the CDN, as
/// it has no mint. Made once, kept for the run.
pub fn solana() -> Arc<Image> {
    Arc::clone(SOLANA_IMAGE.get_or_init(|| {
        Arc::new(Image::from_bytes(ImageFormat::Svg, include_bytes!("../assets/tokens/solana.svg").to_vec()))
    }))
}

/// The drawing tools' icons, copied off the chart's registry at start:
/// the registry lives on the main thread, an asset may load on another.
static CHART_ICONS: OnceLock<Vec<(String, Vec<u8>)>> = OnceLock::new();

/// Copy the drawing tools' SVG icons, served as `chart/<tool id>.svg`.
pub fn register_chart_icons() {
    let icons = dad_chart::drawings::registry::list_drawing_tools()
        .iter()
        .map(|t| {
            // Inline markup in a page needs no namespace; the SVG renderer does.
            let svg = if t.icon.contains("xmlns") {
                t.icon.clone()
            } else {
                t.icon.replacen("<svg", "<svg xmlns=\"http://www.w3.org/2000/svg\"", 1)
            };
            (format!("chart/{}.svg", t.id), svg.into_bytes())
        })
        .collect();
    let _ = CHART_ICONS.set(icons);
}

/// A drawing tool's icon, by its id: `chart_icon("trend_line")`.
pub fn chart_icon(tool: &str) -> SharedString {
    format!("chart/{tool}.svg").into()
}

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = ICONS.iter().find(|(p, _)| *p == path) {
            return Ok(Some(Cow::Borrowed(*bytes)));
        }
        if let Some((_, bytes)) = CHART_ICONS.get().and_then(|icons| icons.iter().find(|(p, _)| p == path)) {
            return Ok(Some(Cow::Owned(bytes.clone())));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut out: Vec<SharedString> = ICONS
            .iter()
            .filter(|(p, _)| p.starts_with(path))
            .map(|(p, _)| (*p).into())
            .collect();
        out.extend(gpui_kit::assets::Assets.list(path)?);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::{launchpad_file, LAUNCHPADS};
    use crate::pages::monitor_filter;

    /// Each icon is in the table once, is drawn, and is 64 px a side.
    #[test]
    fn every_launchpad_icon_is_bundled_and_drawn() {
        for (k, (file, format, _, bytes)) in LAUNCHPADS.iter().enumerate() {
            assert!(LAUNCHPADS[..k].iter().all(|(f, ..)| f != file), "{file} twice");
            match format {
                gpui_kit::ImageFormat::Png => {
                    let image = image::load_from_memory_with_format(bytes, image::ImageFormat::Png).expect(file);
                    assert_eq!((image.width(), image.height()), (64, 64), "{file}");
                }
                _ => assert!(std::str::from_utf8(bytes).is_ok_and(|s| s.contains("<svg")), "{file}"),
            }
        }
    }

    /// The tape's launchpads and venues find their icon, those without one
    /// none; every icon bundled is someone's.
    #[test]
    fn the_tapes_launchpads_find_their_icon() {
        for (platform, file) in [
            ("Pumpfun", "pump"),
            ("Pumpswap", "pump"),
            ("Bonkers", "bonk"),
            ("RaydiumCPMM", "raydium"),
            ("StonkFun", "stonkfun"),
            ("RingsLaunch", "rings"),
            ("JupiterStudio", "jupiter"),
            ("Comet", "comet"),
            ("Rise", "rise"),
        ] {
            assert_eq!(launchpad_file(platform), Some(file), "{platform}");
        }
        assert_eq!(launchpad_file("Coded"), None, "no icon of its own: its first letter");
        assert_eq!(launchpad_file(""), None);
        for (platform, _) in monitor_filter::LAUNCHPADS {
            if let Some(file) = launchpad_file(platform) {
                assert!(LAUNCHPADS.iter().any(|(f, ..)| *f == file), "{platform}: {file} not bundled");
            }
        }
        let named = monitor_filter::LAUNCHPADS
            .iter()
            .map(|(p, _)| *p)
            .chain(["Pumpswap", "RaydiumCPMM", "MeteoraDammV2"]);
        let used: Vec<_> = named.filter_map(launchpad_file).collect();
        for (file, ..) in LAUNCHPADS {
            assert!(used.contains(file), "{file} is no launchpad's");
        }
    }
}
