//! **dad-desktop-engine**: the desktop's swap, routed and built on this
//! machine.
//!
//! The server streams what changes (`poolSubscribe`, `hubSubscribe`) and
//! serves the snapshots they follow (`getMarket`'s `pools` and `hub`
//! sections); everything else happens here, with the router's crates
//! (`solana-dad/router`): the venues' modules, the route search and the
//! assembler, the ones the router serves with:
//!
//! - [`book`]: the pools, accounts and hub window held, and the router's
//!   market opened on them;
//! - [`hub`]: the reader of the hub window;
//! - [`route`]: the router's search on the book;
//! - [`build`]: the router's assembler on the route;
//! - [`engine`]: the runtime that keeps the book and sends the swaps, signed
//!   on the device (`dad_vault::Device`), which never hands a key out;
//! - [`wallets`]: the wallets' balances, streamed on the same socket;
//! - [`perp`]: the perp orders `buildPerp` builds, signed and sent the same
//!   way;
//! - [`transfer`]: SOL or a token sent to another wallet, or a token burned,
//!   built here and signed on the device by its own rules;
//! - [`catchup`]: what tracked wallets did while the app was closed or the
//!   socket down, asked of DAD's history;
//! - [`connection`]: where it connects: solana.dad's free endpoint (HTTP,
//!   one call a second), a solana.dad key's (every stream), and an RPC of
//!   the trader's own for the standard calls.
//!
//! The pages around the swap read the DAD methods ([`api`]) through a cache
//! that fetches again what is on screen, and the tape through the same
//! socket ([`query`]).
//!
//! What the key's plan sells is learned from the server's answers
//! ([`plan`]), never written here: every call waits on it, and the window
//! shows what it does not sell as such.

pub mod api;
pub mod book;
pub mod build;
pub mod catchup;
pub mod connection;
pub mod engine;
pub mod hub;
pub mod meta;
pub mod perp;
pub mod plan;
pub mod query;
pub mod route;
pub mod rpc;
pub mod transfer;
pub mod wallets;

pub use connection::Connection;
pub use dad_venue::Address;
pub use route::Direction;
pub use catchup::{CatchUp, Missed, Since};
pub use dad_token;
pub use dad_vault;
pub use dad_wire;
pub use engine::{settings_path, Config, Endpoint, Engine, Link, MarketSync, Progress, Status, FREE_NO_TAPE};
pub use perp::{Closes, PerpAsk, PerpOp, PerpSide, PerpWatch, Placed, Trigger};
pub use plan::{Access, Lane, PlanView};
pub use query::{Query, Snapshot, Tape};
pub use route::{Ask, NoRoute, Route, Step};
pub use transfer::SendAsk;

/// wSOL: the SOL side of every route.
pub const WSOL: Address = dad_token::address::WRAPPED_SOL_MINT;
/// Circle's USD Coin.
pub const USDC: Address = Address::from_str_const("EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v");
/// Tether's USD.
pub const USDT: Address = Address::from_str_const("Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB");

/// The hubs as text: their name, their mint, and the names a copy takes.
const HUBS: [(&str, &str, &[&str]); 3] = [
    ("SOL", "So11111111111111111111111111111111111111112", &["sol", "wsol", "solana", "wrapped sol", "wrapped solana"]),
    ("USDC", "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v", &["usdc", "usd coin"]),
    ("USDT", "Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB", &["usdt", "tether", "tether usd"]),
];

/// The hub this mint is: `Some("USDC")` for USDC's own mint.
pub fn hub_of(mint: &str) -> Option<&'static str> {
    HUBS.iter().find(|(_, hub, _)| mint == *hub).map(|(label, _, _)| *label)
}

/// The hub a token claims to be by its symbol or name when its mint is not
/// that hub's: `Some("SOL")` for a token called SOL, wSOL or Solana that is
/// not wSOL. Copies of SOL and the stablecoins, logo included, are a common
/// bait in the launch lists.
pub fn imitates(mint: &str, name: &str, symbol: &str) -> Option<&'static str> {
    let norm = |s: &str| s.trim().trim_start_matches('$').trim().to_lowercase();
    let (name, symbol) = (norm(name), norm(symbol));
    HUBS.iter()
        .find(|(_, hub, words)| mint != *hub && words.iter().any(|w| *w == symbol || *w == name))
        .map(|(label, _, _)| *label)
}

/// Where a swap is, as [`Engine::swap`] reports it: `borrow()` reads it
/// without waiting.
pub type SwapWatch = watch::Receiver<Progress>;

/// The channel the engine's answers come back on.
pub use tokio::sync::watch;

#[cfg(test)]
mod tests {
    use super::*;

    /// The stablecoins as their issuers minted them on chain: a hub mint
    /// that names no account routes nothing and reads no balance, and the
    /// real one is then refused in `poolSubscribe`'s `mints`.
    #[test]
    fn the_hub_mints_are_the_ones_on_chain() {
        assert_eq!(WSOL.to_string(), "So11111111111111111111111111111111111111112");
        assert_eq!(USDC.to_string(), "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v");
        assert_eq!(USDT.to_string(), "Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB");
    }

    /// A token called SOL, USDC or USDT on another mint is a copy; the hubs
    /// themselves and the names that only contain the word are not.
    #[test]
    fn a_copy_of_sol_or_a_stablecoin_is_told_apart() {
        let mints: Vec<&str> = HUBS.iter().map(|(_, m, _)| *m).collect();
        assert_eq!(mints, [WSOL.to_string(), USDC.to_string(), USDT.to_string()]);
        let copy = "7xKXtg2CW87d97TXJSDpbD5jBkheTqA83TZRuJosgAsU";
        assert_eq!(imitates(copy, "", "SOL"), Some("SOL"));
        assert_eq!(imitates(copy, "Solana", "SOLANA"), Some("SOL"));
        assert_eq!(imitates(copy, "dutt and dutter", " $sol "), Some("SOL"));
        assert_eq!(imitates(copy, "USD Coin", "USDC"), Some("USDC"));
        assert_eq!(imitates(copy, "Tether USD", "USD₮"), Some("USDT"));
        assert_eq!(imitates(&WSOL.to_string(), "Wrapped SOL", "SOL"), None);
        assert_eq!(imitates(&USDC.to_string(), "USD Coin", "USDC"), None);
        assert_eq!(imitates(&USDT.to_string(), "USDT", "USDT"), None);
        assert_eq!(imitates(copy, "Solana Kitten", "SOLKIT"), None);
        assert_eq!(imitates(copy, "Jupiter", "JUP"), None);
    }

    #[test]
    fn the_hubs_are_known_by_their_mints() {
        assert_eq!(hub_of(&WSOL.to_string()), Some("SOL"));
        assert_eq!(hub_of(&USDC.to_string()), Some("USDC"));
        assert_eq!(hub_of(&USDT.to_string()), Some("USDT"));
        assert_eq!(hub_of("JUPyiwrYJFskUPiHa7hkeR8VUtAeFoSYbKedZNsDvCN"), None);
    }
}
