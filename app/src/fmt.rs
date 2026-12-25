//! Numbers and words for the window: amounts in atoms and back, short keys,
//! the tooltips' detail, and the old app's number rules (`lib/format.ts`):
//! no exponents, `k M B T` past a thousand, a subscript for the zeros of a
//! tiny price (`0.0₄1234`), `—` for nothing.

use dad_desktop_engine::{Address, MarketSync, NoRoute, Status};

pub const NONE: &str = "—";

/// `"1.5"` with `decimals` into atoms; `None` for anything else, zero, or
/// more decimals than the mint has.
pub fn parse_amount(s: &str, decimals: u8) -> Option<u64> {
    let s = s.trim().replace(',', "");
    if s.is_empty() {
        return None;
    }
    let (int, frac) = s.split_once('.').unwrap_or((&s, ""));
    if frac.len() > decimals as usize
        || !int.chars().chain(frac.chars()).all(|c| c.is_ascii_digit())
        || (int.is_empty() && frac.is_empty())
    {
        return None;
    }
    let scale = 10u128.pow(decimals as u32);
    let int: u128 = if int.is_empty() { 0 } else { int.parse().ok()? };
    let frac_atoms: u128 = if frac.is_empty() {
        0
    } else {
        frac.parse::<u128>().ok()? * 10u128.pow((decimals as usize - frac.len()) as u32)
    };
    let atoms = int.checked_mul(scale)?.checked_add(frac_atoms)?;
    u64::try_from(atoms).ok().filter(|a| *a > 0)
}

/// Atoms as a decimal, at most six decimals past the first significant one,
/// trailing zeros cut.
pub fn atoms(a: u64, decimals: u8) -> String {
    let scale = 10u128.pow(decimals as u32);
    let int = a as u128 / scale;
    let frac = a as u128 % scale;
    if frac == 0 || decimals == 0 {
        return thousands(int as u64);
    }
    let mut f = format!("{frac:0width$}", width = decimals as usize);
    let lead = f.chars().take_while(|c| *c == '0').count();
    let keep = if int > 0 { 6.min(f.len()) } else { (lead + 6).min(f.len()) };
    f.truncate(keep);
    let f = f.trim_end_matches('0');
    if f.is_empty() {
        thousands(int as u64)
    } else {
        format!("{}.{f}", thousands(int as u64))
    }
}

/// Atoms as a decimal, every digit of it: what a signature is given for.
pub fn exact(a: u128, decimals: u8) -> String {
    let scale = 10u128.pow(decimals as u32);
    let (int, frac) = (group(&(a / scale).to_string()), a % scale);
    if frac == 0 {
        return int;
    }
    let f = format!("{frac:0width$}", width = decimals as usize);
    format!("{int}.{}", f.trim_end_matches('0'))
}

/// Atoms as a plain decimal for an input field: no grouping, every digit.
pub fn atoms_plain(a: u64, decimals: u8) -> String {
    let scale = 10u128.pow(decimals as u32);
    let (int, frac) = (a as u128 / scale, a as u128 % scale);
    if frac == 0 {
        return int.to_string();
    }
    let f = format!("{frac:0width$}", width = decimals as usize);
    format!("{int}.{}", f.trim_end_matches('0'))
}

/// `1234567` as `1,234,567`.
pub fn thousands(n: u64) -> String {
    group(&n.to_string())
}

fn group(int: &str) -> String {
    let mut out = String::with_capacity(int.len() + int.len() / 3);
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn short(a: &Address) -> String {
    short_key(&a.to_string(), 4, 4)
}

/// A base58 key or signature, its ends kept.
pub fn short_str(s: &str) -> String {
    short_key(s, 4, 4)
}

pub fn short_key(s: &str, head: usize, tail: usize) -> String {
    if s.len() <= head + tail + 1 || !s.is_ascii() {
        return s.to_string();
    }
    format!("{}…{}", &s[..head], &s[s.len() - tail..])
}

/// `DAS` stays `DAS`, `reads` becomes `Reads`.
pub fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

pub fn first_line(s: &str) -> String {
    let line = s.lines().next().unwrap_or_default();
    if line.chars().count() > 60 {
        format!("{}…", line.chars().take(60).collect::<String>())
    } else {
        line.to_string()
    }
}

// ------------------------------------------------------------------ numbers

/// `toFixed(max)`, trailing zeros cut down to `min` decimals, grouped.
fn fixed(abs: f64, max: usize, min: usize) -> String {
    if abs >= 1e21 {
        return group(&format!("{abs:.0}"));
    }
    let s = format!("{abs:.max$}");
    let (int, frac) = s.split_once('.').unwrap_or((&s, ""));
    let mut frac = frac.trim_end_matches('0').to_string();
    while frac.len() < min {
        frac.push('0');
    }
    if frac.is_empty() {
        group(int)
    } else {
        format!("{}.{frac}", group(int))
    }
}

const SUBSCRIPT: [char; 10] = ['₀', '₁', '₂', '₃', '₄', '₅', '₆', '₇', '₈', '₉'];

/// A value in (0, 1) with `sig` significant digits; four or more zeros after
/// the point become a subscript: `0.00001234` is `0.0₄1234`.
fn small(abs: f64, sig: usize) -> String {
    let zeros = (-(abs.log10().floor()) - 1.0).max(0.0) as usize;
    let s = format!("{:.*}", zeros + sig, abs);
    let Some(frac) = s.strip_prefix("0.") else {
        return fixed(abs, sig, 0);
    };
    let z = frac.chars().take_while(|c| *c == '0').count();
    let digits = frac[z..].trim_end_matches('0');
    if digits.is_empty() {
        return "0".into();
    }
    if z >= 4 {
        let sub: String = z.to_string().chars().map(|d| SUBSCRIPT[d as usize - '0' as usize]).collect();
        format!("0.0{sub}{digits}")
    } else {
        format!("0.{}{digits}", "0".repeat(z))
    }
}

fn trim(s: String) -> String {
    if !s.contains('.') {
        return s;
    }
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

const UNITS: [(f64, &str); 4] = [(1e12, "T"), (1e9, "B"), (1e6, "M"), (1e3, "k")];

/// `17.2k`, `1.25M`: two decimals under 10, one under 100, none above.
fn shorten(abs: f64, dec: usize) -> String {
    for (i, (base, unit)) in UNITS.iter().enumerate() {
        if abs >= *base {
            let v = abs / base;
            let d = if v < 10. { 2 } else if v < 100. { 1 } else { 0 };
            let s = format!("{v:.d$}");
            if s.parse::<f64>().unwrap_or(0.) >= 1000. && i > 0 {
                let (b, u) = UNITS[i - 1];
                return format!("{}{u}", trim(format!("{:.2}", abs / b)));
            }
            return format!("{}{unit}", trim(s));
        }
    }
    fixed(abs, dec, 0)
}

fn sign(n: f64, signed: bool) -> &'static str {
    if n < 0. {
        "-"
    } else if signed && n > 0. {
        "+"
    } else {
        ""
    }
}

pub fn num(n: f64) -> String {
    if !n.is_finite() {
        return NONE.into();
    }
    let abs = n.abs();
    let body = if abs == 0. {
        "0".into()
    } else if abs < 0.01 {
        small(abs, 3)
    } else {
        shorten(abs, 2)
    };
    format!("{}{body}", sign(n, false))
}

/// A figure at two decimals at most, trailing zeros cut: `0.12`, `0.01`,
/// `1.5`, `12.35k`. What rounds to nothing is `0`, never `-0`.
pub fn two(n: f64, signed: bool) -> String {
    if !n.is_finite() {
        return NONE.into();
    }
    let abs = n.abs();
    let body = if abs >= 1000. { shorten(abs, 2) } else { fixed(abs, 2, 0) };
    if body == "0" {
        return body;
    }
    format!("{}{body}", sign(n, signed))
}

pub fn count(n: u64) -> String {
    if n < 1000 {
        n.to_string()
    } else {
        shorten(n as f64, 0)
    }
}

pub fn usd(n: f64) -> String {
    usd_signed(n, false)
}

pub fn usd_signed(n: f64, signed: bool) -> String {
    if !n.is_finite() {
        return NONE.into();
    }
    let abs = n.abs();
    if abs == 0. {
        return "$0".into();
    }
    if abs < 0.01 {
        return format!("{}<$0.01", sign(n, signed));
    }
    let body = if abs < 1000. { format!("{abs:.2}") } else { shorten(abs, 2) };
    format!("{}${body}", sign(n, signed))
}

pub fn opt_usd(n: Option<f64>) -> String {
    n.map_or_else(|| NONE.into(), usd)
}

pub fn price(n: f64) -> String {
    if !n.is_finite() {
        return NONE.into();
    }
    let abs = n.abs();
    let body = if abs == 0. {
        "0".into()
    } else if abs >= 1e6 {
        shorten(abs, 2)
    } else if abs >= 10. {
        fixed(abs, 2, 2)
    } else if abs >= 1. {
        fixed(abs, 4, 2)
    } else {
        small(abs, 4)
    };
    format!("{}{body}", sign(n, false))
}

pub fn price_usd(n: f64) -> String {
    if !n.is_finite() {
        return NONE.into();
    }
    if n < 0. {
        format!("-${}", price(-n))
    } else {
        format!("${}", price(n))
    }
}

/// A perp's price in its market's unit: USD with `$`, else `18.04 MXN`.
pub fn market_price(n: f64, unit: &str) -> String {
    if unit.is_empty() || unit == "USD" {
        price_usd(n)
    } else {
        format!("{} {unit}", price(n))
    }
}

pub fn sol(n: f64) -> String {
    format!("{} SOL", sol_bare(n))
}

pub fn sol_bare(n: f64) -> String {
    if !n.is_finite() {
        return NONE.into();
    }
    let abs = n.abs();
    if abs < 1e-9 {
        return "0".into();
    }
    let body = if abs >= 1000. {
        shorten(abs, 2)
    } else if abs >= 1. {
        fixed(abs, 2, 0)
    } else if abs >= 0.001 {
        fixed(abs, 4, 0)
    } else {
        small(abs, 3)
    };
    format!("{}{body}", sign(n, false))
}

/// Always signed: `+2.41%`, `-0.30%`, `+1.2k%`.
pub fn pct(n: f64) -> String {
    if !n.is_finite() {
        return NONE.into();
    }
    let abs = n.abs();
    if abs < 0.005 {
        return "0.00%".into();
    }
    let body = if abs < 10. {
        format!("{abs:.2}")
    } else if abs < 1000. {
        format!("{abs:.1}")
    } else {
        shorten(abs, 0)
    };
    format!("{}{body}%", if n < 0. { "-" } else { "+" })
}

/// Unix milliseconds now.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// `now`, `12s`, `5m`, `3h`, `2d`, `4mo`, `1y`.
pub fn ago(ms: i64) -> String {
    if ms <= 0 {
        return NONE.into();
    }
    let s = (now_ms() - ms).max(0) / 1000;
    if s < 1 {
        "now".into()
    } else if s < 60 {
        format!("{s}s")
    } else if s < 3_600 {
        format!("{}m", s / 60)
    } else if s < 86_400 {
        format!("{}h", s / 3_600)
    } else if s < 86_400 * 60 {
        format!("{}d", s / 86_400)
    } else if s < 86_400 * 730 {
        format!("{}mo", s / (86_400 * 30))
    } else {
        format!("{}y", s / (86_400 * 365))
    }
}

/// A moment on the machine's clock: `14:03:22` today, `9 Oct 14:03:22`
/// before.
pub fn clock(ms: i64) -> String {
    use chrono::{Local, TimeZone};
    let Some(t) = Local.timestamp_millis_opt(ms).single() else { return NONE.into() };
    if t.date_naive() == Local::now().date_naive() {
        t.format("%H:%M:%S").to_string()
    } else {
        t.format("%-d %b %H:%M:%S").to_string()
    }
}

/// Market cap: the dollar price times the supply.
pub fn mcap(price_usd: Option<f64>, supply: Option<f64>) -> Option<f64> {
    Some(price_usd? * supply?).filter(|v| v.is_finite())
}

/// One or two letters for an avatar.
pub fn initials(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().filter(|w| !w.is_empty()).collect();
    let s: String = match words.as_slice() {
        [] => "?".into(),
        [one] => one.chars().take(2).collect(),
        [a, b, ..] => a.chars().take(1).chain(b.chars().take(1)).collect(),
    };
    s.to_uppercase()
}

/// FNV-1a of `s`, as a hue.
pub fn hue(s: &str) -> f32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in s.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    (h % 360) as f32 / 360.
}

// ------------------------------------------------------------------ detail

pub fn status_detail(s: &Status) -> String {
    let mut out = vec![
        format!(
            "link: {}",
            match &s.link {
                dad_desktop_engine::Link::Live => "live".to_string(),
                dad_desktop_engine::Link::Connecting => "connecting".to_string(),
                dad_desktop_engine::Link::Polled => "free (polled)".to_string(),
                dad_desktop_engine::Link::Down(why) => format!("down ({why})"),
            }
        ),
        format!("pools held: {}", s.pools),
        format!("hub: {}", if s.hub { "live" } else { "not live" }),
    ];
    if let Some(h) = s.head {
        out.push(format!("slot: {}", thousands(h)));
    }
    for (m, sync) in &s.markets {
        out.push(format!(
            "{}: {}",
            short(m),
            match sync {
                MarketSync::Fetching => "fetching".to_string(),
                MarketSync::Pending(why) => format!("pending ({why})"),
                MarketSync::Settled => "settled".to_string(),
                MarketSync::Failed(why) => format!("failed ({why})"),
            }
        ));
    }
    if let Some(e) = &s.last_error {
        out.push(format!("last error: {}", first_line(e)));
    }
    out.join("\n")
}

pub fn no_route(e: &NoRoute) -> String {
    match e {
        NoRoute::SameMint => "Same token".into(),
        NoRoute::Zero => String::new(),
        NoRoute::NoPool => "No pool to trade".into(),
        NoRoute::NotHeld(_) => "Finding the pool…".into(),
        NoRoute::Refused(_) => "No pool takes this amount".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_figure_signed_for_keeps_every_digit() {
        assert_eq!(exact(5_945_554_000_000, 12), "5.945554");
        assert_eq!(exact(3_282_316_821, 6), "3,282.316821");
        assert_eq!(exact(163_651_976, 9), "0.163651976");
        assert_eq!(exact(20_000_000, 6), "20");
        assert_eq!(exact(1, 12), "0.000000000001");
    }

    #[test]
    fn amounts_go_to_atoms_and_back() {
        assert_eq!(parse_amount("1.5", 9), Some(1_500_000_000));
        assert_eq!(parse_amount(".25", 6), Some(250_000));
        assert_eq!(parse_amount("1,000", 6), Some(1_000_000_000));
        assert_eq!(parse_amount("0.0000001", 6), None);
        assert_eq!(parse_amount("0", 6), None);
        assert_eq!(parse_amount("abc", 6), None);
        assert_eq!(atoms(1_500_000_000, 9), "1.5");
        assert_eq!(atoms(1_234_567_890_123, 6), "1,234,567.890123");
        assert_eq!(atoms(1_234, 9), "0.000001234");
        assert_eq!(atoms(5_000_000, 6), "5");
        assert_eq!(atoms_plain(1_234_567_890_123, 6), "1234567.890123");
    }

    #[test]
    fn the_old_apps_number_rules() {
        assert_eq!(usd(0.0), "$0");
        assert_eq!(usd(0.004), "<$0.01");
        assert_eq!(usd(12.4), "$12.40");
        assert_eq!(usd(17_234.0), "$17.2k");
        assert_eq!(usd(1_250_000.0), "$1.25M");
        assert_eq!(usd(999_950.0), "$1M");
        assert_eq!(usd_signed(-5.0, true), "-$5.00");
        assert_eq!(price(65_432.0), "65,432.00");
        assert_eq!(price(1.5), "1.50");
        assert_eq!(price(0.00001234), "0.0₄1234");
        assert_eq!(price(0.0123), "0.0123");
        assert_eq!(price_usd(0.005616), "$0.005616");
        assert_eq!(pct(2.414), "+2.41%");
        assert_eq!(pct(-0.3), "-0.30%");
        assert_eq!(pct(0.001), "0.00%");
        assert_eq!(pct(1234.0), "+1.23k%");
        assert_eq!(sol(1.23456), "1.23 SOL");
        assert_eq!(sol(0.01234), "0.0123 SOL");
        assert_eq!(num(1_000_000_000.0), "1B");
        assert_eq!(count(999), "999");
        assert_eq!(count(90_014), "90k");
        assert_eq!(initials("Noah's Ark"), "NA");
        assert_eq!(initials("bonk"), "BO");
        assert_eq!(short_key("pumpCmXqMfrsAkQ5r49WcJnRayYRqmXz6ae8H7H9Dfn", 4, 4), "pump…9Dfn");
    }
}
