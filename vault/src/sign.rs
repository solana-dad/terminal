//! **The signer: swaps through the `swap` program, perp orders, and nothing
//! else.**
//!
//! The desktop signs without a prompt, and the extension may too, so what is
//! signed is decided here, on the bytes, not by the page that asked. A
//! transaction is signed when all of this holds:
//!
//! - it is legacy, v0 or v1, and the bytes are exactly one transaction;
//! - the wallet is the fee payer (key 0) and the only signer;
//! - it carries exactly one instruction of the `swap` program
//!   (`DADMMjfNnY6z8H9h9RfHZ9tfarBySsj4Yb65qLyKJDAD`, `dad_wire::consts`), and
//!   that instruction, read with the program's own parser, says:
//!   - account 0 is the wallet and account 1 the deploy's config;
//!   - the wire passes the program's static checks;
//!   - no platform fee and no third-party recipient;
//!   - the source is the wallet (SOL) or the wallet's own token account of
//!     the source mint, and so is the destination;
//!   - no other account of the wallet may go down, except the wallet's
//!     lamports by at most the rent the venues may charge in the CPI;
//!   - every venue step calls a venue the engine builds for
//!     ([`crate::venues::ALL`]);
//!   - the slippage the program allows is at most [`Policy::max_slippage_bps`];
//! - every other instruction is one of: Compute Budget, the Associated
//!   Token Account program (create, create-idempotent, paid by the wallet),
//!   SPL Token or Token-2022 (`SyncNative`, `CloseAccount` paying the
//!   wallet, by the wallet, and `TransferChecked` by the wallet into its own
//!   associated account of the mint: the tokens a sell gathers), the System program (`Transfer` from the wallet to
//!   its own wSOL account: the wrap of a buy), or the Pump.fun / PumpSwap
//!   `init_user_volume_accumulator` of the wallet's own accumulator, paid by
//!   the wallet;
//! - the priority fee is at most [`Policy::max_priority_lamports`]: unit
//!   price times limit in legacy and v0, the header's total in v1.
//!
//! Those are the instructions the router's `dad-assembler` emits (the ATA
//! creates, the accumulator inits, the wrap, the one `swap` instruction, the
//! closes, the compute budget). What a drain needs (a transfer to
//! someone else, an approval, a close that pays someone else, a program nobody
//! named, a venue called directly, a fee, a recipient that is not the wallet)
//! is refused in words, and so is a Jito tip: the app never asks for one.
//!
//! A perp order of Jupiter Perps or GMTrade ([`crate::perp`]) is the one
//! other thing signed here, in place of the `swap` instruction: one venue
//! instruction the signer reads with the venue's IDL, the same plumbing around
//! it, the same fee cap. In front of an order that takes collateral, and
//! nowhere else, one venue may be called directly, for a swap that buys
//! exactly that collateral ([`crate::fund`]).
//!
//! What does leave the wallet for good (SOL or tokens sent to someone, tokens
//! burned) is not read here: it has rules of its own ([`crate::send`]) and a
//! call of its own on the device, and a transaction that would pass there is
//! refused on this path.
//!
//! The venues' own instructions run inside the program, which measures every
//! account of the wallet the instruction names and reverts on a delta its
//! claims do not allow (SPEC §6-§7). So the claims are the whole of what the
//! swap may do to the wallet, and [`Summary`] says them: spend exactly (or at
//! most) this, receive at least that. What they do not say is whether the
//! price is fair: that is the quote's, and a prompt shows it.

use dad_token::address::{
    ASSOCIATED_TOKEN_PROGRAM as ATA_PROGRAM, COMPUTE_BUDGET_PROGRAM as COMPUTE_BUDGET,
    SYSTEM_PROGRAM as SYSTEM, TOKEN_2022_PROGRAM as TOKEN_2022, TOKEN_PROGRAM as TOKEN,
    WRAPPED_SOL_MINT as WSOL_MINT,
};
use dad_wire::consts::{CONFIG_PDA, PROGRAM_ID};
use dad_wire::wire::{StepKind, SwapView};
use ed25519_dalek::{Signer, SigningKey};
use serde::Serialize;
use solana_address::Address;

use crate::fund::{self, Funding};
use crate::perp::{self, PerpOrder, PerpVenue};
use crate::venues::{self, ata};
use crate::VaultError;

/// What the signer allows beyond the shape of a swap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// The most a transaction may bid in priority fee, in lamports.
    pub max_priority_lamports: u64,
    /// The most slippage the program may allow on the route, in bps.
    pub max_slippage_bps: u16,
}

impl Default for Policy {
    /// 0.01 SOL of priority fee, five times the app's own cap (0.002 SOL,
    /// priority `high`); 50 % of slippage, twice the app's largest preset.
    fn default() -> Self {
        Policy {
            max_priority_lamports: 10_000_000,
            max_slippage_bps: 5_000,
        }
    }
}

/// The most the venues may take from the wallet's lamports inside the swap,
/// besides a SOL side: the assembler's `PAYER_RENT_CAP`, 0.1 SOL.
const MAX_RENT_ALLOWANCE: u64 = dad_assembler::PAYER_RENT_CAP;

const SIGNATURE_LEN: usize = 64;
/// The runtime's compute-unit limit when a transaction sets none: per instruction, and in all.
const DEFAULT_UNITS_PER_IX: u64 = 200_000;
const MAX_UNITS: u64 = 1_400_000;

/// A v1 message starts with this byte (`solana_message::v1::V1_PREFIX`).
const V1_PREFIX: u8 = 0x81;
/// v1's config mask (SIMD-0385): the bits this signer reads.
const MASK_PRIORITY_FEE: u32 = 0b11;
const MASK_COMPUTE_UNIT_LIMIT: u32 = 0b100;
const MASK_LOADED_ACCOUNTS: u32 = 0b1000;
const MASK_HEAP_SIZE: u32 = 0b1_0000;
const MASK_KNOWN: u32 =
    MASK_PRIORITY_FEE | MASK_COMPUTE_UNIT_LIMIT | MASK_LOADED_ACCOUNTS | MASK_HEAP_SIZE;

/// `init_user_volume_accumulator`, the same eight bytes on Pump.fun and PumpSwap.
const INIT_ACCUMULATOR: [u8; 8] = dad_venue_pumpswap::program::instruction::INIT_USER_VOLUME_ACCUMULATOR;
const _: () = assert!(matches!(
    (INIT_ACCUMULATOR, dad_venue_pumpfun::program::instruction::INIT_USER_VOLUME_ACCUMULATOR),
    ([a0, a1, a2, a3, a4, a5, a6, a7], [b0, b1, b2, b3, b4, b5, b6, b7])
        if a0 == b0 && a1 == b1 && a2 == b2 && a3 == b3 && a4 == b4 && a5 == b5 && a6 == b6 && a7 == b7
));

pub(crate) fn bad(why: &str) -> VaultError {
    VaultError::BadTransaction(why.to_string())
}

pub(crate) fn refuse(why: impl Into<String>) -> VaultError {
    VaultError::Refused(why.into())
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn byte(&mut self) -> Result<u8, VaultError> {
        let b = *self
            .bytes
            .get(self.at)
            .ok_or_else(|| bad("it ends early"))?;
        self.at += 1;
        Ok(b)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], VaultError> {
        let end = self
            .at
            .checked_add(n)
            .filter(|&e| e <= self.bytes.len())
            .ok_or_else(|| bad("it ends early"))?;
        let out = &self.bytes[self.at..end];
        self.at = end;
        Ok(out)
    }

    fn u16(&mut self) -> Result<u16, VaultError> {
        Ok(u16::from_le_bytes(
            self.take(2)?.try_into().expect("2 bytes"),
        ))
    }

    fn u32(&mut self) -> Result<u32, VaultError> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("4 bytes"),
        ))
    }

    fn u64(&mut self) -> Result<u64, VaultError> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().expect("8 bytes"),
        ))
    }

    /// Solana's compact-u16: seven bits a byte, at most three bytes.
    fn compact(&mut self) -> Result<usize, VaultError> {
        let mut value = 0usize;
        for i in 0..3 {
            let b = self.byte()?;
            value |= ((b & 0x7f) as usize) << (7 * i);
            if b & 0x80 == 0 {
                return if value > u16::MAX as usize {
                    Err(bad("a length overflows"))
                } else {
                    Ok(value)
                };
            }
        }
        Err(bad("a length overflows"))
    }

    fn key(&mut self) -> Result<[u8; 32], VaultError> {
        Ok(self.take(32)?.try_into().expect("32 bytes"))
    }
}

pub(crate) struct Instruction<'a> {
    pub(crate) program: usize,
    pub(crate) accounts: &'a [u8],
    pub(crate) data: &'a [u8],
}

/// The transaction formats the signer reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Version {
    Legacy,
    V0,
    V1,
}

/// A transaction read far enough to judge it: its message's span, where its
/// signatures sit, and the message's static keys, instructions and budget.
pub(crate) struct Wire<'a> {
    pub(crate) version: Version,
    /// The signed bytes: the message, version prefix included.
    message: core::ops::Range<usize>,
    /// Where the first signature (the fee payer's) sits.
    first_signature: usize,
    pub(crate) signatures: usize,
    pub(crate) required: u8,
    pub(crate) keys: Vec<[u8; 32]>,
    /// The recent blockhash the message was built on.
    pub(crate) blockhash: [u8; 32],
    pub(crate) instructions: Vec<Instruction<'a>>,
    /// v1's header: the priority fee, in lamports.
    v1_priority_fee: Option<u64>,
}

impl<'a> Wire<'a> {
    pub(crate) fn parse(bytes: &'a [u8]) -> Result<Wire<'a>, VaultError> {
        if bytes.first() == Some(&V1_PREFIX) {
            Self::parse_v1(bytes)
        } else {
            Self::parse_legacy_or_v0(bytes)
        }
    }

    /// Legacy and v0: the signatures first, behind their compact count.
    fn parse_legacy_or_v0(bytes: &'a [u8]) -> Result<Wire<'a>, VaultError> {
        let mut r = Reader { bytes, at: 0 };
        let signatures = r.compact()?;
        let first_signature = r.at;
        r.take(
            signatures
                .checked_mul(SIGNATURE_LEN)
                .ok_or_else(|| bad("too many signatures"))?,
        )?;
        let message_at = r.at;
        let first = r.byte()?;
        let versioned = first & 0x80 != 0;
        if versioned && first & 0x7f != 0 {
            return Err(refuse(format!(
                "a v{} transaction in a v0 envelope",
                first & 0x7f
            )));
        }
        let required = if versioned { r.byte()? } else { first };
        let _readonly_signed = r.byte()?;
        let _readonly_unsigned = r.byte()?;
        let key_count = r.compact()?;
        let keys = (0..key_count)
            .map(|_| r.key())
            .collect::<Result<Vec<_>, _>>()?;
        let blockhash = r.key()?;
        let ix_count = r.compact()?;
        let mut instructions = Vec::with_capacity(ix_count);
        for _ in 0..ix_count {
            let program = r.byte()? as usize;
            let n = r.compact()?;
            let accounts = r.take(n)?;
            let n = r.compact()?;
            let data = r.take(n)?;
            instructions.push(Instruction {
                program,
                accounts,
                data,
            });
        }
        if versioned {
            let tables = r.compact()?;
            for _ in 0..tables {
                r.take(32)?;
                let writable = r.compact()?;
                r.take(writable)?;
                let readonly = r.compact()?;
                r.take(readonly)?;
            }
        }
        if r.at != bytes.len() {
            return Err(bad("bytes follow the message"));
        }
        Ok(Wire {
            version: if versioned {
                Version::V0
            } else {
                Version::Legacy
            },
            message: message_at..bytes.len(),
            first_signature,
            signatures,
            required,
            keys,
            blockhash,
            instructions,
            v1_priority_fee: None,
        })
    }

    /// v1 (SIMD-0385): the message first, `0x81` included, then exactly
    /// `num_required_signatures` signatures with no count in front.
    fn parse_v1(bytes: &'a [u8]) -> Result<Wire<'a>, VaultError> {
        let mut r = Reader { bytes, at: 1 };
        let required = r.byte()?;
        let _readonly_signed = r.byte()?;
        let _readonly_unsigned = r.byte()?;
        let mask = r.u32()?;
        if mask & !MASK_KNOWN != 0 {
            return Err(bad(
                "its v1 header sets a config bit this signer does not know",
            ));
        }
        let fee_bits = mask & MASK_PRIORITY_FEE;
        if fee_bits != 0 && fee_bits != MASK_PRIORITY_FEE {
            return Err(bad("its v1 header sets half of the priority fee"));
        }
        let blockhash = r.key()?;
        let ix_count = r.byte()? as usize;
        let key_count = r.byte()? as usize;
        let keys = (0..key_count)
            .map(|_| r.key())
            .collect::<Result<Vec<_>, _>>()?;
        let v1_priority_fee = if fee_bits != 0 { Some(r.u64()?) } else { None };
        if mask & MASK_COMPUTE_UNIT_LIMIT != 0 {
            r.u32()?;
        }
        if mask & MASK_LOADED_ACCOUNTS != 0 {
            r.u32()?;
        }
        if mask & MASK_HEAP_SIZE != 0 {
            r.u32()?;
        }
        let mut headers = Vec::with_capacity(ix_count);
        for _ in 0..ix_count {
            let program = r.byte()? as usize;
            let accounts = r.byte()? as usize;
            let data = r.u16()? as usize;
            headers.push((program, accounts, data));
        }
        let mut instructions = Vec::with_capacity(ix_count);
        for (program, n_accounts, n_data) in headers {
            let accounts = r.take(n_accounts)?;
            let data = r.take(n_data)?;
            instructions.push(Instruction {
                program,
                accounts,
                data,
            });
        }
        let message_end = r.at;
        let signatures = required as usize;
        r.take(signatures * SIGNATURE_LEN)?;
        if r.at != bytes.len() {
            return Err(bad("bytes follow the signatures"));
        }
        Ok(Wire {
            version: Version::V1,
            message: 0..message_end,
            first_signature: message_end,
            signatures,
            required,
            keys,
            blockhash,
            instructions,
            v1_priority_fee,
        })
    }

    /// An instruction's `n`th account, when it is a static key (a lookup table's is unknown here).
    pub(crate) fn account(&self, ix: &Instruction<'_>, n: usize) -> Option<&[u8; 32]> {
        ix.accounts.get(n).and_then(|&i| self.keys.get(i as usize))
    }

    /// The bytes signed by `key`: its signature in the fee payer's slot.
    pub(crate) fn signed_by(&self, key: &SigningKey, wire: &[u8]) -> Vec<u8> {
        let signature = key.sign(&wire[self.message.clone()]);
        let mut signed = wire.to_vec();
        let slot = self.first_signature;
        signed[slot..slot + SIGNATURE_LEN].copy_from_slice(&signature.to_bytes());
        signed
    }
}

/// The compute budget a transaction asks for, read one Compute Budget
/// instruction at a time.
#[derive(Default)]
pub(crate) struct Budget {
    unit_price: Option<u64>,
    unit_limit: Option<u32>,
}

impl Budget {
    /// `ix`, instruction `n` and one of the Compute Budget program's: the
    /// limit and the price kept, the heap and the loaded-data size let
    /// through, anything else refused.
    pub(crate) fn read(&mut self, ix: &Instruction<'_>, n: usize) -> Result<(), VaultError> {
        match ix.data.first() {
            Some(1) | Some(4) if ix.data.len() == 5 => {}
            Some(2) if ix.data.len() == 5 => {
                if self.unit_limit.replace(u32_at(ix.data, 1).unwrap()).is_some() {
                    return Err(refuse("it sets the compute-unit limit twice"));
                }
            }
            Some(3) if ix.data.len() == 9 => {
                if self.unit_price.replace(u64_at(ix.data, 1).unwrap()).is_some() {
                    return Err(refuse("it sets the compute-unit price twice"));
                }
            }
            _ => {
                return Err(refuse(format!(
                    "instruction {n} is a compute-budget instruction this signer does not know"
                )))
            }
        }
        Ok(())
    }

    /// The priority fee in lamports: v1 carries the total in its header,
    /// and its compute-budget instructions are no-ops; legacy and v0 pay
    /// price × limit, the runtime's default limit for `others` instructions
    /// when none is set.
    pub(crate) fn priority(&self, tx: &Wire<'_>, others: u64) -> u128 {
        match tx.version {
            Version::V1 => u128::from(tx.v1_priority_fee.unwrap_or(0)),
            Version::Legacy | Version::V0 => {
                let limit = self
                    .unit_limit
                    .map(u64::from)
                    .unwrap_or((others * DEFAULT_UNITS_PER_IX).min(MAX_UNITS));
                (self.unit_price.unwrap_or(0) as u128 * limit as u128).div_ceil(1_000_000)
            }
        }
    }
}

pub(crate) fn b58(key: &[u8; 32]) -> String {
    bs58::encode(key).into_string()
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    data.get(at..at + 4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
}

pub(crate) fn u64_at(data: &[u8], at: usize) -> Option<u64> {
    data.get(at..at + 8)
        .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
}

/// A `u64` as a decimal string: a JSON number past 2^53 loses its last
/// digits in the extension's JavaScript, and these are amounts a trader
/// approves.
pub(crate) fn as_string<S: serde::Serializer>(v: &u64, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&v.to_string())
}

/// **What a swap the signer accepts does to the wallet**, read from the
/// `swap` instruction's claims: the boxes the program holds the wallet's
/// deltas to. Amounts are atoms of the mint, or lamports where the mint is
/// `None` (the wallet's SOL), serialised as decimal strings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub version: Version,
    /// The wallet: fee payer and only signer.
    pub wallet: String,
    /// The mint spent, `None` for SOL.
    pub spend_mint: Option<String>,
    /// What the swap spends, at least and at most: the same number on an
    /// exact-in token source; on SOL the most adds the rent the venues may
    /// charge in the same box; exact-out spends from zero to its cap.
    #[serde(serialize_with = "as_string")]
    pub spend_min: u64,
    #[serde(serialize_with = "as_string")]
    pub spend_max: u64,
    /// The mint received, `None` for SOL.
    pub receive_mint: Option<String>,
    /// The least the wallet receives, or the transaction fails. On SOL it is
    /// net of the rent the venues may charge in the same box.
    #[serde(serialize_with = "as_string")]
    pub receive_at_least: u64,
    /// Lamports the venues may take from the wallet inside the swap when
    /// neither side is SOL (an accumulator, a creator vault's rent).
    #[serde(serialize_with = "as_string")]
    pub rent_allowance: u64,
    /// The venues, in the order the route calls them.
    pub venues: Vec<String>,
    /// The slippage the program allows over the quoted rates, in bps.
    pub slippage_bps: u16,
    /// The priority fee the transaction bids, in lamports.
    #[serde(serialize_with = "as_string")]
    pub priority_lamports: u64,
    /// Accounts the transaction creates for the wallet before the swap
    /// (token accounts, volume accumulators): each costs rent, most of it
    /// returned when the account is closed.
    pub creates: u32,
    /// The recent blockhash the transaction was built on, base58. It lives
    /// 150 blocks: the extension asks the chain whether it still does before
    /// it signs a swap that waited for the trader.
    pub blockhash: String,
    /// A perp order ([`crate::perp`]): what its venue instruction says. The
    /// fields above are then the swap that funds its collateral, or, without
    /// one, the collateral it takes from the wallet.
    pub perp: Option<PerpOrder>,
}

/// Why `wire` is not a swap `payer` may sign under `policy`, or nothing.
pub fn check(payer: &[u8; 32], wire: &[u8], policy: &Policy) -> Result<(), VaultError> {
    inspect(payer, wire, policy).map(|_| ())
}

/// What `wire` does to `payer`'s wallet, when it is a swap the signer signs.
pub fn inspect(payer: &[u8; 32], wire: &[u8], policy: &Policy) -> Result<Summary, VaultError> {
    let tx = Wire::parse(wire)?;
    judge(payer, &tx, policy)
}

fn judge(payer: &[u8; 32], tx: &Wire<'_>, policy: &Policy) -> Result<Summary, VaultError> {
    if tx.required == 0 {
        return Err(bad("its header asks for no signature"));
    }
    if tx.keys.first() != Some(payer) {
        return Err(refuse("this wallet is not the fee payer"));
    }
    if tx.required != 1 {
        return Err(refuse(format!(
            "it needs {} signers, and a swap needs only the wallet",
            tx.required
        )));
    }
    if tx.signatures != 1 {
        return Err(bad("its signature count does not match its header"));
    }
    if tx.instructions.is_empty() {
        return Err(refuse("it does nothing"));
    }

    let wsol_account = ata(&Address::from(*payer), &TOKEN, &WSOL_MINT);
    let (compute_budget, system, ata_program) = (
        COMPUTE_BUDGET.to_bytes(),
        SYSTEM.to_bytes(),
        ATA_PROGRAM.to_bytes(),
    );
    let (token, token_2022) = (TOKEN.to_bytes(), TOKEN_2022.to_bytes());
    let pumps = [
        dad_venue_pumpfun::program::PROGRAM.to_bytes(),
        dad_venue_pumpswap::program::PROGRAM.to_bytes(),
    ];

    let mut budget = Budget::default();
    let mut others = 0u64;
    let mut swap: Option<Summary> = None;
    let mut creates = 0u32;
    let mut order: Option<PerpOrder> = None;
    // The swap in front of a perp order, that buys its collateral.
    let mut funding: Option<Funding> = None;
    let mut prepares = 0u32;

    for (n, ix) in tx.instructions.iter().enumerate() {
        let n = n + 1;
        let program = tx.keys.get(ix.program).ok_or_else(|| {
            refuse(format!(
                "instruction {n} calls a program from a lookup table"
            ))
        })?;
        if *program == compute_budget {
            budget.read(ix, n)?;
            continue;
        }
        others += 1;
        if *program == PROGRAM_ID {
            if swap.is_some() {
                return Err(refuse(format!(
                    "instruction {n} is a second swap; a trade is one"
                )));
            }
            swap = Some(judge_swap(payer, tx, ix, policy).map_err(|e| match e {
                VaultError::Refused(why) => refuse(format!("instruction {n}: {why}")),
                other => other,
            })?);
            continue;
        }
        if let Some(venue) = PerpVenue::of(program) {
            let read = perp::judge(payer, tx, ix, venue).map_err(|e| match e {
                VaultError::Refused(why) => refuse(format!("instruction {n} ({}): {why}", venue.name())),
                other => other,
            })?;
            match read {
                perp::Read::Prepare => {
                    prepares += 1;
                    creates += 1;
                }
                perp::Read::Order(o) => {
                    if order.replace(o).is_some() {
                        return Err(refuse(format!(
                            "instruction {n} is a second perp order; a trade is one"
                        )));
                    }
                }
            }
            continue;
        }
        if pumps.contains(program) {
            // The wallet's own volume accumulator, paid by the wallet.
            let init = ix.data == INIT_ACCUMULATOR
                && tx.account(ix, 0) == Some(payer)
                && tx.account(ix, 1) == Some(payer);
            if !init {
                return Err(refuse(format!(
                    "instruction {n} calls {} directly; a swap goes through the swap program",
                    b58(program)
                )));
            }
            creates += 1;
            continue;
        }
        if *program == system {
            // Transfer: u32 2, then the lamports; from the wallet, to its wSOL account.
            let transfer = ix.data.len() == 12 && u32_at(ix.data, 0) == Some(2);
            if !transfer {
                return Err(refuse(format!(
                    "instruction {n} is a System instruction other than a transfer"
                )));
            }
            if tx.account(ix, 0) != Some(payer) {
                return Err(refuse(format!(
                    "instruction {n} moves SOL from another account"
                )));
            }
            match tx.account(ix, 1) {
                Some(to) if Some(*to) == wsol_account => {}
                Some(to) => {
                    return Err(refuse(format!(
                        "instruction {n} sends SOL to {}, not to this wallet's wSOL account",
                        b58(to)
                    )))
                }
                None => {
                    return Err(refuse(format!(
                        "instruction {n} sends SOL to an account from a lookup table"
                    )))
                }
            }
            continue;
        }
        if *program == token || *program == token_2022 {
            match ix.data.first() {
                Some(17) if ix.data.len() == 1 => {}
                Some(9) if ix.data.len() == 1 => {
                    if tx.account(ix, 1) != Some(payer) || tx.account(ix, 2) != Some(payer) {
                        return Err(refuse(format!(
                            "instruction {n} closes a token account into another wallet"
                        )));
                    }
                }
                // TransferChecked: the wallet moves its own tokens into its own
                // associated account of the same mint, the one a sell takes
                // them from.
                Some(12) if ix.data.len() == 10 => {
                    let token_program = if *program == token { TOKEN } else { TOKEN_2022 };
                    let wallet = Address::from(*payer);
                    let ours = match (tx.account(ix, 1), tx.account(ix, 2)) {
                        (Some(mint), Some(to)) => {
                            Some(*to) == ata(&wallet, &token_program, &Address::from(*mint))
                        }
                        _ => false,
                    };
                    if !ours || tx.account(ix, 3) != Some(payer) {
                        return Err(refuse(format!(
                            "instruction {n} moves tokens somewhere other than this wallet's own token account"
                        )));
                    }
                    if tx.account(ix, 0) == tx.account(ix, 2) {
                        return Err(refuse(format!("instruction {n} moves tokens onto themselves")));
                    }
                }
                Some(tag) => {
                    return Err(refuse(format!(
                        "instruction {n} is token instruction {tag}, not a wrap, a close or a move into the wallet's own account"
                    )))
                }
                None => {
                    return Err(refuse(format!(
                        "instruction {n} is an empty token instruction"
                    )))
                }
            }
            continue;
        }
        if *program == ata_program {
            // Create ([] or [0]) and create-idempotent ([1]), paid by the wallet.
            if !matches!(ix.data, [] | [0] | [1]) {
                return Err(refuse(format!(
                    "instruction {n} is an associated-token instruction other than a create"
                )));
            }
            if tx.account(ix, 0) != Some(payer) {
                return Err(refuse(format!(
                    "instruction {n} creates an account another wallet pays for"
                )));
            }
            creates += 1;
            continue;
        }
        let of_instruction = |e| match e {
            VaultError::Refused(why) => refuse(format!("instruction {n}: {why}")),
            other => other,
        };
        if let Some(f) = fund::read(payer, tx, ix).map_err(of_instruction)? {
            if order.is_some() || funding.replace(f).is_some() {
                return Err(refuse(format!(
                    "instruction {n} is a swap out of place; an order has one, in front of it"
                )));
            }
            continue;
        }
        return Err(refuse(format!(
            "instruction {n} calls {}, a program this signer does not sign for",
            b58(program)
        )));
    }
    let mut summary = match (swap, order) {
        (_, None) if prepares > 0 => {
            return Err(refuse("it prepares GMTrade accounts for no order"))
        }
        (_, None) if funding.is_some() => {
            return Err(refuse("it calls a venue directly; a swap goes through the swap program"))
        }
        (Some(s), None) => s,
        (None, Some(o)) => perp_summary(payer, funding, o, prepares)?,
        (Some(_), Some(_)) => {
            return Err(refuse("it carries a swap and a perp order; a trade is one"))
        }
        (None, None) => return Err(refuse("it calls the swap program nowhere, and no perp venue")),
    };

    let priority = budget.priority(tx, others);
    if priority > policy.max_priority_lamports as u128 {
        return Err(refuse(format!(
            "its priority fee is {priority} lamports, over the {} the signer allows",
            policy.max_priority_lamports
        )));
    }
    summary.version = tx.version;
    summary.priority_lamports = priority as u64;
    summary.creates = creates;
    summary.blockhash = b58(&tx.blockhash);
    Ok(summary)
}

/// A perp order and the swap that funds it, if one does: the swap only in
/// front of an order that takes collateral, into exactly that collateral.
fn perp_summary(payer: &[u8; 32], funding: Option<Funding>, o: PerpOrder, prepares: u32) -> Result<Summary, VaultError> {
    if prepares > 0 && o.venue != PerpVenue::Gmtrade {
        return Err(refuse("it prepares GMTrade accounts for another venue's order"));
    }
    let mut summary = Summary {
        version: Version::Legacy,
        wallet: b58(payer),
        spend_mint: None,
        spend_min: 0,
        spend_max: 0,
        receive_mint: None,
        receive_at_least: 0,
        rent_allowance: 0,
        venues: Vec::new(),
        slippage_bps: 0,
        priority_lamports: 0,
        creates: 0,
        blockhash: String::new(),
        perp: None,
    };
    match funding {
        Some(f) => {
            if !o.action.takes_collateral() {
                return Err(refuse("it swaps in front of an order that takes no collateral"));
            }
            let collateral = o.mint.as_deref().and_then(crate::keys::decode_address);
            let account = collateral.and_then(|m| ata(&Address::from(*payer), &TOKEN, &Address::from(m)));
            if account != Some(f.into) {
                return Err(refuse("its swap does not pay this wallet's account of the collateral"));
            }
            if f.out != o.collateral_atoms {
                return Err(refuse(format!(
                    "its swap buys {} atoms of the collateral, and the order takes {}",
                    f.out, o.collateral_atoms
                )));
            }
            summary.spend_mint = Some(f.pays.to_string());
            summary.spend_max = f.most;
            summary.receive_mint.clone_from(&o.mint);
            summary.receive_at_least = f.out;
            summary.venues.push(f.venue.to_string());
        }
        None if o.action.takes_collateral() && o.collateral_atoms > 0 => {
            summary.spend_mint.clone_from(&o.mint);
            summary.spend_min = o.collateral_atoms;
            summary.spend_max = o.collateral_atoms;
        }
        None => {}
    }
    summary.venues.push(o.venue.name().to_string());
    summary.perp = Some(o);
    Ok(summary)
}

/// The one `swap` instruction: its accounts, its wire, its claims.
fn judge_swap(
    payer: &[u8; 32],
    tx: &Wire<'_>,
    ix: &Instruction<'_>,
    policy: &Policy,
) -> Result<Summary, VaultError> {
    let keys: Vec<[u8; 32]> = (0..ix.accounts.len())
        .map(|j| {
            tx.account(ix, j)
                .copied()
                .ok_or_else(|| refuse("the swap names an account from a lookup table"))
        })
        .collect::<Result<_, _>>()?;
    if keys.first() != Some(payer) {
        return Err(refuse("the swap's payer is not this wallet"));
    }
    if keys.get(1) != Some(&CONFIG_PDA) {
        return Err(refuse("the swap reads a config that is not the deploy's"));
    }
    let v = SwapView::parse(ix.data, keys.len())
        .and_then(|v| v.check_static().map(|()| v))
        .map_err(|e| refuse(format!("the swap program refuses its wire ({})", e.name())))?;
    if v.fee_present() {
        return Err(refuse("the swap takes a platform fee"));
    }
    if v.slack_budget_bps() > policy.max_slippage_bps {
        return Err(refuse(format!(
            "it allows {} bps of slippage, over the {} the signer allows",
            v.slack_budget_bps(),
            policy.max_slippage_bps
        )));
    }
    let (src_ix, dst_ix) = (v.first_src_ix(), v.last_dst_ix());
    if src_ix == dst_ix {
        return Err(refuse("the route ends where it starts"));
    }
    let key = |j: u8| keys.get(j as usize).copied();

    // Every claim: the two ends, the wallet's lamports, the middle mints.
    let mut spend: Option<(Option<[u8; 32]>, u64, u64)> = None;
    let mut receive: Option<(Option<[u8; 32]>, u64)> = None;
    let mut rent_allowance = 0u64;
    for c in v.claims() {
        if c.is_recipient() {
            return Err(refuse("the swap pays someone other than this wallet"));
        }
        let account = key(c.acct_ix).ok_or_else(|| refuse("a claim names no account"))?;
        // Whose account the claim is on: the wallet itself, or the wallet's
        // token account of the gate's mint.
        let side = |c: &dad_wire::wire::Claim| -> Result<Option<[u8; 32]>, VaultError> {
            if account == *payer {
                return Ok(None);
            }
            let Some((mint_ix, _)) = c.ata else {
                return Err(refuse(format!(
                    "the swap's end {} is not an account it proves is this wallet's",
                    b58(&account)
                )));
            };
            let mint = key(mint_ix).ok_or_else(|| refuse("a claim's mint names no account"))?;
            let owner = Address::from(*payer);
            let m = Address::from(mint);
            let own = [TOKEN, TOKEN_2022]
                .iter()
                .any(|tp| ata(&owner, tp, &m) == Some(account));
            if !own {
                return Err(refuse(format!(
                    "the swap's end {} is not this wallet's token account of {}",
                    b58(&account),
                    b58(&mint)
                )));
            }
            Ok(Some(mint))
        };
        if c.acct_ix == src_ix {
            if c.lo >= 0 {
                return Err(refuse("the swap's source spends nothing"));
            }
            let least = if c.hi < 0 { c.hi.unsigned_abs() } else { 0 };
            spend = Some((side(&c)?, least, c.lo.unsigned_abs()));
        } else if c.acct_ix == dst_ix {
            if c.lo <= 0 {
                return Err(refuse("the swap's destination has no floor"));
            }
            receive = Some((side(&c)?, c.lo as u64));
        } else if account == *payer {
            // The wallet's lamports when neither end is SOL: the rent the
            // venues may charge inside the CPI.
            if c.lo < 0 {
                rent_allowance = c.lo.unsigned_abs();
            }
        } else if c.lo < 0 {
            return Err(refuse(format!(
                "the swap lets {} go down besides its source",
                b58(&account)
            )));
        }
    }
    if rent_allowance > MAX_RENT_ALLOWANCE {
        return Err(refuse(format!(
            "the swap lets the venues take {rent_allowance} lamports of rent, over {MAX_RENT_ALLOWANCE}"
        )));
    }
    let (spend_mint, spend_min, spend_max) =
        spend.ok_or_else(|| refuse("the swap does not bound what it spends"))?;
    let (receive_mint, receive_at_least) =
        receive.ok_or_else(|| refuse("the swap does not bound what it pays"))?;

    let mut venues = Vec::new();
    for s in v.steps() {
        if let StepKind::Venue { .. } = s.kind {
            let program = s
                .program_meta()
                .and_then(|m| key(m.index()))
                .ok_or_else(|| refuse("a step names no program"))?;
            let venue = venues::of_program(&Address::from(program)).ok_or_else(|| {
                refuse(format!(
                    "a step calls {}, not a venue this signer knows",
                    b58(&program)
                ))
            })?;
            venues.push(venue.info().name.to_string());
        }
    }
    if venues.is_empty() {
        return Err(refuse("the swap calls no venue"));
    }

    Ok(Summary {
        version: Version::Legacy,
        wallet: b58(payer),
        spend_mint: spend_mint.as_ref().map(b58),
        spend_min,
        spend_max,
        receive_mint: receive_mint.as_ref().map(b58),
        receive_at_least,
        rent_allowance,
        venues,
        slippage_bps: v.slack_budget_bps(),
        priority_lamports: 0,
        creates: 0,
        blockhash: String::new(),
        perp: None,
    })
}

/// Check `wire` (see the module) and sign it with `key`: the signed
/// transaction, and what it does to the wallet.
pub fn sign_swap_with_summary(
    key: &SigningKey,
    wire: &[u8],
    policy: &Policy,
) -> Result<(Vec<u8>, Summary), VaultError> {
    let tx = Wire::parse(wire)?;
    let payer = key.verifying_key().to_bytes();
    let summary = judge(&payer, &tx, policy)?;
    Ok((tx.signed_by(key, wire), summary))
}

/// Check `wire` (see the module) and sign it with `key`: the signed transaction.
pub fn sign_swap(key: &SigningKey, wire: &[u8], policy: &Policy) -> Result<Vec<u8>, VaultError> {
    sign_swap_with_summary(key, wire, policy).map(|(signed, _)| signed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_u16_reads_one_to_three_bytes() {
        for (bytes, want) in [
            (&[0x00][..], 0),
            (&[0x7f][..], 127),
            (&[0x80, 0x01][..], 128),
            (&[0xff, 0xff, 0x03][..], 65535),
        ] {
            assert_eq!(Reader { bytes, at: 0 }.compact().unwrap(), want);
        }
        assert!(Reader {
            bytes: &[0xff, 0xff, 0x04],
            at: 0
        }
        .compact()
        .is_err());
        assert!(Reader {
            bytes: &[0x80, 0x80, 0x80],
            at: 0
        }
        .compact()
        .is_err());
    }

    #[test]
    fn truncated_and_padded_bytes_are_not_transactions() {
        assert!(matches!(
            Wire::parse(&[]),
            Err(VaultError::BadTransaction(_))
        ));
        assert!(matches!(
            Wire::parse(&[1, 0, 0]),
            Err(VaultError::BadTransaction(_))
        ));
        assert!(matches!(
            Wire::parse(&[V1_PREFIX, 1, 0, 0]),
            Err(VaultError::BadTransaction(_))
        ));
    }
}
