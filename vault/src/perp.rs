//! **Perp orders: what the signer signs besides a swap.**
//!
//! `buildPerp` puts one venue instruction in a transaction, on Jupiter Perps
//! or GMTrade, with the plumbing a swap has around it (the compute budget,
//! the wallet's token accounts, the wrap of its SOL) and, when the
//! collateral is paid in another token, one `swap` instruction in front of
//! it. A keeper executes what the venue instruction places: the position
//! opens or closes after the transaction lands.
//!
//! Unlike a swap's, the collateral does leave the wallet: into the venue's
//! request or order escrow, which only the venue's program moves. What the
//! signer holds the venue instruction to, read from its bytes with the
//! venue's IDL (Jupiter Perps' `createIncreasePositionMarketRequest`,
//! `createDecreasePositionMarketRequest`, `createDecreasePositionRequest2`,
//! `closePositionRequest3`; GMTrade's `prepare_user`, `prepare_position`,
//! `create_order_v2`, `update_order_v2`, `close_order_v2`):
//!
//! - the wallet is the owner, and every account the venue pays into (the
//!   receiver, the rent receiver, the account a decrease or a cancel pays
//!   out to) is the wallet or the wallet's own token account of the mint
//!   the instruction names;
//! - a cancel, which pays back at once, names no account but the ones worked
//!   out here from the wallet, the order and its mints;
//! - the collateral is taken from the wallet's own token account;
//! - no referral and no callback program: nobody else is named;
//! - GMTrade's keeper fee (`execution_lamports`, held by the order and
//!   refunded what the keeper does not use) is at most
//!   [`MAX_EXECUTION_LAMPORTS`];
//! - the order kinds are the trader's own (no swap order, no liquidation,
//!   no auto-deleveraging), and a GMTrade order names no swap path.
//!
//! What a venue instruction says (the market, the action, the side, the
//! collateral, the size, the trigger, the price limit) is [`PerpOrder`],
//! which the device shows before it signs, and which whoever asked for the
//! order holds to what was asked. A market is known by [`crate::markets`]. Whether the price is fair is the venue's oracle's: the keeper
//! fills at it, within the bound the order sets.

use dad_token::address::{
    ASSOCIATED_TOKEN_PROGRAM as ATA_PROGRAM, SYSTEM_PROGRAM as SYSTEM, TOKEN_2022_PROGRAM as TOKEN_2022,
    TOKEN_PROGRAM as TOKEN, WRAPPED_SOL_MINT as WSOL,
};
use dad_token::pda;
use serde::Serialize;
use solana_address::Address;

use crate::sign::{as_string, b58, refuse, Instruction, Wire};
use crate::VaultError;

pub const JUPITER_PERPS: Address = Address::from_str_const("PERPHjGBqRHArX4DySjwM6UJHiR3sWAatqfdBS2qQJu");
pub const GMTRADE_STORE: Address = Address::from_str_const("Gmso1uvJnLbawvw7yezdfCDcPydwW2s2iqG3w6MDucLo");

/// Jupiter's pool, and the custodies of its three markets (SOL, ETH, BTC): a
/// long's collateral is its own market's, a short's is USDC's.
const JUP_POOL: Address = Address::from_str_const("5BUwFW4nRbftYTDMbgxykoFWqWHPzahFSNAaaaJtVKsq");
const JUP_CUSTODIES: [(&str, Address); 3] = [
    ("SOL-PERP", Address::from_str_const("7xS2gz2bTp3fwCC7knJvUWTEU9Tycczu6VhJYKgi1wdz")),
    ("ETH-PERP", Address::from_str_const("AQCGyheWPLeo6Qp9WpYS9m3Qj479t7R636N9ey1rEjEn")),
    ("BTC-PERP", Address::from_str_const("5Pv3gM9JrFFH883SWAhvJC9RPYmo8UNxuFtv5bMMALkm")),
];
const JUP_USDC_CUSTODY: Address = Address::from_str_const("G18jKKXQwBbrHeiK3C9MRXhkHsLHf7XgCSisykV46EZa");
/// GMTrade's store account (its program keeps one per deployment).
pub(crate) const GM_STORE_ACCOUNT: Address = Address::from_str_const("CTDLvGGXnoxvqLyTpGzdGLg9pD6JexKxKXSV8tqqo8bN");

/// The most lamports a GMTrade order may hold for its keeper: 0.01 SOL,
/// thirty times what `buildPerp` asks (300,000).
pub const MAX_EXECUTION_LAMPORTS: u64 = 10_000_000;

/// Anchor's `sha256("global:<name>")[..8]`.
const JUP_INCREASE: [u8; 8] = [0xb8, 0x55, 0xc7, 0x18, 0x69, 0xab, 0x9c, 0x38];
const JUP_DECREASE: [u8; 8] = [0x4a, 0xc6, 0xc3, 0x56, 0xc1, 0x63, 0x01, 0x4f];
const JUP_DECREASE_2: [u8; 8] = [0x69, 0x40, 0xc9, 0x52, 0xfa, 0x0e, 0x6d, 0x4d];
const JUP_CLOSE_REQUEST_3: [u8; 8] = [0x7a, 0x82, 0x21, 0x12, 0xd3, 0x2c, 0xa1, 0x3a];
const GM_PREPARE_USER: [u8; 8] = [0xbe, 0xad, 0x8f, 0xc1, 0x8b, 0x50, 0xe7, 0x85];
const GM_PREPARE_POSITION: [u8; 8] = [0xb2, 0xd7, 0x37, 0x5a, 0x89, 0x0f, 0x6c, 0x0f];
const GM_CREATE_ORDER_V2: [u8; 8] = [0xc8, 0x9d, 0x03, 0xb6, 0x03, 0xa4, 0xa2, 0xf0];
const GM_UPDATE_ORDER_V2: [u8; 8] = [0xc3, 0xaf, 0xcf, 0x21, 0xab, 0xf6, 0x29, 0xb0];
const GM_CLOSE_ORDER_V2: [u8; 8] = [0xd5, 0xd9, 0x62, 0x64, 0xe1, 0xcd, 0x4c, 0xb8];

/// GMTrade's USD values carry 20 decimals; the summary's sizes, 6, and its
/// prices, 12.
const GM_USD_TO_E6: u128 = 100_000_000_000_000;
const GM_USD_TO_E12: u128 = 100_000_000;
/// Jupiter's prices carry 6.
const E6_TO_E12: u128 = 1_000_000;

/// Where a perp order goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PerpVenue {
    Jupiter,
    Gmtrade,
}

impl PerpVenue {
    pub fn of(program: &[u8; 32]) -> Option<PerpVenue> {
        if *program == JUPITER_PERPS.to_bytes() {
            Some(PerpVenue::Jupiter)
        } else if *program == GMTRADE_STORE.to_bytes() {
            Some(PerpVenue::Gmtrade)
        } else {
            None
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            PerpVenue::Jupiter => "Jupiter Perps",
            PerpVenue::Gmtrade => "GMTrade",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PerpSide {
    Long,
    Short,
}

/// What the order does once a keeper executes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PerpAction {
    /// Opens or adds size at the mark, within the order's price bound.
    Increase,
    /// Opens or adds size once the price reaches the trigger (GMTrade).
    LimitIncrease,
    /// Adds collateral, no size.
    AddCollateral,
    /// Closes size at the mark.
    Decrease,
    /// Takes collateral out, no size.
    RemoveCollateral,
    /// Closes size once the price crosses the trigger (Jupiter: the
    /// direction is [`PerpOrder::trigger_above`]).
    Trigger,
    /// GMTrade's limit decrease.
    TakeProfit,
    /// GMTrade's stop-loss decrease.
    StopLoss,
    /// Moves a resting order's trigger (GMTrade).
    Update,
    /// Closes a resting request or order: its collateral and fee back.
    Cancel,
}

impl PerpAction {
    /// Collateral goes into the venue.
    pub fn takes_collateral(self) -> bool {
        matches!(self, PerpAction::Increase | PerpAction::LimitIncrease | PerpAction::AddCollateral)
    }

    /// Size leaves the position, now or at its trigger.
    pub fn closes(self) -> bool {
        matches!(self, PerpAction::Decrease | PerpAction::Trigger | PerpAction::TakeProfit | PerpAction::StopLoss)
    }
}

/// A perp market: its name, and what `getMarkets` lists it under.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PerpMarket {
    pub name: String,
    pub address: String,
}

/// **A perp order, as its venue instruction says it.** Amounts are atoms of
/// `mint`; USD figures carry six decimals, prices twelve.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PerpOrder {
    pub venue: PerpVenue,
    pub action: PerpAction,
    /// `None` for a GMTrade cancel, whose bytes name the order alone.
    pub market: Option<PerpMarket>,
    /// `None` for a GMTrade cancel or update. Jupiter's is its position's.
    pub side: Option<PerpSide>,
    /// The collateral's mint: what the order takes in, or what a decrease
    /// pays out in.
    pub mint: Option<String>,
    /// Atoms of `mint` the order takes from the wallet (an increase), or
    /// takes out of the position (a GMTrade decrease).
    #[serde(serialize_with = "as_string")]
    pub collateral_atoms: u64,
    /// The collateral a Jupiter decrease takes out of the position, USD.
    #[serde(serialize_with = "as_string")]
    pub collateral_usd_e6: u64,
    /// The size the order adds or closes, USD.
    #[serde(serialize_with = "as_string")]
    pub size_usd_e6: u64,
    /// It closes the whole position.
    pub entire: bool,
    /// The price the order waits for, and whether at or above it, or at or
    /// below. A GMTrade update does not say which.
    #[serde(serialize_with = "price_as_string")]
    pub trigger_price_e12: Option<u128>,
    pub trigger_above: Option<bool>,
    /// The worst price the keeper may fill at. `None`: at any.
    #[serde(serialize_with = "price_as_string")]
    pub price_limit_e12: Option<u128>,
    /// GMTrade's keeper fee, held by the order: what is not used comes back.
    #[serde(serialize_with = "as_string")]
    pub execution_lamports: u64,
    /// The request or order account the transaction places or closes.
    pub order: String,
    pub position: Option<String>,
}

fn price_as_string<S: serde::Serializer>(v: &Option<u128>, s: S) -> Result<S::Ok, S::Error> {
    match v {
        Some(v) => s.serialize_some(&v.to_string()),
        None => s.serialize_none(),
    }
}

/// The params of a venue instruction, after its eight bytes.
struct Params<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Params<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], VaultError> {
        let end = self.at.checked_add(n).filter(|&e| e <= self.data.len());
        let end = end.ok_or_else(|| refuse("its params end early"))?;
        let out = &self.data[self.at..end];
        self.at = end;
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8, VaultError> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, VaultError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().expect("4 bytes")))
    }

    fn u64(&mut self) -> Result<u64, VaultError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().expect("8 bytes")))
    }

    fn u128(&mut self) -> Result<u128, VaultError> {
        Ok(u128::from_le_bytes(self.take(16)?.try_into().expect("16 bytes")))
    }

    fn bool(&mut self) -> Result<bool, VaultError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(refuse("a flag of its params is neither 0 nor 1")),
        }
    }

    /// Borsh's `Option`: a tag, then the value when it is 1.
    fn option<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T, VaultError>) -> Result<Option<T>, VaultError> {
        if self.bool()? {
            f(self).map(Some)
        } else {
            Ok(None)
        }
    }

    /// An option `buildPerp` leaves out, and the review has no line for.
    fn unset<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T, VaultError>, what: &str) -> Result<(), VaultError> {
        match self.option(f)? {
            Some(_) => Err(refuse(format!("it sets {what}"))),
            None => Ok(()),
        }
    }

    fn end(&self) -> Result<(), VaultError> {
        if self.at == self.data.len() {
            Ok(())
        } else {
            Err(refuse("bytes follow its params"))
        }
    }
}

/// The instruction's accounts, read as static keys.
struct Accounts<'t, 'a> {
    tx: &'t Wire<'a>,
    ix: &'t Instruction<'a>,
    program: [u8; 32],
}

impl Accounts<'_, '_> {
    fn key(&self, j: usize) -> Result<[u8; 32], VaultError> {
        if j >= self.ix.accounts.len() {
            return Err(refuse(format!("it names {} accounts, fewer than the venue's", self.ix.accounts.len())));
        }
        self.tx
            .account(self.ix, j)
            .copied()
            .ok_or_else(|| refuse("it names an account from a lookup table"))
    }

    /// An optional account Anchor sets to the program itself when absent.
    fn absent(&self, j: usize) -> Result<bool, VaultError> {
        Ok(self.key(j)? == self.program)
    }

    fn must_be(&self, j: usize, payer: &[u8; 32], what: &str) -> Result<(), VaultError> {
        let k = self.key(j)?;
        if k != *payer {
            return Err(refuse(format!("its {what} is {}, not this wallet", b58(&k))));
        }
        Ok(())
    }

    fn must_be_absent(&self, j: usize, what: &str) -> Result<(), VaultError> {
        if !self.absent(j)? {
            return Err(refuse(format!("it names a {what}, {}", b58(&self.key(j)?))));
        }
        Ok(())
    }

    /// Account `j` is the wallet's own token account of the mint at `mint`.
    fn own_account(&self, j: usize, mint: usize, payer: &[u8; 32], what: &str) -> Result<(), VaultError> {
        let (k, m) = (self.key(j)?, self.key(mint)?);
        if !own_ata(payer, &m, &k) {
            return Err(refuse(format!(
                "its {what} {} is not this wallet's token account of {}",
                b58(&k),
                b58(&m)
            )));
        }
        Ok(())
    }

    /// The instruction names exactly the accounts of `want`, in order. `None`
    /// is the one its bytes do not say how to derive.
    fn are(&self, want: &[(&str, Option<[u8; 32]>)]) -> Result<(), VaultError> {
        if self.ix.accounts.len() != want.len() {
            return Err(refuse(format!(
                "it names {} accounts, where the venue's takes {}",
                self.ix.accounts.len(),
                want.len()
            )));
        }
        for (j, (what, want)) in want.iter().enumerate() {
            let k = self.key(j)?;
            if let Some(want) = want.filter(|w| *w != k) {
                return Err(refuse(format!("its {what} is {}, not {}", b58(&k), b58(&want))));
            }
        }
        Ok(())
    }

    fn own_or_absent(&self, j: usize, mint: usize, payer: &[u8; 32], what: &str) -> Result<(), VaultError> {
        if self.absent(j)? {
            return Ok(());
        }
        if self.absent(mint)? {
            return Err(refuse(format!("its {what} names no mint")));
        }
        self.own_account(j, mint, payer, what)
    }
}

/// `account` is `owner`'s associated token account of `mint`, under either
/// token program.
fn own_ata(owner: &[u8; 32], mint: &[u8; 32], account: &[u8; 32]) -> bool {
    let (o, m) = (Address::from(*owner), Address::from(*mint));
    [TOKEN, TOKEN_2022]
        .iter()
        .any(|tp| crate::venues::ata(&o, tp, &m) == Some(*account))
}

fn derived(seeds: &[&[u8]], program: &Address) -> Result<[u8; 32], VaultError> {
    pda::find(seeds, program)
        .map(|(k, _)| k.to_bytes())
        .ok_or_else(|| refuse("an account of it has no address"))
}

/// `owner`'s associated account of `mint`, under the token program both
/// venues use.
fn token_account(owner: &[u8; 32], mint: &[u8; 32]) -> Result<[u8; 32], VaultError> {
    crate::venues::ata(&Address::from(*owner), &TOKEN, &Address::from(*mint))
        .ok_or_else(|| refuse("an account of it has no address"))
}

/// The Jupiter market `position` is the wallet's own on, by its name and
/// custody, and its side.
fn jupiter_market(payer: &[u8; 32], position: &[u8; 32]) -> Result<(PerpMarket, [u8; 32], PerpSide), VaultError> {
    for (name, custody) in &JUP_CUSTODIES {
        for (collateral, side, seed) in [(custody, PerpSide::Long, 1u8), (&JUP_USDC_CUSTODY, PerpSide::Short, 2)] {
            let seeds: [&[u8]; 6] =
                [b"position", payer, JUP_POOL.as_ref(), custody.as_ref(), collateral.as_ref(), &[seed]];
            if derived(&seeds, &JUPITER_PERPS)? == *position {
                let market = PerpMarket { name: (*name).into(), address: custody.to_string() };
                return Ok((market, custody.to_bytes(), side));
            }
        }
    }
    Err(refuse(format!("its position {} is not this wallet's", b58(position))))
}

/// The GMTrade market `account` is, and the decimals of its index token.
fn gmtrade_market(account: &[u8; 32]) -> Result<(PerpMarket, u8), VaultError> {
    let m = crate::markets::gmtrade(account)
        .ok_or_else(|| refuse(format!("its market {} is not one this version knows", b58(account))))?;
    Ok((PerpMarket { name: m.name.into(), address: m.token.into() }, m.decimals))
}

/// GMTrade's price, USD with 20 decimals for an atom of a token of
/// `decimals`, as USD with 12 for a whole one.
fn gm_price(unit: u128, decimals: u8) -> Result<u128, VaultError> {
    unit.checked_mul(10u128.pow(u32::from(decimals)))
        .map(|v| v / GM_USD_TO_E12)
        .ok_or_else(|| refuse("a price of it is out of range"))
}

/// USD with 20 decimals as USD with 6.
fn gm_usd(v: u128) -> u64 {
    u64::try_from(v / GM_USD_TO_E6).unwrap_or(u64::MAX)
}

/// One venue instruction of `tx`, which `payer` signs. `None`: GMTrade's
/// `prepare_user` or `prepare_position`, the wallet's own accounts on the
/// store, paid by it, in front of an order.
pub(crate) fn judge(payer: &[u8; 32], tx: &Wire<'_>, ix: &Instruction<'_>, venue: PerpVenue) -> Result<Option<PerpOrder>, VaultError> {
    let program = match venue {
        PerpVenue::Jupiter => JUPITER_PERPS,
        PerpVenue::Gmtrade => GMTRADE_STORE,
    }
    .to_bytes();
    let a = Accounts { tx, ix, program };
    let disc: [u8; 8] = ix
        .data
        .get(..8)
        .and_then(|d| d.try_into().ok())
        .ok_or_else(|| refuse(format!("a {} instruction without its eight bytes", venue.name())))?;
    let mut p = Params { data: ix.data, at: 8 };
    match venue {
        PerpVenue::Jupiter => jupiter(payer, &a, disc, &mut p),
        PerpVenue::Gmtrade => gmtrade(payer, &a, disc, &mut p),
    }
}

fn jupiter(payer: &[u8; 32], a: &Accounts<'_, '_>, disc: [u8; 8], p: &mut Params<'_>) -> Result<Option<PerpOrder>, VaultError> {
    let price = |e6: u64| u128::from(e6) * E6_TO_E12;
    // Every request but a cancel names its market's custody eighth.
    let order = |action, mint: usize, request: usize, position: usize| -> Result<PerpOrder, VaultError> {
        let (market, custody, side) = jupiter_market(payer, &a.key(position)?)?;
        if !matches!(action, PerpAction::Cancel) && a.key(7)? != custody {
            return Err(refuse(format!("its custody {} is not its position's", b58(&a.key(7)?))));
        }
        Ok(PerpOrder {
            venue: PerpVenue::Jupiter,
            action,
            market: Some(market),
            side: Some(side),
            mint: Some(b58(&a.key(mint)?)),
            collateral_atoms: 0,
            collateral_usd_e6: 0,
            size_usd_e6: 0,
            entire: false,
            trigger_price_e12: None,
            trigger_above: None,
            price_limit_e12: None,
            execution_lamports: 0,
            order: b58(&a.key(request)?),
            position: Some(b58(&a.key(position)?)),
        })
    };
    match disc {
        // owner, fundingAccount, perpetuals, pool, position, positionRequest,
        // positionRequestAta, custody, collateralCustody, inputMint,
        // referral, ...
        JUP_INCREASE => {
            a.must_be(0, payer, "owner")?;
            a.own_account(1, 9, payer, "funding account")?;
            a.must_be_absent(10, "referral")?;
            let size = p.u64()?;
            let collateral = p.u64()?;
            let side = match p.u8()? {
                1 => PerpSide::Long,
                2 => PerpSide::Short,
                _ => return Err(refuse("its side is neither long nor short")),
            };
            let limit = p.u64()?;
            p.unset(Params::u64, "a least output")?;
            let _counter = p.u64()?;
            p.end()?;
            if collateral == 0 && size == 0 {
                return Err(refuse("the increase adds nothing"));
            }
            let action = if size == 0 { PerpAction::AddCollateral } else { PerpAction::Increase };
            let order = order(action, 9, 5, 4)?;
            if order.side != Some(side) {
                return Err(refuse("its side is not its position's"));
            }
            Ok(Some(PerpOrder {
                collateral_atoms: collateral,
                size_usd_e6: size,
                price_limit_e12: Some(price(limit)),
                ..order
            }))
        }
        // owner, receivingAccount, perpetuals, pool, position,
        // positionRequest, positionRequestAta, custody, collateralCustody,
        // desiredMint, referral, ...
        JUP_DECREASE => {
            a.must_be(0, payer, "owner")?;
            a.own_account(1, 9, payer, "receiving account")?;
            a.must_be_absent(10, "referral")?;
            let collateral_usd = p.u64()?;
            let size = p.u64()?;
            let limit = p.u64()?;
            p.unset(Params::u64, "a least output")?;
            let entire = p.option(Params::bool)?.unwrap_or(false);
            let _counter = p.u64()?;
            p.end()?;
            let action = if size == 0 && !entire { PerpAction::RemoveCollateral } else { PerpAction::Decrease };
            Ok(Some(PerpOrder {
                collateral_usd_e6: collateral_usd,
                size_usd_e6: size,
                entire,
                price_limit_e12: Some(price(limit)),
                ..order(action, 9, 5, 4)?
            }))
        }
        // owner, receivingAccount, perpetuals, pool, position,
        // positionRequest, positionRequestAta, custody, custodyDoves,
        // custodyPythnet, collateralCustody, desiredMint, referral, ...
        JUP_DECREASE_2 => {
            a.must_be(0, payer, "owner")?;
            a.own_account(1, 11, payer, "receiving account")?;
            a.must_be_absent(12, "referral")?;
            let collateral_usd = p.u64()?;
            let size = p.u64()?;
            let trigger = match p.u8()? {
                0 => false,
                1 => true,
                _ => return Err(refuse("its request type is neither market nor trigger")),
            };
            let limit = p.option(Params::u64)?;
            p.unset(Params::u64, "a least output")?;
            let trigger_price = p.option(Params::u64)?;
            let above = p.option(Params::bool)?;
            let entire = p.option(Params::bool)?.unwrap_or(false);
            let _counter = p.u64()?;
            p.end()?;
            if trigger && trigger_price.is_none() {
                return Err(refuse("its trigger has no price"));
            }
            let action = match (trigger, size == 0 && !entire) {
                (true, _) => PerpAction::Trigger,
                (false, true) => PerpAction::RemoveCollateral,
                (false, false) => PerpAction::Decrease,
            };
            Ok(Some(PerpOrder {
                collateral_usd_e6: collateral_usd,
                size_usd_e6: size,
                entire,
                trigger_price_e12: trigger_price.map(price),
                trigger_above: above,
                price_limit_e12: limit.map(price),
                ..order(action, 11, 5, 4)?
            }))
        }
        JUP_CLOSE_REQUEST_3 => {
            p.end()?;
            let (request, position, mint) = (a.key(4)?, a.key(6)?, a.key(8)?);
            let (_, custody, _) = jupiter_market(payer, &position)?;
            let absent = Some(a.program);
            a.are(&[
                ("keeper", absent),
                ("owner", Some(*payer)),
                ("refund account", Some(token_account(payer, &mint)?)),
                ("pool", Some(JUP_POOL.to_bytes())),
                // The request keeps its owner, whom the program compares; its
                // token account below is the one the refund leaves.
                ("request", None),
                ("request's token account", Some(token_account(&request, &mint)?)),
                ("position", Some(position)),
                ("custody", Some(custody)),
                ("mint", Some(mint)),
                ("token program", Some(TOKEN.to_bytes())),
                ("system program", Some(SYSTEM.to_bytes())),
                ("token account program", Some(ATA_PROGRAM.to_bytes())),
                ("dispensing custody", absent),
                ("event authority", Some(derived(&[b"__event_authority"], &JUPITER_PERPS)?)),
                ("program", absent),
            ])?;
            Ok(Some(order(PerpAction::Cancel, 8, 4, 6)?))
        }
        d => Err(refuse(format!(
            "it is Jupiter Perps instruction {}, which this signer does not sign",
            hex(&d)
        ))),
    }
}

fn gmtrade(payer: &[u8; 32], a: &Accounts<'_, '_>, disc: [u8; 8], p: &mut Params<'_>) -> Result<Option<PerpOrder>, VaultError> {
    match disc {
        // owner, store, user / market, position, system_program
        GM_PREPARE_USER | GM_PREPARE_POSITION => {
            a.must_be(0, payer, "owner")?;
            Ok(None)
        }
        // owner, receiver, store, market, user, order, position,
        // initial_collateral_token, final_output_token, long_token,
        // short_token, four escrows, initial_collateral_token_source,
        // system, token, associated token, callback_authority,
        // callback_program, ...
        GM_CREATE_ORDER_V2 => {
            a.must_be(0, payer, "owner")?;
            a.must_be(1, payer, "receiver")?;
            a.own_or_absent(15, 7, payer, "collateral source")?;
            a.must_be_absent(20, "callback program")?;
            let _nonce = p.take(32)?;
            let kind = p.u8()?;
            let decrease_swap = p.option(Params::u8)?;
            let execution = p.u64()?;
            let swap_path = p.u8()?;
            let collateral = p.u64()?;
            let size = p.u128()?;
            let long = p.bool()?;
            let _collateral_long = p.bool()?;
            p.unset(Params::u128, "a least output")?;
            let trigger = p.option(Params::u128)?;
            let limit = p.option(Params::u128)?;
            let _unwrap = p.bool()?;
            p.unset(Params::u64, "a time to start from")?;
            let callback = p.option(Params::u8)?;
            p.end()?;
            if callback.is_some() {
                return Err(refuse("it asks for a callback"));
            }
            if swap_path != 0 {
                return Err(refuse("the order swaps through other markets"));
            }
            // What a close pays out, sold in the pool at its fee.
            if decrease_swap.is_some_and(|kind| kind != 0) {
                return Err(refuse("the order swaps what the close pays out"));
            }
            if execution > MAX_EXECUTION_LAMPORTS {
                return Err(refuse(format!(
                    "it holds {execution} lamports for the keeper, over the {MAX_EXECUTION_LAMPORTS} the signer allows"
                )));
            }
            let action = match kind {
                3 if size == 0 => PerpAction::AddCollateral,
                3 => PerpAction::Increase,
                4 if size == 0 => PerpAction::RemoveCollateral,
                4 => PerpAction::Decrease,
                6 => PerpAction::LimitIncrease,
                7 => PerpAction::TakeProfit,
                8 => PerpAction::StopLoss,
                k => return Err(refuse(format!("it is order kind {k}, not one a trader places"))),
            };
            if matches!(action, PerpAction::LimitIncrease | PerpAction::TakeProfit | PerpAction::StopLoss) && trigger.is_none() {
                return Err(refuse("its trigger has no price"));
            }
            // An increase takes the initial collateral; a decrease pays the
            // final output token.
            let (market, decimals) = gmtrade_market(&a.key(3)?)?;
            let price = |unit| gm_price(unit, decimals);
            // A long's limit waits for a fall and its profit for a rise, and
            // a short's the other way.
            let trigger_above = match action {
                PerpAction::TakeProfit => Some(long),
                PerpAction::LimitIncrease | PerpAction::StopLoss => Some(!long),
                _ => None,
            };
            let mint = if action.takes_collateral() { 7 } else { 8 };
            let mint = (!a.absent(mint)?).then(|| a.key(mint)).transpose()?;
            Ok(Some(PerpOrder {
                venue: PerpVenue::Gmtrade,
                action,
                market: Some(market),
                side: Some(if long { PerpSide::Long } else { PerpSide::Short }),
                mint: mint.as_ref().map(b58),
                collateral_atoms: collateral,
                collateral_usd_e6: 0,
                size_usd_e6: gm_usd(size),
                entire: false,
                trigger_price_e12: trigger.map(price).transpose()?,
                trigger_above,
                price_limit_e12: limit.map(price).transpose()?,
                execution_lamports: execution,
                order: b58(&a.key(5)?),
                position: (!a.absent(6)?).then(|| a.key(6).map(|k| b58(&k))).transpose()?,
            }))
        }
        // owner, store, market, order, callback_authority, callback_program, ...
        GM_UPDATE_ORDER_V2 => {
            a.must_be(0, payer, "owner")?;
            a.must_be_absent(5, "callback program")?;
            // A size of zero is one the program takes: a stop that closes nothing.
            p.unset(Params::u128, "a new size")?;
            let limit = p.option(Params::u128)?;
            let trigger = p.option(Params::u128)?;
            p.unset(Params::u128, "a least output")?;
            p.unset(Params::u64, "a time to start from")?;
            p.end()?;
            let (market, decimals) = gmtrade_market(&a.key(2)?)?;
            Ok(Some(PerpOrder {
                venue: PerpVenue::Gmtrade,
                action: PerpAction::Update,
                market: Some(market),
                side: None,
                mint: None,
                collateral_atoms: 0,
                collateral_usd_e6: 0,
                size_usd_e6: 0,
                entire: false,
                trigger_price_e12: trigger.map(|t| gm_price(t, decimals)).transpose()?,
                trigger_above: None,
                price_limit_e12: limit.map(|l| gm_price(l, decimals)).transpose()?,
                execution_lamports: 0,
                order: b58(&a.key(3)?),
                position: None,
            }))
        }
        GM_CLOSE_ORDER_V2 => {
            let order = a.key(8)?;
            let store = GM_STORE_ACCOUNT.as_ref();
            let (wallet, absent) = (Some(*payer), Some(a.program));
            let mut want = vec![
                ("executor", wallet),
                ("store", Some(GM_STORE_ACCOUNT.to_bytes())),
                ("store's wallet", Some(derived(&[b"store_wallet", store], &GMTRADE_STORE)?)),
                ("owner", wallet),
                ("receiver", wallet),
                ("rent receiver", wallet),
                ("user account", Some(derived(&[b"user", store, payer], &GMTRADE_STORE)?)),
                ("referrer", absent),
                // The order keeps its owner, whom the program compares; its
                // escrows below are the ones the refund leaves.
                ("order", None),
            ];
            // The initial collateral, the final output, the market's two
            // tokens, each named or absent: the mints, the order's escrows,
            // the accounts they are paid back to.
            let mints = [a.key(9)?, a.key(10)?, a.key(11)?, a.key(12)?];
            let of = |owner: &[u8; 32], mint: &[u8; 32]| {
                if *mint == a.program { Ok(a.program) } else { token_account(owner, mint) }
            };
            want.extend(mints.map(|m| ("mint", Some(m))));
            for m in &mints {
                want.push(("escrow", Some(of(&order, m)?)));
            }
            for (j, m) in mints.iter().enumerate() {
                // An order that gives SOL back unwrapped names the wallet
                // itself for its initial collateral.
                let unwrapped = j == 0 && *m == WSOL.to_bytes() && a.key(17)? == *payer;
                want.push(("refund account", if unwrapped { wallet } else { Some(of(payer, m)?) }));
            }
            want.extend([
                ("system program", Some(SYSTEM.to_bytes())),
                ("token program", Some(TOKEN.to_bytes())),
                ("token account program", Some(ATA_PROGRAM.to_bytes())),
                ("callback authority", absent),
                ("callback program", absent),
                ("callback shared data", absent),
                ("callback partitioned data", absent),
                ("event authority", Some(derived(&[b"__event_authority"], &GMTRADE_STORE)?)),
                ("program", absent),
            ]);
            a.are(&want)?;
            let reason = p.u32()? as usize;
            p.take(reason)?;
            p.end()?;
            Ok(Some(PerpOrder {
                venue: PerpVenue::Gmtrade,
                action: PerpAction::Cancel,
                market: None,
                side: None,
                mint: None,
                collateral_atoms: 0,
                collateral_usd_e6: 0,
                size_usd_e6: 0,
                entire: false,
                trigger_price_e12: None,
                trigger_above: None,
                price_limit_e12: None,
                execution_lamports: 0,
                order: b58(&order),
                position: None,
            }))
        }
        d => Err(refuse(format!("it is GMTrade instruction {}, which this signer does not sign", hex(&d)))),
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Anchor's discriminators, from the instructions' names.
    #[test]
    fn the_discriminators_are_the_idls() {
        fn global(name: &str) -> [u8; 8] {
            use sha2::Digest;
            sha2::Sha256::digest(format!("global:{name}").as_bytes())[..8].try_into().unwrap()
        }
        assert_eq!(JUP_INCREASE, global("create_increase_position_market_request"));
        assert_eq!(JUP_DECREASE, global("create_decrease_position_market_request"));
        assert_eq!(JUP_DECREASE_2, global("create_decrease_position_request2"));
        assert_eq!(JUP_CLOSE_REQUEST_3, global("close_position_request3"));
        assert_eq!(GM_PREPARE_USER, global("prepare_user"));
        assert_eq!(GM_PREPARE_POSITION, global("prepare_position"));
        assert_eq!(GM_CREATE_ORDER_V2, global("create_order_v2"));
        assert_eq!(GM_UPDATE_ORDER_V2, global("update_order_v2"));
        assert_eq!(GM_CLOSE_ORDER_V2, global("close_order_v2"));
    }

    use crate::sign::{inspect, Policy};
    use crate::testing::unsigned_v0_wire;
    use base64::Engine as _;
    use dad_tx::{AccountMeta, Instruction};

    const USDC: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
    const WSOL: &str = "So11111111111111111111111111111111111111112";

    /// What `buildPerp` answered, mainnet, December 2026: every operation of both
    /// venues, with an invented wallet, and the accounts that derive from it,
    /// where the wallets it was asked for were.
    struct Build {
        name: String,
        wallet: [u8; 32],
        wire: Vec<u8>,
        quote: serde_json::Value,
        accounts: serde_json::Value,
    }

    fn builds() -> Vec<Build> {
        let v: Vec<serde_json::Value> = serde_json::from_str(include_str!("../tests/fixtures/perp_builds.json")).unwrap();
        v.into_iter()
            .map(|b| Build {
                name: b["name"].as_str().unwrap().to_string(),
                wallet: crate::keys::decode_address(b["wallet"].as_str().unwrap()).unwrap(),
                wire: base64::engine::general_purpose::STANDARD.decode(b["transaction"].as_str().unwrap()).unwrap(),
                quote: b["quote"].clone(),
                accounts: b["accounts"].clone(),
            })
            .collect()
    }

    fn build(name: &str) -> Build {
        builds().into_iter().find(|b| b.name == name).unwrap()
    }

    fn order(b: &Build) -> PerpOrder {
        inspect(&b.wallet, &b.wire, &Policy::default())
            .unwrap_or_else(|e| panic!("{}: {e}", b.name))
            .perp
            .unwrap()
    }

    #[test]
    fn every_build_is_read_as_its_operation() {
        use PerpAction::*;
        let want = [
            ("jupiter_open", Increase),
            ("jupiter_open_funded", Increase),
            ("gmtrade_open_funded", Increase),
            ("jupiter_close", Decrease),
            ("jupiter_close_part", Decrease),
            ("jupiter_deposit", AddCollateral),
            ("jupiter_withdraw", RemoveCollateral),
            ("jupiter_take_profit", Trigger),
            ("jupiter_stop_loss", Trigger),
            ("gmtrade_close", Decrease),
            ("gmtrade_close_part", Decrease),
            ("gmtrade_limit", LimitIncrease),
            ("gmtrade_take_profit", TakeProfit),
            ("gmtrade_stop_loss", StopLoss),
            ("gmtrade_deposit", AddCollateral),
            ("gmtrade_withdraw", RemoveCollateral),
            ("gmtrade_update", Update),
            ("jupiter_cancel", Cancel),
            ("jupiter_cancel_sol", Cancel),
            ("gmtrade_cancel", Cancel),
            ("gmtrade_cancel_sol", Cancel),
        ];
        assert_eq!(builds().len(), want.len());
        for b in builds() {
            let o = order(&b);
            let (_, action) = want.iter().find(|(n, _)| *n == b.name).unwrap();
            assert_eq!(o.action, *action, "{}", b.name);
            let venue = if b.name.starts_with("jupiter") { PerpVenue::Jupiter } else { PerpVenue::Gmtrade };
            assert_eq!(o.venue, venue, "{}", b.name);
            assert_eq!(o.order, b.accounts["order"].as_str().unwrap(), "{}: the order the build names", b.name);
        }
    }

    #[test]
    fn a_perp_order_is_asked_for_every_time() {
        let asks = |s| crate::Review { id: 1, swaps: vec![s], send: None, asked: std::time::Instant::now() }.always_asks();
        for b in builds() {
            let s = inspect(&b.wallet, &b.wire, &Policy::default()).unwrap();
            // Without the order, what is left is a swap's.
            let swap = crate::Summary { perp: None, ..s.clone() };
            assert!(asks(s) && !asks(swap), "{}", b.name);
        }
    }

    #[test]
    fn an_open_says_its_collateral_and_size() {
        let b = build("jupiter_open");
        let s = inspect(&b.wallet, &b.wire, &Policy::default()).unwrap();
        let o = s.perp.clone().unwrap();
        let atoms: u64 = b.quote["collateralAmount"].as_str().unwrap().parse().unwrap();
        assert_eq!((o.side, o.mint.as_deref(), o.collateral_atoms), (Some(PerpSide::Long), Some(WSOL), atoms));
        assert_eq!(o.size_usd_e6, b.quote["notionalUsdE6"].as_u64().unwrap());
        // Over the mark: the most a long pays.
        assert!(o.price_limit_e12.unwrap() / E6_TO_E12 > u128::from(b.quote["mark"]["priceE6"].as_u64().unwrap()));
        assert_eq!((s.spend_mint.as_deref(), s.spend_max), (Some(WSOL), atoms));
        assert_eq!(s.venues, vec!["Jupiter Perps".to_string()]);

        // Funded: the venue's swap pays SOL for exactly the USDC the order
        // takes, and no more than its most.
        for name in ["jupiter_open_funded", "gmtrade_open_funded"] {
            let b = build(name);
            let s = inspect(&b.wallet, &b.wire, &Policy::default()).unwrap();
            let o = s.perp.unwrap();
            assert_eq!((s.spend_mint.as_deref(), s.receive_mint.as_deref(), o.mint.as_deref()), (Some(WSOL), Some(USDC), Some(USDC)));
            assert_eq!(o.collateral_atoms, b.quote["collateralAmount"].as_str().unwrap().parse::<u64>().unwrap());
            assert_eq!(s.receive_at_least, o.collateral_atoms);
            assert_eq!((s.spend_min, s.venues.len()), (0, 2));
            assert!(s.spend_max > 0);
        }
        let b = build("gmtrade_open_funded");
        let s = inspect(&b.wallet, &b.wire, &Policy::default()).unwrap();
        let o = s.perp.clone().unwrap();
        assert_eq!(s.version, crate::sign::Version::V1);
        assert_eq!(o.size_usd_e6, 20_000_000);
        assert_eq!(o.execution_lamports, 300_000);
        assert_eq!(s.venues.last().map(String::as_str), Some("GMTrade"));
        assert!(s.creates >= 2, "the user and the position prepared, the token accounts created");
    }

    #[test]
    fn a_part_closed_says_the_collateral_it_gives_back() {
        let o = order(&build("jupiter_close_part"));
        assert_eq!((o.entire, o.size_usd_e6, o.collateral_usd_e6, o.collateral_atoms), (false, 1_835_108_433, 618_519_233, 0));
        let o = order(&build("gmtrade_close_part"));
        assert_eq!((o.mint.as_deref(), o.size_usd_e6, o.collateral_atoms, o.collateral_usd_e6), (Some(WSOL), 697_280_200, 5_345_659_320, 0));
    }

    #[test]
    fn a_trigger_says_its_price() {
        let dollars = |e2: u128| Some(e2 * 10_000_000_000);
        let want = [
            ("jupiter_take_profit", dollars(20_000), Some(true), None),
            ("jupiter_stop_loss", dollars(5_000), Some(false), None),
            // A long that waits for a fall, and pays 1% more at most.
            ("gmtrade_limit", dollars(5_000), Some(false), dollars(5_050)),
            ("gmtrade_take_profit", Some(10_305_627_000_000), Some(true), None),
            ("gmtrade_stop_loss", Some(5_945_554_000_000), Some(false), None),
            // The bytes of a move do not say which way.
            ("gmtrade_update", Some(50_550_500_000_000), None, Some(51_056_005_000_000)),
        ];
        for (name, trigger, above, limit) in want {
            let o = order(&build(name));
            assert_eq!((o.trigger_price_e12, o.trigger_above, o.price_limit_e12), (trigger, above, limit), "{name}");
        }
        assert!(order(&build("jupiter_take_profit")).entire);
    }

    #[test]
    fn an_order_says_its_market_and_side() {
        use PerpSide::{Long, Short};
        let sol = ("SOL-PERP", "7xS2gz2bTp3fwCC7knJvUWTEU9Tycczu6VhJYKgi1wdz");
        let btc = ("BTC-PERP", "5Pv3gM9JrFFH883SWAhvJC9RPYmo8UNxuFtv5bMMALkm");
        let gm_sol = ("SOL-PERP · WSOL-USDC", "BwN2FWixP5JyKjJNyD1YcRKN1XhgvFtnzrPrkfyb4DkW");
        let gm_link = ("LINK-PERP · WSOL-USDC", "3pHXv5NsrxwkDdus2e1rTHoaNK9zUUnGwcwg1oeeCGzd");
        let want = [
            ("jupiter_open", Some(sol), Some(Long)),
            ("jupiter_open_funded", Some(sol), Some(Short)),
            ("jupiter_close", Some(sol), Some(Long)),
            ("jupiter_stop_loss", Some(sol), Some(Long)),
            ("jupiter_cancel", Some(btc), Some(Short)),
            ("jupiter_cancel_sol", Some(sol), Some(Long)),
            ("gmtrade_open_funded", Some(gm_sol), Some(Short)),
            ("gmtrade_limit", Some(gm_sol), Some(Long)),
            ("gmtrade_close", Some(gm_link), Some(Long)),
            ("gmtrade_update", Some(gm_sol), None),
            // Its bytes name the order, and nothing of its market.
            ("gmtrade_cancel", None, None),
        ];
        for (name, market, side) in want {
            let o = order(&build(name));
            let read = o.market.as_ref().map(|m| (m.name.as_str(), m.address.as_str()));
            assert_eq!((read, o.side), (market, side), "{name}");
        }
    }

    #[test]
    fn a_market_the_signer_cannot_name_is_not_signed_for() {
        for (name, j) in [("gmtrade_limit", 3), ("gmtrade_close", 3), ("gmtrade_update", 2)] {
            refused(name, |b| with_account(b, is_order, j, &stranger()), "not one this version knows");
        }
        // Jupiter's is its position's, the wallet's own.
        for name in ["jupiter_open", "jupiter_close", "jupiter_stop_loss"] {
            refused(name, |b| with_account(b, is_order, 4, &stranger()), "not this wallet's");
            refused(name, |b| with_account(b, is_order, 7, &stranger()), "not its position's");
        }
        // Long written as short: the discriminator, the size, the collateral.
        refused("jupiter_open", |b| changed(b, |ixs| ixs.iter_mut().find(|ix| is_order(ix)).unwrap().data[24] = 2), "its side");
    }

    #[test]
    fn what_the_review_has_no_line_for_is_refused() {
        // The last option of a GMTrade order but the callback, and Jupiter's
        // least output, after the side and the limit.
        let set = |b: &Build, from_end: usize, len: usize| {
            changed(b, |ixs| {
                let data = &mut ixs.iter_mut().find(|ix| is_order(ix)).unwrap().data;
                let at = data.len() - from_end;
                assert_eq!(data[at], 0);
                data[at] = 1;
                data.splice(at + 1..at + 1, vec![1; len]);
            })
        };
        refused("gmtrade_limit", |b| set(b, 2, 8), "a time to start from");
        refused("gmtrade_update", |b| set(b, 1, 8), "a time to start from");
        refused("gmtrade_update", |b| set(b, 2, 16), "a least output");
        refused("jupiter_open", |b| set(b, 9, 8), "a least output");
        // A resting order's size, zero too; and a close's proceeds swapped,
        // after the nonce, the kind and the option's tag.
        for size in [0, 1] {
            let sized = |ixs: &mut Vec<Instruction>| {
                let data = &mut ixs.iter_mut().find(|ix| is_order(ix)).unwrap().data;
                assert_eq!(data[8], 0);
                data[8] = 1;
                data.splice(9..9, u128::to_le_bytes(size));
            };
            refused("gmtrade_update", |b| changed(b, sized), "a new size");
        }
        for name in ["gmtrade_close", "gmtrade_stop_loss"] {
            let swapped = |ixs: &mut Vec<Instruction>| {
                let data = &mut ixs.iter_mut().find(|ix| is_order(ix)).unwrap().data;
                assert_eq!(data[41..43], [1, 0]);
                data[42] = 2;
            };
            refused(name, |b| changed(b, swapped), "swaps what the close pays out");
        }
    }

    #[test]
    fn another_wallet_signs_none_of_them() {
        let stranger = crate::keys::decode_address("B63AfSbthvDfR62VQ2pFG8k12c2nN7zztLgWKrRyALeH").unwrap();
        for b in builds() {
            assert!(matches!(inspect(&stranger, &b.wire, &Policy::default()), Err(VaultError::Refused(_))), "{}", b.name);
        }
    }

    /// `b`'s wire with the `j`th account of its venue instruction pointed at
    /// another static key: one that is neither the wallet nor a program.
    fn repoint(b: &Build, j: usize) -> Vec<u8> {
        let tx = Wire::parse(&b.wire).unwrap();
        let ix = tx
            .instructions
            .iter()
            .rfind(|ix| PerpVenue::of(&tx.keys[ix.program]).is_some())
            .unwrap();
        let at = ix.accounts.as_ptr() as usize - b.wire.as_ptr() as usize + j;
        // Not a program, not the account there now, not a token account the
        // transaction creates for the wallet.
        let mut taken: Vec<usize> = tx.instructions.iter().map(|ix| ix.program).collect();
        taken.push(ix.accounts[j] as usize);
        taken.extend(tx.instructions.iter().filter(|ix| ix.data == [1]).map(|ix| ix.accounts[1] as usize));
        let other = (1..tx.keys.len()).find(|k| tx.keys[*k] != b.wallet && !taken.contains(k)).unwrap();
        let mut wire = b.wire.clone();
        wire[at] = other as u8;
        wire
    }

    fn refused(name: &str, wire: impl FnOnce(&Build) -> Vec<u8>, words: &str) {
        let b = build(name);
        match inspect(&b.wallet, &wire(&b), &Policy::default()) {
            Err(VaultError::Refused(why)) => assert!(why.contains(words), "{name}: {why}"),
            other => panic!("{name}: signed {other:?}"),
        }
    }

    #[test]
    fn nobody_else_is_paid() {
        refused("jupiter_close", |b| repoint(b, 1), "receiving account");
        refused("jupiter_open", |b| repoint(b, 1), "funding account");
        refused("jupiter_open", |b| repoint(b, 10), "referral");
        refused("jupiter_cancel", |b| repoint(b, 2), "refund account");
        refused("gmtrade_limit", |b| repoint(b, 1), "receiver");
        refused("gmtrade_limit", |b| repoint(b, 20), "callback program");
        refused("gmtrade_cancel", |b| repoint(b, 5), "rent receiver");
        refused("gmtrade_cancel", |b| repoint(b, 18), "refund account");
    }

    /// `b` with its instructions as `change` leaves them.
    fn changed(b: &Build, change: impl FnOnce(&mut Vec<Instruction>)) -> Vec<u8> {
        let tx = Wire::parse(&b.wire).unwrap();
        let meta = |k: &[u8; 32]| AccountMeta::new(Address::from(*k), *k == b.wallet);
        let mut ixs = tx
            .instructions
            .iter()
            .map(|ix| Instruction {
                program_id: Address::from(tx.keys[ix.program]),
                accounts: (0..ix.accounts.len()).map(|j| meta(tx.account(ix, j).unwrap())).collect(),
                data: ix.data.to_vec(),
            })
            .collect();
        change(&mut ixs);
        unsigned_v0_wire(&Address::from(b.wallet), &ixs, [7; 32]).unwrap()
    }

    fn is_order(ix: &Instruction) -> bool {
        PerpVenue::of(&ix.program_id.to_bytes()).is_some() && ix.accounts.len() > 5
    }

    /// The funded fixtures buy their USDC on a PancakeSwap pool.
    fn is_swap(ix: &Instruction) -> bool {
        ix.program_id == Address::from_str_const("HpNfyc2Saw7RKkQd8nEL4khUcuPhQ7WwY1B2qjx8jxFq")
    }

    /// `key` for the `j`th account of the instruction `of` picks.
    fn with_account(b: &Build, of: fn(&Instruction) -> bool, j: usize, key: &[u8; 32]) -> Vec<u8> {
        changed(b, |ixs| ixs.iter_mut().find(|ix| of(ix)).unwrap().accounts[j] = AccountMeta::new(Address::from(*key), false))
    }

    fn stranger() -> [u8; 32] {
        crate::keys::decode_address("B63AfSbthvDfR62VQ2pFG8k12c2nN7zztLgWKrRyALeH").unwrap()
    }

    #[test]
    fn a_cancel_names_no_stranger_in_any_account() {
        for name in ["jupiter_cancel", "jupiter_cancel_sol", "gmtrade_cancel", "gmtrade_cancel_sol"] {
            let b = build(name);
            inspect(&b.wallet, &changed(&b, |_| {}), &Policy::default()).unwrap();
            let named = if name.starts_with("jupiter") { 15 } else { 30 };
            for j in 0..named {
                let read = inspect(&b.wallet, &with_account(&b, is_order, j, &stranger()), &Policy::default());
                assert!(matches!(read, Err(VaultError::Refused(_))), "{name}, account {j}: {read:?}");
            }
            let one_more = changed(&b, |ixs| {
                let order = ixs.iter_mut().find(|ix| is_order(ix)).unwrap();
                assert_eq!(order.accounts.len(), named);
                order.accounts.push(AccountMeta::new(Address::from(stranger()), false));
            });
            refused(name, |_| one_more, "where the venue's takes");
        }
    }

    #[test]
    fn a_cancel_gives_sol_back_to_the_wallet_and_a_token_to_its_account() {
        // SOL unwrapped goes to the wallet itself; its wSOL account is as good.
        let sol = build("gmtrade_cancel_sol");
        let wallet = sol.wallet;
        changed(&sol, |ixs| {
            let close = ixs.iter().find(|ix| is_order(ix)).unwrap();
            assert_eq!(close.accounts[17].pubkey.to_bytes(), wallet);
        });
        let wsol = token_account(&wallet, &super::WSOL.to_bytes()).unwrap();
        inspect(&wallet, &with_account(&sol, is_order, 17, &wsol), &Policy::default()).unwrap();
        // Of anything else the wallet is no account, nor in another place.
        for j in 18..21 {
            refused("gmtrade_cancel_sol", |b| with_account(b, is_order, j, &wallet), "refund account");
        }
        refused("gmtrade_cancel", |b| with_account(b, is_order, 17, &wallet), "refund account");
        refused("jupiter_cancel_sol", |b| with_account(b, is_order, 2, &wallet), "refund account");
    }

    #[test]
    fn a_funding_swap_is_the_wallets_into_exactly_the_collateral() {
        for name in ["jupiter_open_funded", "gmtrade_open_funded"] {
            let wsol = token_account(&build(name).wallet, &super::WSOL.to_bytes()).unwrap();
            refused(name, |b| with_account(b, is_swap, 0, &stranger()), "another wallet's");
            refused(name, |b| with_account(b, is_swap, 3, &stranger()), "account of SOL or USDC");
            refused(name, |b| with_account(b, is_swap, 4, &stranger()), "account of the collateral");
            refused(name, |b| with_account(b, is_swap, 4, &wsol), "account of the collateral");
            let data = |at: usize, byte: u8| {
                move |b: &Build| changed(b, |ixs| ixs.iter_mut().find(|ix| is_swap(ix)).unwrap().data[at] ^= byte)
            };
            refused(name, data(8, 1), "and the order takes");
            // An exact input names no most that it pays.
            refused(name, data(40, 1), "does not sign for");
        }
    }

    #[test]
    fn a_venue_is_called_directly_for_an_orders_collateral_alone() {
        let place = |ixs: &[Instruction], is: fn(&Instruction) -> bool| ixs.iter().position(is).unwrap();
        refused("jupiter_open_funded", |b| changed(b, |ixs| drop(ixs.remove(place(ixs, is_order)))), "directly");
        refused("jupiter_open_funded", |b| changed(b, |ixs| {
            let (swap, order) = (place(ixs, is_swap), place(ixs, is_order));
            ixs.swap(swap, order);
        }), "out of place");
        refused("jupiter_open_funded", |b| changed(b, |ixs| {
            let swap = place(ixs, is_swap);
            ixs.insert(swap, ixs[swap].clone());
        }), "out of place");
        // In front of an order that takes nothing from the wallet.
        let mut swap = None;
        changed(&build("jupiter_open_funded"), |ixs| swap = Some(ixs[place(ixs, is_swap)].clone()));
        refused("jupiter_close", |b| changed(b, |ixs| {
            let order = place(ixs, is_order);
            ixs.insert(order, swap.unwrap());
        }), "takes no collateral");
    }

    #[test]
    fn a_keeper_fee_over_the_cap_is_refused() {
        refused(
            "gmtrade_limit",
            |b| {
                let tx = Wire::parse(&b.wire).unwrap();
                let ix = tx.instructions.iter().find(|ix| ix.data.starts_with(&GM_CREATE_ORDER_V2)).unwrap();
                // The discriminator, the nonce, the kind, no swap type: the lamports.
                let at = ix.data.as_ptr() as usize - b.wire.as_ptr() as usize + 8 + 32 + 1 + 1;
                let mut wire = b.wire.clone();
                wire[at..at + 8].copy_from_slice(&(MAX_EXECUTION_LAMPORTS + 1).to_le_bytes());
                wire
            },
            "for the keeper",
        );
    }
}
