//! **The wallet file.**
//!
//! One JSON file, readable by anyone who can read it and useless without the
//! password:
//!
//! ```json
//! {"format":"dad-vault","version":1,
//!  "kdf":{"name":"argon2id","memKib":65536,"iterations":3,"parallelism":1,"salt":"…"},
//!  "nonce":"…","data":"…"}
//! ```
//!
//! `data` is XChaCha20-Poly1305 over the wallets (labels, base58 keypairs,
//! creation times), under a key Argon2id derives from the password and the
//! salt. The header is the AEAD's associated data, so a file whose parameters
//! were edited does not open. Every change re-encrypts the whole list under a
//! fresh nonce and replaces the file in one rename; on Unix it is created
//! `0600`.
//!
//! Unlocked, the derived key and the keys stay in memory ([`Vault`]) until
//! [`Vault::lock`] or the process ends; both are zeroed when dropped.
//!
//! Where the file lives is a [`Medium`]: a path on the desktop ([`File`]),
//! the extension's storage in the browser ([`Memory`], which the extension's
//! service worker writes to `chrome.storage.local` after every change). The
//! format and the rules are the same bytes on both.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use argon2::{Algorithm, Argon2, Params, Version};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::keys;
use crate::sign::{self, Policy};
use crate::VaultError;

const FORMAT: &str = "dad-vault";
const VERSION: u32 = 1;
pub const MAX_WALLETS: usize = 256;
const MIN_PASSWORD: usize = 8;
const MAX_LABEL: usize = 40;

/// Argon2id's cost. [`Kdf::DEFAULT`] is 64 MiB and three passes: a few hundred
/// milliseconds on a laptop, once per unlock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Kdf {
    pub mem_kib: u32,
    pub iterations: u32,
    pub parallelism: u32,
}

impl Kdf {
    pub const DEFAULT: Kdf = Kdf {
        mem_kib: 64 * 1024,
        iterations: 3,
        parallelism: 1,
    };
    /// The floor a file may ask for: a file edited down to a cheap KDF is refused.
    const FLOOR: Kdf = Kdf {
        mem_kib: 8 * 1024,
        iterations: 1,
        parallelism: 1,
    };
}

/// A wallet as the window sees it: never a key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WalletInfo {
    pub address: String,
    pub label: String,
    /// Unix milliseconds.
    pub created: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct VaultFile {
    format: String,
    version: u32,
    kdf: FileKdf,
    nonce: String,
    data: String,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FileKdf {
    name: String,
    mem_kib: u32,
    iterations: u32,
    parallelism: u32,
    salt: String,
}

impl FileKdf {
    /// The associated data: every field of the header that decides how the key is made.
    fn aad(&self) -> Vec<u8> {
        format!(
            "{FORMAT}/{VERSION}/{}/{}/{}/{}/{}",
            self.name, self.mem_kib, self.iterations, self.parallelism, self.salt
        )
        .into_bytes()
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plain {
    wallets: Vec<PlainWallet>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlainWallet {
    label: String,
    secret: Zeroizing<String>,
    created: u64,
}

struct Held {
    address: String,
    label: String,
    created: u64,
    key: SigningKey,
}

impl Held {
    fn info(&self) -> WalletInfo {
        WalletInfo {
            address: self.address.clone(),
            label: self.label.clone(),
            created: self.created,
        }
    }
}

struct Open {
    key: Zeroizing<[u8; 32]>,
    kdf: Kdf,
    salt: [u8; 16],
    wallets: Vec<Held>,
}

/// Where the wallet file is kept: its text in, its text out.
pub trait Medium {
    fn exists(&self) -> bool;
    fn read(&self) -> Result<String, VaultError>;
    /// Replace the file with `bytes`, whole or not at all.
    fn write(&self, bytes: &[u8]) -> Result<(), VaultError>;
}

/// The file at a path, written through a temp file and one rename.
pub struct File(PathBuf);

impl Medium for File {
    fn exists(&self) -> bool {
        self.0.is_file()
    }

    fn read(&self) -> Result<String, VaultError> {
        fs::read_to_string(&self.0).map_err(|e| VaultError::Corrupt(e.to_string()))
    }

    fn write(&self, bytes: &[u8]) -> Result<(), VaultError> {
        write_private(&self.0, bytes).map_err(|e| VaultError::Io(e.to_string()))
    }
}

/// The file's text in memory: the extension's, which reads it from the
/// browser's storage before [`Vault::unlock`] and writes [`Memory::text`]
/// back after every change.
#[derive(Default)]
pub struct Memory(std::cell::RefCell<Option<String>>);

impl Memory {
    pub fn new(text: Option<String>) -> Memory {
        Memory(std::cell::RefCell::new(text))
    }

    /// The file as it stands, to store.
    pub fn text(&self) -> Option<String> {
        self.0.borrow().clone()
    }
}

impl Medium for Memory {
    fn exists(&self) -> bool {
        self.0.borrow().is_some()
    }

    fn read(&self) -> Result<String, VaultError> {
        self.0.borrow().clone().ok_or(VaultError::NoVault)
    }

    fn write(&self, bytes: &[u8]) -> Result<(), VaultError> {
        let text = String::from_utf8(bytes.to_vec()).map_err(|e| VaultError::Io(e.to_string()))?;
        *self.0.borrow_mut() = Some(text);
        Ok(())
    }
}

/// The wallet file, locked or unlocked.
pub struct Vault<M: Medium = File> {
    medium: M,
    open: Option<Open>,
}

fn now_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn random<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    getrandom::getrandom(&mut out).expect("the operating system has no randomness");
    out
}

fn derive(password: &str, salt: &[u8], kdf: Kdf) -> Result<Zeroizing<[u8; 32]>, VaultError> {
    let params = Params::new(kdf.mem_kib, kdf.iterations, kdf.parallelism, Some(32))
        .map_err(|e| VaultError::Corrupt(format!("bad key parameters ({e})")))?;
    let mut out = Zeroizing::new([0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, out.as_mut())
        .map_err(|e| VaultError::Corrupt(format!("key derivation failed ({e})")))?;
    Ok(out)
}

fn clean_label(label: &str, fallback: impl FnOnce() -> String) -> String {
    let trimmed: String = label
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_LABEL)
        .collect();
    if trimmed.is_empty() {
        fallback()
    } else {
        trimmed
    }
}

impl Vault<File> {
    /// The file at `path`, locked. Nothing is read until [`Vault::unlock`].
    pub fn at(path: impl Into<PathBuf>) -> Vault<File> {
        Vault {
            medium: File(path.into()),
            open: None,
        }
    }

    pub fn path(&self) -> &Path {
        &self.medium.0
    }
}

impl<M: Medium> Vault<M> {
    /// The file on `medium`, locked.
    pub fn on(medium: M) -> Vault<M> {
        Vault { medium, open: None }
    }

    pub fn medium(&self) -> &M {
        &self.medium
    }

    pub fn exists(&self) -> bool {
        self.medium.exists()
    }

    pub fn is_unlocked(&self) -> bool {
        self.open.is_some()
    }

    /// A new, empty wallet file under `password`, left unlocked.
    pub fn create(&mut self, password: &str, kdf: Kdf) -> Result<(), VaultError> {
        if self.exists() {
            return Err(VaultError::AlreadyExists);
        }
        if password.chars().count() < MIN_PASSWORD {
            return Err(VaultError::WeakPassword);
        }
        let salt = random::<16>();
        let key = derive(password, &salt, kdf)?;
        self.open = Some(Open {
            key,
            kdf,
            salt,
            wallets: Vec::new(),
        });
        self.persist()
    }

    pub fn unlock(&mut self, password: &str) -> Result<(), VaultError> {
        self.open_with(|salt, kdf| derive(password, salt, kdf))
    }

    /// Unlock with the key [`Vault::unlock`] derived before, without the
    /// password and without Argon2: the extension keeps it in the browser's
    /// session storage (memory only, extension pages only) so a service
    /// worker the browser stopped wakes up unlocked. A key that does not open
    /// the file is `WrongPassword`.
    pub fn unlock_with_key(&mut self, key: &[u8; 32]) -> Result<(), VaultError> {
        self.open_with(|_, _| Ok(Zeroizing::new(*key)))
    }

    /// The key the file is open with, for [`Vault::unlock_with_key`].
    pub fn session_key(&self) -> Result<Zeroizing<[u8; 32]>, VaultError> {
        Ok(self.opened()?.key.clone())
    }

    fn open_with(
        &mut self,
        derive_key: impl FnOnce(&[u8; 16], Kdf) -> Result<Zeroizing<[u8; 32]>, VaultError>,
    ) -> Result<(), VaultError> {
        if !self.exists() {
            return Err(VaultError::NoVault);
        }
        let text = self.medium.read()?;
        let file: VaultFile = serde_json::from_str(&text)
            .map_err(|_| VaultError::Corrupt("not a wallet file".into()))?;
        if file.format != FORMAT || file.version != VERSION || file.kdf.name != "argon2id" {
            return Err(VaultError::Corrupt(format!(
                "format {} v{} is not this build's",
                file.format, file.version
            )));
        }
        let kdf = Kdf {
            mem_kib: file.kdf.mem_kib,
            iterations: file.kdf.iterations,
            parallelism: file.kdf.parallelism,
        };
        if kdf.mem_kib < Kdf::FLOOR.mem_kib
            || kdf.iterations < Kdf::FLOOR.iterations
            || kdf.parallelism == 0
        {
            return Err(VaultError::Corrupt(
                "its key parameters are below this build's floor".into(),
            ));
        }
        let salt: [u8; 16] = B64
            .decode(&file.kdf.salt)
            .ok()
            .and_then(|s| s.try_into().ok())
            .ok_or_else(|| VaultError::Corrupt("bad salt".into()))?;
        let nonce: [u8; 24] = B64
            .decode(&file.nonce)
            .ok()
            .and_then(|n| n.try_into().ok())
            .ok_or_else(|| VaultError::Corrupt("bad nonce".into()))?;
        let data = B64
            .decode(&file.data)
            .map_err(|_| VaultError::Corrupt("bad data".into()))?;
        let key = derive_key(&salt, kdf)?;
        let plain = Zeroizing::new(
            XChaCha20Poly1305::new(key.as_ref().into())
                .decrypt(
                    XNonce::from_slice(&nonce),
                    Payload {
                        msg: &data,
                        aad: &file.kdf.aad(),
                    },
                )
                .map_err(|_| VaultError::WrongPassword)?,
        );
        let list: Plain = serde_json::from_slice(&plain)
            .map_err(|_| VaultError::Corrupt("the wallet list does not parse".into()))?;
        let mut wallets = Vec::with_capacity(list.wallets.len());
        for w in list.wallets {
            let key = keys::parse_secret(&w.secret)
                .map_err(|_| VaultError::Corrupt("a stored key does not parse".into()))?;
            wallets.push(Held {
                address: keys::address(&key),
                label: w.label,
                created: w.created,
                key,
            });
        }
        self.open = Some(Open {
            key,
            kdf,
            salt,
            wallets,
        });
        Ok(())
    }

    /// Forget the keys and the derived key. The file stays.
    pub fn lock(&mut self) {
        self.open = None;
    }

    fn opened(&self) -> Result<&Open, VaultError> {
        self.open.as_ref().ok_or(VaultError::Locked)
    }

    fn opened_mut(&mut self) -> Result<&mut Open, VaultError> {
        self.open.as_mut().ok_or(VaultError::Locked)
    }

    /// `password` is the one the file is locked with, compared in constant time.
    pub fn check_password(&self, password: &str) -> Result<(), VaultError> {
        let open = self.opened()?;
        let key = derive(password, &open.salt, open.kdf)?;
        if bool::from(key.as_ref().ct_eq(open.key.as_ref())) {
            Ok(())
        } else {
            Err(VaultError::WrongPassword)
        }
    }

    pub fn wallets(&self) -> Result<Vec<WalletInfo>, VaultError> {
        Ok(self.opened()?.wallets.iter().map(Held::info).collect())
    }

    fn add(&mut self, label: &str, key: SigningKey) -> Result<WalletInfo, VaultError> {
        let open = self.opened_mut()?;
        if open.wallets.len() >= MAX_WALLETS {
            return Err(VaultError::TooMany);
        }
        let address = keys::address(&key);
        if open.wallets.iter().any(|w| w.address == address) {
            return Err(VaultError::Duplicate(address));
        }
        let n = open.wallets.len() + 1;
        let held = Held {
            address,
            label: clean_label(label, || format!("Wallet {n}")),
            created: now_ms(),
            key,
        };
        let info = held.info();
        open.wallets.push(held);
        if let Err(e) = self.persist() {
            self.opened_mut()?.wallets.pop();
            return Err(e);
        }
        Ok(info)
    }

    /// A new keypair, stored. Its only copy is this file: [`Vault::export`] is the backup.
    pub fn generate(&mut self, label: &str) -> Result<WalletInfo, VaultError> {
        self.add(label, keys::generate())
    }

    /// A key exported from another wallet (see [`keys::parse_secret`]).
    pub fn import(&mut self, label: &str, secret: &str) -> Result<WalletInfo, VaultError> {
        self.opened()?;
        self.add(label, keys::parse_secret(secret)?)
    }

    pub fn rename(&mut self, address: &str, label: &str) -> Result<WalletInfo, VaultError> {
        let open = self.opened_mut()?;
        let held = open
            .wallets
            .iter_mut()
            .find(|w| w.address == address)
            .ok_or_else(|| VaultError::NotFound(address.to_string()))?;
        let before = std::mem::take(&mut held.label);
        held.label = clean_label(label, || before.clone());
        let info = held.info();
        if let Err(e) = self.persist() {
            if let Some(w) = self
                .opened_mut()?
                .wallets
                .iter_mut()
                .find(|w| w.address == address)
            {
                w.label = before;
            }
            return Err(e);
        }
        Ok(info)
    }

    /// Delete a wallet's key from the file. Asks for the password: without a
    /// backup the key is gone.
    pub fn remove(&mut self, address: &str, password: &str) -> Result<(), VaultError> {
        self.check_password(password)?;
        let open = self.opened_mut()?;
        let at = open
            .wallets
            .iter()
            .position(|w| w.address == address)
            .ok_or_else(|| VaultError::NotFound(address.to_string()))?;
        let held = open.wallets.remove(at);
        if let Err(e) = self.persist() {
            self.opened_mut()?.wallets.insert(at, held);
            return Err(e);
        }
        Ok(())
    }

    /// The wallet's private key in base58, for a backup or another wallet. Asks for the password.
    pub fn export(&self, address: &str, password: &str) -> Result<Zeroizing<String>, VaultError> {
        self.check_password(password)?;
        let held = self.find(address)?;
        Ok(keys::export(&held.key))
    }

    pub fn change_password(&mut self, old: &str, new: &str) -> Result<(), VaultError> {
        self.check_password(old)?;
        if new.chars().count() < MIN_PASSWORD {
            return Err(VaultError::WeakPassword);
        }
        let kdf = self.opened()?.kdf;
        let salt = random::<16>();
        let key = derive(new, &salt, kdf)?;
        let open = self.opened_mut()?;
        let previous = (
            std::mem::replace(&mut open.key, key),
            std::mem::replace(&mut open.salt, salt),
        );
        if let Err(e) = self.persist() {
            let open = self.opened_mut()?;
            open.key = previous.0;
            open.salt = previous.1;
            return Err(e);
        }
        Ok(())
    }

    fn find(&self, address: &str) -> Result<&Held, VaultError> {
        self.opened()?
            .wallets
            .iter()
            .find(|w| w.address == address)
            .ok_or_else(|| VaultError::NotFound(address.to_string()))
    }

    /// Sign a swap `address` pays for, if [`sign::check`] finds it is one.
    /// `wire` is the unsigned transaction; the signed one comes back.
    pub fn sign_swap(
        &self,
        address: &str,
        wire: &[u8],
        policy: &Policy,
    ) -> Result<Vec<u8>, VaultError> {
        sign::sign_swap(&self.find(address)?.key, wire, policy)
    }

    /// [`Vault::sign_swap`], with what the swap does to the wallet.
    pub fn sign_swap_with_summary(
        &self,
        address: &str,
        wire: &[u8],
        policy: &Policy,
    ) -> Result<(Vec<u8>, sign::Summary), VaultError> {
        sign::sign_swap_with_summary(&self.find(address)?.key, wire, policy)
    }

    /// Sign a send or a burn `address` pays for, if [`crate::send::inspect`]
    /// finds it is one.
    pub fn sign_send(
        &self,
        address: &str,
        wire: &[u8],
        policy: &Policy,
    ) -> Result<Vec<u8>, VaultError> {
        crate::send::sign(&self.find(address)?.key, wire, policy).map(|(signed, _)| signed)
    }

    fn persist(&self) -> Result<(), VaultError> {
        let open = self.opened()?;
        let plain = Plain {
            wallets: open
                .wallets
                .iter()
                .map(|w| PlainWallet {
                    label: w.label.clone(),
                    secret: keys::export(&w.key),
                    created: w.created,
                })
                .collect(),
        };
        let bytes =
            Zeroizing::new(serde_json::to_vec(&plain).map_err(|e| VaultError::Io(e.to_string()))?);
        let kdf = FileKdf {
            name: "argon2id".into(),
            mem_kib: open.kdf.mem_kib,
            iterations: open.kdf.iterations,
            parallelism: open.kdf.parallelism,
            salt: B64.encode(open.salt),
        };
        let nonce = random::<24>();
        let data = XChaCha20Poly1305::new(open.key.as_ref().into())
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &bytes,
                    aad: &kdf.aad(),
                },
            )
            .map_err(|_| VaultError::Io("encryption failed".into()))?;
        let file = VaultFile {
            format: FORMAT.into(),
            version: VERSION,
            kdf,
            nonce: B64.encode(nonce),
            data: B64.encode(data),
        };
        let json = serde_json::to_vec_pretty(&file).map_err(|e| VaultError::Io(e.to_string()))?;
        self.medium.write(&json)
    }
}

/// Write `bytes` to `path` through a sibling temp file and one rename, so a
/// crash leaves the old file or the new one, never half of either; on Unix
/// the file is `0600`, its owner's alone. The app's settings, which hold the
/// solana.dad key, are written the same way.
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut f = options.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    // Last, so that a write that fails leaves the file where it is.
    let mut unread = UNREAD.lock().unwrap_or_else(|e| e.into_inner());
    if unread.contains(path) {
        keep_beside(path)?;
        unread.remove(path);
    }
    fs::rename(&tmp, path)
}

/// The files that were there and did not read: [`write_private`] moves each
/// beside it before it writes in its place.
static UNREAD: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// **What `path` holds**, a file [`write_private`] keeps, or the defaults.
/// One that is there and does not read (another version's, a disk that
/// failed for a moment) stays where it is, and the first write in its place
/// moves it to `<name>.unread` first: a setting that did not read is not a
/// setting lost, and one that reads at the next start is read.
pub fn read_private<T: serde::de::DeserializeOwned + Default>(path: &Path) -> T {
    let read = match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).ok(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return T::default(),
        Err(_) => None,
    };
    read.unwrap_or_else(|| {
        UNREAD.lock().unwrap_or_else(|e| e.into_inner()).insert(path.to_path_buf());
        T::default()
    })
}

/// The file at `path` moved to `<name>.unread`, or to the first of
/// `<name>.unread2`, `<name>.unread3`… that names none.
fn keep_beside(path: &Path) -> std::io::Result<()> {
    let aside = (1..)
        .map(|n| path.with_extension(if n == 1 { "unread".into() } else { format!("unread{n}") }))
        .find(|aside| !aside.exists())
        .expect("a name of no file");
    match fs::rename(path, aside) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// **A secret taken out of the file at `path` goes from the copies kept
/// beside it too** (`<name>.unread`, `<name>.unread2`…): what each says
/// under one of `names`, and `value` wherever it stands. They are read as
/// text, for a copy is one that did not read; the rest of it stays.
pub fn blank_beside(path: &Path, names: &[&str], value: &str) -> std::io::Result<()> {
    let (Some(dir), Some(stem)) = (path.parent(), path.file_stem()) else { return Ok(()) };
    let copy = format!("{}.unread", stem.to_string_lossy());
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let number = name.to_str().and_then(|n| n.strip_prefix(&copy));
        if !number.is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit())) {
            continue;
        }
        let kept = fs::read(entry.path())?;
        let blank = blanked(&kept, names, value);
        if blank != kept {
            write_private(&entry.path(), &blank)?;
        }
    }
    Ok(())
}

/// `text` with nothing between the quotes that follow each of `names`, cut
/// short or not, and without `value`.
fn blanked(text: &[u8], names: &[&str], value: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut at = 0;
    while at < text.len() {
        let rest = &text[at..];
        if value.len() >= SECRET && rest.starts_with(value.as_bytes()) {
            at += value.len();
        } else if let Some(opens) = names.iter().find_map(|name| value_of(rest, name)) {
            out.extend_from_slice(&rest[..opens]);
            at += opens;
            while at < text.len() && text[at] != b'"' {
                at += if text[at] == b'\\' { 2 } else { 1 };
            }
            // The quote that closes it, which opens no name.
            out.extend(text.get(at));
            at += 1;
        } else {
            out.push(text[at]);
            at += 1;
        }
    }
    out
}

/// The least a secret is long: a shorter one is not looked for in a text,
/// where it would be found in other words.
const SECRET: usize = 8;

/// Where the text value of `name` starts, past its quote, in a `text` that
/// starts with `"name":`.
fn value_of(text: &[u8], name: &str) -> Option<usize> {
    let past = |at: usize| at + text[at..].iter().take_while(|b| b.is_ascii_whitespace()).count();
    let named = text.strip_prefix(b"\"")?.strip_prefix(name.as_bytes())?;
    let colon = past(text.len() - named.strip_prefix(b"\"")?.len());
    let opens = past((text.get(colon) == Some(&b':')).then_some(colon + 1)?);
    (text.get(opens) == Some(&b'"')).then_some(opens + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Red (the defaults, and the next save over the file): one field of
    /// another version, and everything kept was gone. A second one does not
    /// take the first one's place, and one not written over is where it was.
    #[test]
    fn a_file_that_does_not_read_is_kept_beside() {
        let path = temp_path("unread");
        let none = Vec::<u8>::new();
        assert_eq!(read_private::<Vec<u8>>(&path), none);
        write_private(&path, b"[1,2]").unwrap();
        assert_eq!(read_private::<Vec<u8>>(&path), [1, 2]);
        write_private(&path, b"[3]").unwrap();
        assert!(!path.with_extension("unread").exists(), "it read");
        for (file, aside) in [("{\"key\":\"k\"}", "unread"), ("not json", "unread2")] {
            write_private(&path, file.as_bytes()).unwrap();
            assert_eq!(read_private::<Vec<u8>>(&path), none);
            assert_eq!(fs::read(&path).unwrap(), file.as_bytes(), "till a write");
            write_private(&path, b"[]").unwrap();
            assert_eq!(fs::read(path.with_extension(aside)).unwrap(), file.as_bytes());
            assert_eq!(fs::read(&path).unwrap(), b"[]");
        }
        assert_eq!(fs::read(path.with_extension("unread")).unwrap(), b"{\"key\":\"k\"}");
        // A write that fails (a folder where it writes first) moves nothing.
        write_private(&path, b"not json").unwrap();
        assert_eq!(read_private::<Vec<u8>>(&path), none);
        fs::create_dir(path.with_extension("tmp")).unwrap();
        assert!(write_private(&path, b"[]").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"not json");
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_secret_taken_out_goes_from_the_copies_beside() {
        let path = temp_path("blank");
        let dir = path.parent().unwrap().to_path_buf();
        fs::create_dir_all(&dir).unwrap();
        let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
        let cases = [
            // Another version's, with another key; the escaped quote is of it.
            (
                "unread",
                r#"{"dad": {"key" : "k\"0ld", "rpc": "https://n/x"}, "tabs": ["key", "a"], "zoom": "big"}"#,
                r#"{"dad": {"key" : "", "rpc": "https://n/x"}, "tabs": ["key", "a"], "zoom": "big"}"#,
            ),
            // The key in an address, and in a file cut short.
            ("unread2", r#"{"rpc":"https://n/dad_0123456","key":"dad_01"#, r#"{"rpc":"https://n/","key":""#),
            ("unread13", "no key here", "no key here"),
        ];
        for (aside, text, _) in cases {
            fs::write(dir.join(format!("{stem}.{aside}")), text).unwrap();
        }
        let others = [format!("{stem}.unread.txt"), format!("{stem}2.unread"), format!("{stem}.json")];
        for other in &others {
            fs::write(dir.join(other), r#"{"key":"dad_0123456"}"#).unwrap();
        }
        blank_beside(&path, &["key"], "dad_0123456").unwrap();
        for (aside, _, blank) in cases {
            assert_eq!(fs::read_to_string(dir.join(format!("{stem}.{aside}"))).unwrap(), blank, "{aside}");
        }
        for other in &others {
            assert_eq!(fs::read_to_string(dir.join(other)).unwrap(), r#"{"key":"dad_0123456"}"#, "{other}");
        }
        let _ = fs::remove_dir_all(dir);
    }

    /// Cheap enough for tests, at the floor unlock accepts.
    const TEST_KDF: Kdf = Kdf::FLOOR;

    fn temp_path(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("dad-vault-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("vault.json")
    }

    #[test]
    fn create_add_lock_unlock_round_trip() {
        let path = temp_path("round");
        let mut v = Vault::at(&path);
        assert!(!v.exists());
        assert_eq!(v.unlock("whatever1").err(), Some(VaultError::NoVault));
        v.create("correct horse", TEST_KDF).unwrap();
        let a = v.generate("  Main ").unwrap();
        assert_eq!(a.label, "Main");
        let imported = keys::generate();
        let b = v.import("", &keys::export(&imported)).unwrap();
        assert_eq!(b.label, "Wallet 2");
        assert_eq!(b.address, keys::address(&imported));
        assert_eq!(
            v.import("dup", &keys::export(&imported)).err(),
            Some(VaultError::Duplicate(b.address.clone()))
        );

        v.lock();
        assert_eq!(v.wallets().err(), Some(VaultError::Locked));
        assert_eq!(
            v.unlock("wrong password").err(),
            Some(VaultError::WrongPassword)
        );
        v.unlock("correct horse").unwrap();
        let listed = v.wallets().unwrap();
        assert_eq!(listed, vec![a.clone(), b]);

        // The file never holds a key or an address in the clear.
        let raw = fs::read_to_string(&path).unwrap();
        assert!(
            !raw.contains(&a.address)
                && !raw.contains(&*keys::export(&imported))
                && !raw.contains("Main")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn export_remove_and_password_change_ask_for_the_password() {
        let path = temp_path("guarded");
        let mut v = Vault::at(&path);
        v.create("first password", TEST_KDF).unwrap();
        let a = v.generate("a").unwrap();
        assert_eq!(
            v.export(&a.address, "nope").err(),
            Some(VaultError::WrongPassword)
        );
        let secret = v.export(&a.address, "first password").unwrap();
        assert_eq!(
            keys::address(&keys::parse_secret(&secret).unwrap()),
            a.address
        );

        assert_eq!(
            v.change_password("nope", "second password").err(),
            Some(VaultError::WrongPassword)
        );
        assert_eq!(
            v.change_password("first password", "short").err(),
            Some(VaultError::WeakPassword)
        );
        v.change_password("first password", "second password")
            .unwrap();
        v.lock();
        assert_eq!(
            v.unlock("first password").err(),
            Some(VaultError::WrongPassword)
        );
        v.unlock("second password").unwrap();

        v.rename(&a.address, "renamed").unwrap();
        assert_eq!(
            v.remove(&a.address, "first password").err(),
            Some(VaultError::WrongPassword)
        );
        v.remove(&a.address, "second password").unwrap();
        v.lock();
        v.unlock("second password").unwrap();
        assert!(v.wallets().unwrap().is_empty());
    }

    #[test]
    fn a_second_create_and_a_weak_password_are_refused() {
        let path = temp_path("twice");
        let mut v = Vault::at(&path);
        assert_eq!(
            v.create("short", TEST_KDF).err(),
            Some(VaultError::WeakPassword)
        );
        v.create("long enough", TEST_KDF).unwrap();
        assert_eq!(
            Vault::at(&path).create("long enough", TEST_KDF).err(),
            Some(VaultError::AlreadyExists)
        );
    }

    #[test]
    fn an_edited_header_does_not_open() {
        let path = temp_path("edited");
        let mut v = Vault::at(&path);
        v.create("long enough", TEST_KDF).unwrap();
        v.generate("a").unwrap();
        let mut file: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        file["kdf"]["iterations"] = serde_json::json!(TEST_KDF.iterations + 1);
        fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
        assert_eq!(
            Vault::at(&path).unlock("long enough").err(),
            Some(VaultError::WrongPassword)
        );

        file["kdf"]["memKib"] = serde_json::json!(64);
        fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
        assert!(matches!(
            Vault::at(&path).unlock("long enough"),
            Err(VaultError::Corrupt(_))
        ));
    }

    #[test]
    fn labels_are_trimmed_and_capped() {
        assert_eq!(clean_label("  a\u{7}b  ", || "x".into()), "ab");
        assert_eq!(clean_label("   ", || "fallback".into()), "fallback");
        assert_eq!(
            clean_label(&"x".repeat(100), || "".into()).chars().count(),
            MAX_LABEL
        );
    }

    /// The extension's medium: the same file format in memory, and a
    /// service worker that wakes up opens it with the session key, never
    /// with a key that is not the file's.
    #[test]
    fn memory_medium_and_the_session_key() {
        let mut v = Vault::on(Memory::new(None));
        assert!(!v.exists());
        v.create("correct horse", TEST_KDF).unwrap();
        let a = v.generate("Main").unwrap();
        let text = v.medium().text().expect("written");
        let key = v.session_key().unwrap();

        // A fresh process: the text from storage, the key from the session.
        let mut woken = Vault::on(Memory::new(Some(text.clone())));
        woken.unlock_with_key(&key).unwrap();
        assert_eq!(woken.wallets().unwrap(), vec![a.clone()]);
        let mut wrong = Vault::on(Memory::new(Some(text.clone())));
        assert_eq!(
            wrong.unlock_with_key(&[9u8; 32]).err(),
            Some(VaultError::WrongPassword)
        );

        // The same bytes open as a file on the desktop.
        let path = temp_path("memory");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &text).unwrap();
        let mut file = Vault::at(&path);
        file.unlock("correct horse").unwrap();
        assert_eq!(file.wallets().unwrap(), vec![a]);
    }
}
