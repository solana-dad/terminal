//! **The desktop's signing device.**
//!
//! A wallet is an ed25519 keypair that lives in one file ([`store`]),
//! encrypted with a key derived from the trader's password (Argon2id, then
//! XChaCha20-Poly1305). Unlocked, the keys sit in the memory of one thread,
//! the [`device`], and nowhere else: the app asks for a signature and gets
//! signed bytes back, never a key. Nothing here talks to the network, and
//! solana.dad never receives a key; the transactions the engine builds come
//! here unsigned.
//!
//! The signer ([`sign`]) signs swaps and nothing else: one instruction of the
//! `swap` program whose claims spend from and pay to the wallet's own
//! accounts, without a fee or another recipient, and around it only the
//! plumbing `buildSwap` puts there (the compute budget, the wallet's token
//! accounts and accumulators, the wrap of its SOL, the closes into it), under
//! a cap on the priority fee and on the slippage. Anything else (a transfer
//! out, an approval, another program, a venue called directly) is refused in
//! words. What a swap does to the wallet it reads back from the claims
//! ([`sign::inspect`]), and the device shows that to the trader before it
//! signs, as a hardware wallet shows a transaction on its own screen.
//!
//! Besides swaps, it signs the perp orders `buildPerp` makes on Jupiter Perps
//! and GMTrade ([`perp`]): one venue instruction whose owner and receivers
//! are the wallet, read from its bytes, behind at most one swap that buys
//! exactly its collateral ([`fund`]).
//!
//! On a call of its own ([`Device::sign_send`]), and never unasked, it signs what
//! leaves the wallet for good ([`send`]): SOL or one token sent to one
//! recipient, whose account the transaction proves it is, or one token
//! burned. The trader reads the amount and the recipient on the device's
//! screen first, every time.
//!
//! Moved here from `app/vault` (the Tauri desktop and the extension, which
//! left solana.dad in October 2026) without its WebAssembly build.

pub mod device;
pub mod error;
mod fund;
pub mod keys;
pub mod markets;
pub mod perp;
pub mod send;
pub mod sign;
pub mod store;
pub mod venues;

#[cfg(test)]
mod testing;

pub use device::{Device, Review, Secret, Settings, Signed, View};
pub use error::VaultError;
pub use perp::{PerpAction, PerpMarket, PerpOrder, PerpSide, PerpVenue};
pub use send::{Outflow, Outgoing};
pub use sign::{Policy, Summary};
pub use store::{blank_beside, read_private, write_private, File, Kdf, Medium, Memory, Vault, WalletInfo};
