//! **The swap in front of a perp order**: the wallet's SOL or USDC into
//! exactly the collateral the order takes.
//!
//! `buildPerp` writes it as the venue's own instruction, without the `swap`
//! program around it: that program refuses a transaction in which another
//! instruction touches the wallet, and the order does. So no program measures
//! what the wallet pays, and the signer holds the venue's instruction to what
//! it says, read from its bytes:
//!
//! - it is one of the venues' exact-output swaps below, whole, with nothing
//!   after its params: it pays out the amount it names and takes no more than
//!   the most it names, or fails;
//! - it sets no price limit: with one, the concentrated pools' programs pay
//!   out what they can up to it and succeed, and the order would take the rest
//!   of its collateral from what the wallet held;
//! - the wallet signs it, pays from its own account of wSOL or USDC, and is
//!   paid into its own account of the collateral;
//! - it names no referral.
//!
//! The pool's accounts are the venue's, whose program checks them. Whether
//! the price is fair is the quote's: the review shows the most it pays.

use dad_token::address::{TOKEN_PROGRAM as TOKEN, WRAPPED_SOL_MINT as WSOL};
use dad_venue_meteora_damm_v2 as damm_v2;
use dad_venue_meteora_dlmm as dlmm;
use dad_venue_orca_whirlpool as whirlpool;
use dad_venue_raydium_clmm as clmm;
use dad_venue_raydium_cpmm as cpmm;
use dad_venue_raydium_v4 as raydium_v4;
use solana_address::Address;

use crate::sign::{b58, refuse, u64_at, Instruction, Wire};
use crate::venues::ata;
use crate::VaultError;

const USDC: Address = Address::from_str_const("EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v");
/// Two venues on Raydium CLMM's program, with its instructions.
const PANCAKESWAP: Address = Address::from_str_const("HpNfyc2Saw7RKkQd8nEL4khUcuPhQ7WwY1B2qjx8jxFq");
const BYREAL: Address = Address::from_str_const("REALQqNEomY6cQGZJUGwywTBD2UmDT32rZcNnfxQ5N2");

/// What a funding swap does to the wallet.
pub(crate) struct Funding {
    pub(crate) venue: &'static str,
    /// The mint it pays in: wSOL or USDC.
    pub(crate) pays: Address,
    /// The most it pays.
    pub(crate) most: u64,
    /// The wallet's account it is paid into, and exactly how much.
    pub(crate) into: [u8; 32],
    pub(crate) out: u64,
}

/// Where a venue's exact-output swap says it, by index and by offset.
struct Shape {
    venue: &'static str,
    wallet: usize,
    from: usize,
    into: usize,
    /// The account of a referral: the program itself when there is none.
    referral: Option<usize>,
    out: usize,
    most: usize,
}

/// The shape of `data` on `program`, when it is an exact-output swap this
/// signer reads.
fn shape(program: &Address, data: &[u8]) -> Option<Shape> {
    let is = |name: &[u8], len: usize| data.starts_with(name) && data.len() == len;
    let zero = |at: usize| data[at..].iter().all(|b| *b == 0);
    let s = |venue, [wallet, from, into]: [usize; 3], referral, [out, most]: [usize; 2]| {
        Some(Shape { venue, wallet, from, into, referral, out, most })
    };
    // A price limit makes an exact output partial: zero is none.
    let no_limit = || data[24..40].iter().all(|b| *b == 0);
    let concentrated = match *program {
        clmm::program::PROGRAM => Some("Raydium CLMM"),
        PANCAKESWAP => Some("PancakeSwap"),
        BYREAL => Some("Byreal"),
        _ => None,
    };
    if let Some(venue) = concentrated {
        // The last byte: whether the first amount is the input.
        return if is(&clmm::program::instruction::SWAP_V2, 41) && no_limit() && data[40] == 0 {
            s(venue, [0, 3, 4], None, [8, 16])
        } else {
            None
        };
    }
    match *program {
        whirlpool::program::PROGRAM => {
            use whirlpool::program::instruction::{SWAP, SWAP_V2};
            // Whether the first amount is the input, and whether token A is.
            // The second form ends with no accounts added.
            let (wallet, a, b) = if is(&SWAP, 42) {
                (1, 3, 5)
            } else if is(&SWAP_V2, 43) && data[42] == 0 {
                (3, 7, 9)
            } else {
                return None;
            };
            match (data[40], data[41]) {
                _ if !no_limit() => None,
                (0, 1) => s("Orca Whirlpool", [wallet, a, b], None, [8, 16]),
                (0, 0) => s("Orca Whirlpool", [wallet, b, a], None, [8, 16]),
                _ => None,
            }
        }
        dlmm::program::PROGRAM => {
            use dlmm::program::instruction::{SWAP_EXACT_OUT, SWAP_EXACT_OUT2};
            // The second form ends with no accounts added.
            if is(&SWAP_EXACT_OUT, 24) || (is(&SWAP_EXACT_OUT2, 28) && zero(24)) {
                s("Meteora DLMM", [10, 4, 5], Some(9), [16, 8])
            } else {
                None
            }
        }
        damm_v2::program::PROGRAM if is(&damm_v2::program::instruction::SWAP2, 25) && data[24] == 2 => {
            s("Meteora DAMM v2", [8, 2, 3], Some(11), [8, 16])
        }
        cpmm::program::PROGRAM if is(&cpmm::program::instruction::SWAP_BASE_OUTPUT, 24) => {
            s("Raydium CPMM", [0, 4, 5], None, [16, 8])
        }
        raydium_v4::program::PROGRAM if is(&[raydium_v4::program::instruction::SWAP_BASE_OUT_V2], 17) => {
            s("Raydium V4", [7, 5, 6], None, [9, 1])
        }
        _ => None,
    }
}

/// `ix` as a funding swap of `payer`'s. `None` where it is no exact-output
/// swap of a venue this signer reads.
pub(crate) fn read(payer: &[u8; 32], tx: &Wire<'_>, ix: &Instruction<'_>) -> Result<Option<Funding>, VaultError> {
    let Some(program) = tx.keys.get(ix.program).map(|k| Address::from(*k)) else {
        return Ok(None);
    };
    let Some(shape) = shape(&program, ix.data) else {
        return Ok(None);
    };
    let key = |j: usize| {
        tx.account(ix, j)
            .copied()
            .ok_or_else(|| refuse("its swap names an account from a lookup table, or too few"))
    };
    if key(shape.wallet)? != *payer {
        return Err(refuse("its swap is another wallet's"));
    }
    let from = key(shape.from)?;
    let wallet = Address::from(*payer);
    let pays = [WSOL, USDC]
        .into_iter()
        .find(|m| ata(&wallet, &TOKEN, m) == Some(from))
        .ok_or_else(|| refuse(format!("its swap pays from {}, not this wallet's account of SOL or USDC", b58(&from))))?;
    if let Some(j) = shape.referral {
        let k = key(j)?;
        if k != program.to_bytes() {
            return Err(refuse(format!("its swap names a referral, {}", b58(&k))));
        }
    }
    let amount = |at: usize| u64_at(ix.data, at).ok_or_else(|| refuse("its swap ends early"));
    Ok(Some(Funding {
        venue: shape.venue,
        pays,
        most: amount(shape.most)?,
        into: key(shape.into)?,
        out: amount(shape.out)?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::unsigned_v0_wire;
    use dad_tx::{AccountMeta, Instruction};

    const WALLET: Address = Address::new_from_array([1; 32]);
    const OUT: u64 = 20_000_000;
    const MOST: u64 = 327_000_000;

    fn key(n: u8) -> Address {
        Address::new_from_array([n; 32])
    }

    fn own(mint: &Address) -> Address {
        Address::from(ata(&WALLET, &TOKEN, mint).unwrap())
    }

    /// SOL into exactly `OUT` of USDC on every venue read here, as the
    /// venue's own module writes it, and where it names the wallet, the
    /// account it pays from, the one it pays into, and a referral.
    fn swaps() -> Vec<(&'static str, Instruction, [usize; 3], Option<usize>)> {
        let (from, into) = (own(&WSOL), own(&USDC));
        let clmm_on = |program| {
            let accounts = clmm::trade::Accounts {
                trader: WALLET,
                amm_config: key(20),
                pool: key(21),
                source: from,
                destination: into,
                input_vault: key(22),
                output_vault: key(23),
                observation: key(24),
                input_mint: WSOL,
                output_mint: USDC,
                arrays: vec![key(25)],
                extension: key(26),
            };
            clmm::trade::swap_v2(program, &accounts, clmm::trade::Amounts::ExactOut { amount_out: OUT, max_in: MOST })
        };
        // Token A is the lower mint: SOL is A of SOL-USDC, B of a pool turned.
        let pool = |a_to_b: bool| {
            let ((mint_a, a), (mint_b, b)) =
                if a_to_b { ((WSOL, from), (USDC, into)) } else { ((USDC, into), (WSOL, from)) };
            whirlpool::trade::Accounts {
                trader: WALLET,
                pool: key(20),
                token_program_a: TOKEN,
                token_program_b: TOKEN,
                mint_a,
                mint_b,
                owner_account_a: a,
                vault_a: key(21),
                owner_account_b: b,
                vault_b: key(22),
                arrays: [key(23), key(24), key(25)],
                oracle: key(26),
                oracle_written: false,
            }
        };
        let orca = whirlpool::trade::Amounts::ExactOut { amount_out: OUT, max_in: MOST };
        let bins = dlmm::trade::Accounts {
            trader: WALLET,
            pair: key(20),
            extension: None,
            reserve_x: key(21),
            reserve_y: key(22),
            user_in: from,
            user_out: into,
            mint_x: WSOL,
            mint_y: USDC,
            oracle: key(23),
            token_program_x: TOKEN,
            token_program_y: TOKEN,
            arrays: &[key(24)],
        };
        let bin_out = dlmm::trade::Amounts::ExactOut { amount_out: OUT, max_in: MOST };
        let damm = damm_v2::trade::Accounts {
            pool: key(20),
            trader: WALLET,
            input_token_account: from,
            output_token_account: into,
            token_a_vault: key(21),
            token_b_vault: key(22),
            token_a_mint: WSOL,
            token_b_mint: USDC,
            token_a_program: TOKEN,
            token_b_program: TOKEN,
        };
        let side = |token_account, vault, mint| cpmm::trade::Side { token_account, vault, token_program: TOKEN, mint };
        let cp = cpmm::trade::Accounts {
            trader: WALLET,
            amm_config: key(20),
            pool: key(21),
            input: side(from, key(22), WSOL),
            output: side(into, key(23), USDC),
            observation: key(24),
        };
        let v4 = raydium_v4::trade::Accounts {
            pool: key(20),
            authority: key(21),
            coin_vault: key(22),
            pc_vault: key(23),
            source: from,
            destination: into,
            trader: WALLET,
        };
        vec![
            ("Raydium CLMM", clmm_on(clmm::program::PROGRAM), [0, 3, 4], None),
            ("PancakeSwap", clmm_on(PANCAKESWAP), [0, 3, 4], None),
            ("Byreal", clmm_on(BYREAL), [0, 3, 4], None),
            ("Orca Whirlpool", whirlpool::trade::swap(&pool(true), orca, true), [1, 3, 5], None),
            ("Orca Whirlpool", whirlpool::trade::swap(&pool(false), orca, false), [1, 5, 3], None),
            ("Orca Whirlpool", whirlpool::trade::swap_v2(&pool(true), orca, true), [3, 7, 9], None),
            ("Meteora DLMM", dlmm::trade::swap(&bins, bin_out, dlmm::trade::Form::One), [10, 4, 5], Some(9)),
            ("Meteora DLMM", dlmm::trade::swap(&bins, bin_out, dlmm::trade::Form::Two), [10, 4, 5], Some(9)),
            (
                "Meteora DAMM v2",
                damm_v2::trade::swap2(&damm, damm_v2::trade::Amounts::ExactOut { amount_out: OUT, max_in: MOST }),
                [8, 2, 3],
                Some(11),
            ),
            (
                "Raydium CPMM",
                cpmm::trade::swap(&cp, cpmm::trade::Amounts::ExactOut { amount_out: OUT, max_in: MOST }),
                [0, 4, 5],
                None,
            ),
            (
                "Raydium V4",
                raydium_v4::trade::swap_v2(&v4, raydium_v4::trade::Amounts::ExactOut { amount_out: OUT, max_in: MOST }),
                [7, 5, 6],
                None,
            ),
        ]
    }

    fn read_one(ix: &Instruction) -> Result<Option<Funding>, VaultError> {
        let wire = unsigned_v0_wire(&WALLET, std::slice::from_ref(ix), [7; 32]).unwrap();
        let tx = Wire::parse(&wire).unwrap();
        read(&WALLET.to_bytes(), &tx, &tx.instructions[0])
    }

    #[test]
    fn every_venues_swap_is_read_as_its_module_writes_it() {
        for (venue, ix, ..) in swaps() {
            let f = read_one(&ix).unwrap().unwrap_or_else(|| panic!("{venue}: not read"));
            assert_eq!((f.venue, f.pays, f.most, f.out), (venue, WSOL, MOST, OUT));
            assert_eq!(f.into, own(&USDC).to_bytes(), "{venue}");
        }
    }

    #[test]
    fn a_swap_names_the_wallet_its_accounts_and_nobody_else() {
        let stranger = AccountMeta::new(key(99), false);
        for (venue, ix, [wallet, from, into], referral) in swaps() {
            let with = |j: usize| {
                let mut ix = ix.clone();
                ix.accounts[j] = stranger.clone();
                read_one(&ix)
            };
            for j in [Some(wallet), Some(from), referral].into_iter().flatten() {
                assert!(matches!(with(j), Err(VaultError::Refused(_))), "{venue}: account {j}");
            }
            // Where it is paid into is the order's to match.
            assert_eq!(with(into).unwrap().unwrap().into, key(99).to_bytes(), "{venue}");
        }
    }

    #[test]
    fn a_swap_with_a_price_limit_is_not_one() {
        let mut limited = 0;
        for (venue, ix, ..) in swaps() {
            if !["Raydium CLMM", "PancakeSwap", "Byreal", "Orca Whirlpool"].contains(&venue) {
                continue;
            }
            // Any byte of it, the lowest and the highest too.
            for at in 24..40 {
                let mut ix = ix.clone();
                ix.data[at] = 1;
                assert!(read_one(&ix).unwrap().is_none(), "{venue}: a limit at byte {at}");
            }
            limited += 1;
        }
        assert_eq!(limited, 6);
    }

    #[test]
    fn a_swap_that_pins_its_input_or_says_more_is_not_one() {
        for (venue, ix, ..) in swaps() {
            let mut longer = ix.clone();
            longer.data.push(0);
            assert!(read_one(&longer).unwrap().is_none(), "{venue}: a byte more");
            let mut other = ix.clone();
            other.data[0] ^= 1;
            assert!(read_one(&other).unwrap().is_none(), "{venue}: another instruction");
        }
        let exact_in = clmm::trade::Amounts::ExactIn { amount_in: MOST, min_out: OUT };
        let mut ix = swaps().remove(0).1;
        ix.data = exact_in.data();
        assert!(read_one(&ix).unwrap().is_none());
    }
}
