//! A perp order as the window would place it, short of the signature:
//! `buildPerp` of the ask, the vault's reading of the bytes (what its review
//! shows, or why it refuses them), and the chain's simulation of them.
//!
//! ```sh
//! cargo run -p dad-desktop-engine --example perp -- <wallet> <market> <op> <long|short> [key=value...]
//! ```
//!
//! The keys: `collateral`, `leverage`, `price` (a limit's or a trigger's),
//! `trigger` (`tp` | `sl`), `close` (bps), `amount` (USD), `order`,
//! `position`, `pay` (`SOL` or a mint), `slippage` (bps).

use base64::Engine as _;
use dad_desktop_engine::rpc::Http;
use dad_desktop_engine::{dad_vault, Address, PerpAsk, PerpOp, PerpSide, Trigger};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [wallet, market, op, side, rest @ ..] = args.as_slice() else {
        panic!("perp <wallet> <market> <op> <long|short> [key=value...]");
    };
    let wallet: Address = wallet.parse().expect("a wallet");
    let op = match op.as_str() {
        "open" => PerpOp::Open,
        "limit" => PerpOp::Limit,
        "close" => PerpOp::Close,
        "tpsl" => PerpOp::Tpsl,
        "update" => PerpOp::Update,
        "cancel" => PerpOp::Cancel,
        "deposit" => PerpOp::Deposit,
        "withdraw" => PerpOp::Withdraw,
        o => panic!("no op {o}"),
    };
    let side = if side == "short" { PerpSide::Short } else { PerpSide::Long };
    let mut ask = PerpAsk::new(market.clone(), op, side, 100);
    for kv in rest {
        let (k, v) = kv.split_once('=').expect("key=value");
        let num = || v.parse::<f64>().expect("a number");
        match k {
            "collateral" => ask.collateral_usd = Some(num()),
            "leverage" => ask.leverage = Some(num()),
            "price" => ask.trigger_price = Some(num()),
            "trigger" => ask.trigger = Some(if v == "sl" { Trigger::StopLoss } else { Trigger::TakeProfit }),
            "close" => ask.close_bps = Some(num() as u32),
            "amount" => ask.amount_usd = Some(num()),
            "order" => ask.order = Some(v.to_string()),
            "pay" => ask.funding_mint = Some(v.to_string()),
            "position" => ask.position = Some(v.to_string()),
            "slippage" => ask.slippage_bps = num() as u32,
            k => panic!("no key {k}"),
        }
    }
    let cfg = dad_desktop_engine::Config::saved();
    let http = Http::new(dad_desktop_engine::Connection::saved().endpoint().http_url());
    let built = match http.build_perp(&wallet, &ask, cfg.priority_lamports).await {
        Ok(b) => b,
        Err(e) => return println!("buildPerp: {e}"),
    };
    println!("accounts: {:?}\nquote: {:?}\nvenue: {:?}", built.accounts, built.quote, built.venue_form);
    let wire = base64::engine::general_purpose::STANDARD.decode(&built.transaction).expect("base64");
    match dad_vault::sign::inspect(&wallet.to_bytes(), &wire, &dad_vault::Policy::default()) {
        Ok(s) => println!("the vault reads: {s:#?}"),
        Err(e) => println!("the vault refuses: {e}"),
    }
    match http.simulate(&built.transaction).await {
        Ok(sim) => {
            println!("simulation: err {:?}, {:?} units", sim.err, sim.units_consumed);
            if sim.err.is_some() {
                for l in sim.logs.unwrap_or_default().iter().rev().take(8).rev() {
                    println!("  {l}");
                }
            }
        }
        Err(e) => println!("simulation: {e}"),
    }
}
