//! **The device**: the vault on a thread of its own, the way a hardware
//! wallet is a box of its own.
//!
//! The keys live on that thread and nowhere else. The rest of the app talks
//! to it by message, the way a computer talks to a Ledger over USB: it can
//! ask to create the file, unlock it, lock it, add a wallet, and to sign
//! transactions. It never gets a key back (export is the one exception,
//! behind the password, for a backup).
//!
//! A signature is two steps, as on the device:
//! 1. [`Device::sign`] hands the bytes over, one transaction per wallet that
//!    pays for it. The signer reads each itself ([`crate::sign::inspect`]):
//!    a transaction that is not a swap of the `swap` program paying its
//!    wallet is refused there, and those that are become one [`Review`],
//!    what each swap does to its wallet as the program's claims bound it
//!    (spend, receive at least, venues, slippage, fee), not as the app that
//!    asked says it.
//! 2. The trader approves or rejects that review ([`Device::decide`]); only
//!    an approval signs, and it signs every swap of the review at once. A
//!    review nobody answers expires after [`REVIEW_TTL`]: its blockhash
//!    would not land anyway.
//!
//! What leaves the wallet for good, SOL or a token sent or a token burned,
//! comes by [`Device::sign_send`] instead, one transaction at a time, and is read
//! by its own rules ([`crate::send::inspect`]): its review says what goes,
//! and to whom ([`Review::send`]).
//!
//! The thread locks the file after [`Settings::lock_after`] without the
//! trader ([`Device::touch`]). An unlock's Argon2 runs here, never on the
//! window's thread: [`View::busy`] says one is running.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::oneshot;
use zeroize::Zeroizing;

use crate::send::Outgoing;
use crate::sign::{Policy, Summary};
use crate::store::{Kdf, Vault, WalletInfo};
use crate::VaultError;

/// The app's directory in the platform's data directory: the wallet file,
/// `desktop.json` and the rest beside it.
/// Named after the repository (solana-dad/terminal), not the bare app name: a
/// folder called `terminal` in the platform's data directory could be another
/// program's.
pub const DATA_DIR: &str = "solana-dad-terminal";
/// Its names before the app was terminal, the latest first: the first one
/// there is moved once to [`DATA_DIR`] ([`migrate_data_dir`]).
pub const OLD_DATA_DIRS: [&str; 3] = ["solana-ui", "0fees.trade", "solana.dad"];

/// The platform's data directory: `%APPDATA%`, `~/Library/Application
/// Support`, `$XDG_DATA_HOME` or `~/.local/share`.
fn platform_dir() -> PathBuf {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let dir = if cfg!(windows) {
        var("APPDATA")
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|h| h.join("Library").join("Application Support"))
    } else {
        var("XDG_DATA_HOME").or_else(|| var("HOME").map(|h| h.join(".local").join("share")))
    };
    dir.unwrap_or_else(|| PathBuf::from("."))
}

/// The app's directory under `base`: [`DATA_DIR`], unless only the old one
/// is there (its move failed, or has not run yet), which is then the one in
/// use. Reads the disk, never changes it.
pub fn data_dir_in(base: &Path) -> PathBuf {
    let new = base.join(DATA_DIR);
    if new.exists() {
        return new;
    }
    old_data_dir(base).unwrap_or(new)
}

/// The first of [`OLD_DATA_DIRS`] there under `base`.
fn old_data_dir(base: &Path) -> Option<PathBuf> {
    OLD_DATA_DIRS.iter().map(|name| base.join(name)).find(|dir| dir.is_dir())
}

/// What [`migrate_data_dir_in`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Migration {
    /// Nothing to move: the new directory is there, or neither is.
    None,
    /// The old directory is the new one now, whole: one vault, never two.
    Moved { from: PathBuf, to: PathBuf },
    /// The rename failed: the old directory stays in use, and why.
    Kept { dir: PathBuf, why: String },
}

/// The old directory under `base` renamed to the new one, when only the old
/// one is there. A rename, never a copy: the vault is in one place. If it
/// fails, the old directory stays where it is and [`data_dir_in`] keeps
/// using it.
pub fn migrate_data_dir_in(base: &Path) -> Migration {
    let new = base.join(DATA_DIR);
    if new.exists() {
        return Migration::None;
    }
    let Some(old) = old_data_dir(base) else {
        return Migration::None;
    };
    match std::fs::rename(&old, &new) {
        Ok(()) => Migration::Moved { from: old, to: new },
        Err(e) => Migration::Kept {
            dir: old,
            why: e.to_string(),
        },
    }
}

/// [`migrate_data_dir_in`] in the platform's data directory: once, at the
/// app's start, before anything reads the directory.
pub fn migrate_data_dir() -> Migration {
    migrate_data_dir_in(&platform_dir())
}

/// The wallet file in the app's data directory ([`data_dir_in`] of the
/// platform's: `%APPDATA%\solana-dad-terminal`, `~/Library/Application
/// Support/solana-dad-terminal`, `$XDG_DATA_HOME/solana-dad-terminal` or
/// `~/.local/share/solana-dad-terminal`), unless the app's settings name
/// another.
pub fn default_path() -> PathBuf {
    data_dir_in(&platform_dir()).join("vault.json")
}

/// How long a review waits for the trader: a blockhash lives about a minute.
pub const REVIEW_TTL: Duration = Duration::from_secs(45);

/// How the device behaves.
#[derive(Debug, Clone, Copy)]
pub struct Settings {
    /// Without the trader this long, the file locks.
    pub lock_after: Duration,
    pub policy: Policy,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            lock_after: Duration::from_secs(15 * 60),
            policy: Policy::default(),
        }
    }
}

/// Swaps waiting for the trader: one approval signs them all. Or a send.
#[derive(Debug, Clone)]
pub struct Review {
    pub id: u64,
    /// What each swap does to its wallet ([`Summary::wallet`]), in the order
    /// asked; empty for a send, else never.
    pub swaps: Vec<Summary>,
    /// A send or a burn ([`Device::sign_send`]): what leaves the wallet, and to
    /// whom.
    pub send: Option<Outgoing>,
    pub asked: Instant,
}

impl Review {
    /// The window asks the trader for a send and for a perp order every time:
    /// "Don't ask again" is for swaps, which the policy's caps hold.
    pub fn always_asks(&self) -> bool {
        self.send.is_some() || self.swaps.iter().any(|s| s.perp.is_some())
    }
}

/// What the window shows of the device. Never a key.
#[derive(Debug, Clone, Default)]
pub struct View {
    /// A wallet file is on this computer.
    pub exists: bool,
    pub unlocked: bool,
    /// An Argon2 is running (create, unlock).
    pub busy: bool,
    pub wallets: Vec<WalletInfo>,
    pub review: Option<Review>,
    /// The last thing the device refused or failed at, in words.
    pub error: Option<String>,
    /// The last thing it did that shows nowhere else ("password changed").
    pub notice: Option<String>,
    /// The last secret asked for by [`Device::export`], until
    /// [`Device::forget_export`] or a lock.
    pub exported: Option<(String, Secret)>,
    /// One more at every change of the above: the window draws again when
    /// it moves.
    pub changes: u64,
}

/// A private key on its way to the trader's eyes: zeroed when dropped, and
/// never in a `Debug` print.
#[derive(Clone)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// The device's answer to a [`Device::sign`]: for each transaction, in the
/// order asked, its signed bytes or why it was not signed.
pub type Signed = Vec<Result<Vec<u8>, VaultError>>;

type Reply = oneshot::Sender<Signed>;

enum Req {
    Create(Zeroizing<String>),
    Unlock(Zeroizing<String>),
    Lock,
    Generate(String),
    Import(String, Zeroizing<String>),
    Rename(String, String),
    Remove(String, Zeroizing<String>),
    ChangePassword(Zeroizing<String>, Zeroizing<String>),
    Export(String, Zeroizing<String>),
    ForgetExport,
    Sign(Vec<(String, Vec<u8>)>, Reply),
    SignSend(String, Vec<u8>, Reply),
    Decide(u64, bool),
    Policy(Policy),
    Touch,
}

/// The handle the app holds; cloning it is another cable to the same device.
#[derive(Clone)]
pub struct Device {
    tx: mpsc::Sender<Req>,
    view: Arc<Mutex<View>>,
    path: Arc<PathBuf>,
}

impl Device {
    /// The device on the wallet file at `path` (which may not exist yet).
    pub fn open(path: PathBuf, settings: Settings) -> Device {
        Device::open_with(path, settings, Kdf::DEFAULT)
    }

    /// [`Device::open`] with the key derivation's cost of a new file.
    pub fn open_with(path: PathBuf, settings: Settings, kdf: Kdf) -> Device {
        let vault = Vault::at(&path);
        let view = Arc::new(Mutex::new(View {
            exists: vault.exists(),
            ..View::default()
        }));
        let (tx, rx) = mpsc::channel();
        let v = Arc::clone(&view);
        std::thread::Builder::new()
            .name("dad-vault".into())
            .spawn(move || run(vault, rx, v, settings, kdf))
            .expect("the device's thread");
        Device {
            tx,
            view,
            path: Arc::new(path),
        }
    }

    /// Where the wallet file is.
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn view(&self) -> View {
        self.view.lock().unwrap().clone()
    }

    fn send(&self, r: Req) {
        let _ = self.tx.send(r);
    }

    pub fn create(&self, password: Zeroizing<String>) {
        self.send(Req::Create(password));
    }

    pub fn unlock(&self, password: Zeroizing<String>) {
        self.send(Req::Unlock(password));
    }

    pub fn lock(&self) {
        self.send(Req::Lock);
    }

    pub fn generate(&self, label: String) {
        self.send(Req::Generate(label));
    }

    /// A key from another wallet: base58 keypair, base58 seed, or a
    /// `solana-keygen` file's array.
    pub fn import(&self, label: String, secret: Zeroizing<String>) {
        self.send(Req::Import(label, secret));
    }

    pub fn rename(&self, address: String, label: String) {
        self.send(Req::Rename(address, label));
    }

    /// Forget a wallet, behind the password: its key is gone from this
    /// computer unless it was backed up.
    pub fn remove(&self, address: String, password: Zeroizing<String>) {
        self.send(Req::Remove(address, password));
    }

    pub fn change_password(&self, old: Zeroizing<String>, new: Zeroizing<String>) {
        self.send(Req::ChangePassword(old, new));
    }

    /// The wallet's key in base58, into [`View::exported`], for a backup.
    pub fn export(&self, address: String, password: Zeroizing<String>) {
        self.send(Req::Export(address, password));
    }

    pub fn forget_export(&self) {
        self.send(Req::ForgetExport);
    }

    /// The trader is here: the lock time starts again.
    pub fn touch(&self) {
        self.send(Req::Touch);
    }

    /// Ask the device to sign each `(wallet, wire)`: an unsigned transaction
    /// that wallet of the vault pays for. The device reads every one itself;
    /// those it refuses are answered at once, the others wait in one review,
    /// and one approval signs them all. The answer comes once the trader
    /// decides, or at once when the device refuses every transaction.
    pub fn sign(&self, txs: Vec<(String, Vec<u8>)>) -> oneshot::Receiver<Signed> {
        let (reply, rx) = oneshot::channel();
        if let Err(mpsc::SendError(Req::Sign(txs, reply))) = self.tx.send(Req::Sign(txs, reply)) {
            let _ = reply.send(txs.iter().map(|_| Err(VaultError::Io("the device stopped".into()))).collect());
        }
        rx
    }

    /// Ask the device to sign a send or a burn: `wire`, an unsigned
    /// transaction `wallet` of the vault pays for, that sends SOL or one
    /// token to one recipient, or burns one token. The device reads it by the
    /// rules of [`crate::send`], refuses it at once or waits for the
    /// trader's approval in a review of its own ([`Review::send`]). The
    /// answer is one entry, as [`Device::sign`]'s.
    pub fn sign_send(&self, wallet: String, wire: Vec<u8>) -> oneshot::Receiver<Signed> {
        let (reply, rx) = oneshot::channel();
        if let Err(mpsc::SendError(Req::SignSend(_, _, reply))) = self.tx.send(Req::SignSend(wallet, wire, reply)) {
            let _ = reply.send(vec![Err(VaultError::Io("the device stopped".into()))]);
        }
        rx
    }

    /// The caps the signer holds from now on: what is asked next is read
    /// against them, and so is a review already waiting when it is approved.
    /// The trader's own setting, made in the window with the vault open.
    pub fn set_policy(&self, policy: Policy) {
        self.send(Req::Policy(policy));
    }

    /// The trader's answer to review `id`.
    pub fn decide(&self, id: u64, approve: bool) {
        self.send(Req::Decide(id, approve));
    }
}

struct Pending {
    id: u64,
    /// Each transaction asked, in order: its wallet and bytes, or why the
    /// signer refused it.
    txs: Vec<Result<(String, Vec<u8>), VaultError>>,
    /// A send's review: signed by the rules of [`crate::send`].
    send: bool,
    reply: Reply,
    asked: Instant,
}

fn run(
    mut vault: Vault,
    rx: mpsc::Receiver<Req>,
    view: Arc<Mutex<View>>,
    mut settings: Settings,
    kdf: Kdf,
) {
    let mut last_seen = Instant::now();
    let mut pending: Option<Pending> = None;
    let mut next_id: u64 = 1;

    let set = |f: &dyn Fn(&mut View)| {
        let mut v = view.lock().unwrap();
        f(&mut v);
        v.changes += 1;
    };
    let publish = |vault: &Vault, error: Option<String>| {
        let wallets = vault.wallets().unwrap_or_default();
        let mut v = view.lock().unwrap();
        v.changes += 1;
        v.exists = vault.exists();
        v.unlocked = vault.is_unlocked();
        v.wallets = wallets;
        v.busy = false;
        if !v.unlocked {
            v.exported = None;
        }
        if error.is_some() {
            v.error = error;
        }
    };
    // Every transaction of the review refused for `e`; those the signer
    // refused already keep their reason.
    let refuse = |p: Pending, e: VaultError| {
        let _ = p.reply.send(p.txs.into_iter().map(|t| Err(t.err().unwrap_or_else(|| e.clone()))).collect());
    };

    loop {
        let req = match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(r) => Some(r),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        // The clocks: the lock time and the review's.
        if vault.is_unlocked() && last_seen.elapsed() >= settings.lock_after {
            vault.lock();
            if let Some(p) = pending.take() {
                refuse(p, VaultError::Locked);
            }
            set(&|v| v.review = None);
            publish(&vault, None);
        }
        if pending.as_ref().is_some_and(|p| p.asked.elapsed() >= REVIEW_TTL) {
            if let Some(p) = pending.take() {
                refuse(p, VaultError::Refused("not approved in time".into()));
            }
            set(&|v| v.review = None);
        }
        let Some(req) = req else { continue };
        if !matches!(req, Req::Touch | Req::Sign(..) | Req::SignSend(..) | Req::Policy(..)) {
            set(&|v| v.notice = None);
        }
        match req {
            Req::Touch => last_seen = Instant::now(),
            Req::Policy(policy) => {
                last_seen = Instant::now();
                settings.policy = policy;
            }
            Req::Create(password) => {
                set(&|v| v.busy = true);
                let r = vault.create(&password, kdf);
                last_seen = Instant::now();
                publish(&vault, r.err().map(|e| e.to_string()));
                set(&|v| if v.unlocked { v.error = None });
            }
            Req::Unlock(password) => {
                set(&|v| v.busy = true);
                let r = vault.unlock(&password);
                last_seen = Instant::now();
                let ok = r.is_ok();
                publish(&vault, r.err().map(|e| e.to_string()));
                if ok {
                    set(&|v| v.error = None);
                }
            }
            Req::Lock => {
                vault.lock();
                if let Some(p) = pending.take() {
                    refuse(p, VaultError::Locked);
                }
                set(&|v| v.review = None);
                publish(&vault, None);
            }
            Req::Generate(label) => {
                last_seen = Instant::now();
                let r = vault.generate(&label);
                publish(&vault, r.err().map(|e| e.to_string()));
            }
            Req::Import(label, secret) => {
                last_seen = Instant::now();
                let r = vault.import(&label, &secret);
                publish(&vault, r.err().map(|e| e.to_string()));
            }
            Req::Rename(address, label) => {
                last_seen = Instant::now();
                let r = vault.rename(&address, &label);
                publish(&vault, r.err().map(|e| e.to_string()));
            }
            Req::Remove(address, password) => {
                last_seen = Instant::now();
                set(&|v| v.busy = true);
                let r = vault.remove(&address, &password);
                let ok = r.is_ok();
                publish(&vault, r.err().map(|e| e.to_string()));
                if ok {
                    set(&|v| {
                        v.error = None;
                        v.notice = Some("wallet removed".into());
                        if v.exported.as_ref().is_some_and(|(a, _)| *a == address) {
                            v.exported = None;
                        }
                    });
                }
            }
            Req::ChangePassword(old, new) => {
                last_seen = Instant::now();
                set(&|v| v.busy = true);
                let r = vault.change_password(&old, &new);
                let ok = r.is_ok();
                publish(&vault, r.err().map(|e| e.to_string()));
                if ok {
                    set(&|v| {
                        v.error = None;
                        v.notice = Some("password changed".into());
                    });
                }
            }
            Req::Export(address, password) => {
                last_seen = Instant::now();
                match vault.export(&address, &password) {
                    Ok(secret) => set(&|v| v.exported = Some((address.clone(), Secret(secret.clone())))),
                    Err(e) => set(&|v| v.error = Some(e.to_string())),
                }
            }
            Req::ForgetExport => set(&|v| v.exported = None),
            Req::Sign(txs, reply) => {
                if !vault.is_unlocked() {
                    let _ = reply.send(txs.iter().map(|_| Err(VaultError::Locked)).collect());
                    continue;
                }
                let wallets = vault.wallets().unwrap_or_default();
                let mut swaps = Vec::with_capacity(txs.len());
                // Each read on its own: a wallet not in the vault, or bytes
                // that are not its swap, are refused alone.
                let txs: Vec<Result<(String, Vec<u8>), VaultError>> = txs
                    .into_iter()
                    .map(|(address, wire)| {
                        let payer = crate::keys::decode_address(&address)
                            .filter(|_| wallets.iter().any(|w| w.address == address))
                            .ok_or_else(|| VaultError::NotFound(address.clone()))?;
                        swaps.push(crate::sign::inspect(&payer, &wire, &settings.policy)?);
                        Ok((address, wire))
                    })
                    .collect();
                if let Some(Err(e)) = txs.iter().find(|t| t.is_err()) {
                    set(&|v| v.error = Some(e.to_string()));
                }
                if swaps.is_empty() {
                    let _ = reply.send(txs.into_iter().map(|t| t.map(|_| Vec::new())).collect());
                    continue;
                }
                // One review at a time: a newer ask replaces it.
                if let Some(p) = pending.take() {
                    refuse(p, VaultError::Refused("another swap was asked".into()));
                }
                let id = next_id;
                next_id += 1;
                let asked = Instant::now();
                pending = Some(Pending {
                    id,
                    txs,
                    send: false,
                    reply,
                    asked,
                });
                set(&|v| {
                    v.review = Some(Review {
                        id,
                        swaps: swaps.clone(),
                        send: None,
                        asked,
                    })
                });
            }
            Req::SignSend(address, wire, reply) => {
                if !vault.is_unlocked() {
                    let _ = reply.send(vec![Err(VaultError::Locked)]);
                    continue;
                }
                let wallets = vault.wallets().unwrap_or_default();
                let read = crate::keys::decode_address(&address)
                    .filter(|_| wallets.iter().any(|w| w.address == address))
                    .ok_or_else(|| VaultError::NotFound(address.clone()))
                    .and_then(|payer| crate::send::inspect(&payer, &wire, &settings.policy));
                let out = match read {
                    Ok(out) => out,
                    Err(e) => {
                        set(&|v| v.error = Some(e.to_string()));
                        let _ = reply.send(vec![Err(e)]);
                        continue;
                    }
                };
                if let Some(p) = pending.take() {
                    refuse(p, VaultError::Refused("another transaction was asked".into()));
                }
                let id = next_id;
                next_id += 1;
                let asked = Instant::now();
                pending = Some(Pending {
                    id,
                    txs: vec![Ok((address, wire))],
                    send: true,
                    reply,
                    asked,
                });
                set(&|v| {
                    v.review = Some(Review {
                        id,
                        swaps: Vec::new(),
                        send: Some(out.clone()),
                        asked,
                    })
                });
            }
            Req::Decide(id, approve) => {
                last_seen = Instant::now();
                let Some(p) = pending.take_if(|p| p.id == id) else {
                    continue;
                };
                set(&|v| v.review = None);
                if !approve {
                    refuse(p, VaultError::Refused("rejected on the device".into()));
                    continue;
                }
                let send = p.send;
                let signed = p
                    .txs
                    .into_iter()
                    .map(|t| {
                        t.and_then(|(address, wire)| {
                            if send {
                                vault.sign_send(&address, &wire, &settings.policy)
                            } else {
                                vault.sign_swap(&address, &wire, &settings.policy)
                            }
                        })
                    })
                    .collect();
                let _ = p.reply.send(signed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cheap enough for tests.
    const TEST_KDF: Kdf = Kdf {
        mem_kib: 8 * 1024,
        iterations: 1,
        parallelism: 1,
    };

    fn wait(d: &Device, f: impl Fn(&View) -> bool) -> View {
        for _ in 0..400 {
            let v = d.view();
            if f(&v) {
                return v;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the device never got there: {:?}", d.view());
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dad-device-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("vault.json")
    }

    #[test]
    fn create_generate_lock_and_unlock() {
        let d = Device::open_with(temp("flow"), Settings::default(), TEST_KDF);
        assert!(!d.view().exists);
        d.create(Zeroizing::new("correct horse".into()));
        wait(&d, |v| v.unlocked);
        d.generate("Main".into());
        let v = wait(&d, |v| v.wallets.len() == 1);
        let main = v.wallets[0].address.clone();
        d.lock();
        let v = wait(&d, |v| !v.unlocked);
        assert!(v.wallets.is_empty(), "a locked vault shows no wallet");
        d.unlock(Zeroizing::new("wrong password".into()));
        let v = wait(&d, |v| v.error.is_some());
        assert!(!v.unlocked);
        d.unlock(Zeroizing::new("correct horse".into()));
        let v = wait(&d, |v| v.unlocked);
        assert_eq!(v.wallets[0].address, main);
        assert_eq!(v.error, None);
    }

    #[test]
    fn rename_remove_and_a_new_password() {
        let path = temp("manage");
        let d = Device::open_with(path.clone(), Settings::default(), TEST_KDF);
        d.create(Zeroizing::new("correct horse".into()));
        wait(&d, |v| v.unlocked);
        d.generate("One".into());
        d.generate("Two".into());
        let v = wait(&d, |v| v.wallets.len() == 2);
        let (one, two) = (v.wallets[0].address.clone(), v.wallets[1].address.clone());
        d.rename(one.clone(), "Main".into());
        wait(&d, |v| v.wallets[0].label == "Main");
        d.remove(two.clone(), Zeroizing::new("wrong password".into()));
        let v = wait(&d, |v| v.error.is_some());
        assert_eq!(v.wallets.len(), 2);
        d.remove(two, Zeroizing::new("correct horse".into()));
        let v = wait(&d, |v| v.wallets.len() == 1);
        assert_eq!(v.wallets[0].address, one);
        assert_eq!(v.notice.as_deref(), Some("wallet removed"));
        d.change_password(
            Zeroizing::new("correct horse".into()),
            Zeroizing::new("battery staple".into()),
        );
        wait(&d, |v| v.notice.as_deref() == Some("password changed"));
        d.lock();
        wait(&d, |v| !v.unlocked);
        d.unlock(Zeroizing::new("battery staple".into()));
        let v = wait(&d, |v| v.unlocked);
        assert_eq!(v.wallets[0].label, "Main");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn junk_is_refused_without_a_review_and_a_locked_device_signs_nothing() {
        let d = Device::open_with(temp("refuse"), Settings::default(), TEST_KDF);
        let stranger = "B63AfSbthvDfR62VQ2pFG8k12c2nN7zztLgWKrRyALeH".to_string();
        let rx = d.sign(vec![(stranger.clone(), vec![1, 2, 3])]);
        assert_eq!(rx.blocking_recv().unwrap(), vec![Err(VaultError::Locked)]);
        d.create(Zeroizing::new("correct horse".into()));
        wait(&d, |v| v.unlocked);
        d.generate(String::new());
        let mine = wait(&d, |v| !v.wallets.is_empty()).wallets[0].address.clone();
        // Each refused for itself: junk from a wallet of the vault, and a
        // wallet that is not one of the vault's.
        let rx = d.sign(vec![(mine, vec![1, 2, 3]), (stranger.clone(), vec![1, 2, 3])]);
        let answers = rx.blocking_recv().unwrap();
        assert!(matches!(answers[0], Err(VaultError::BadTransaction(_))));
        assert_eq!(answers[1], Err(VaultError::NotFound(stranger)));
        assert!(d.view().review.is_none());
    }

    #[test]
    fn a_send_waits_in_a_review_of_its_own_and_the_swap_path_refuses_it() {
        use crate::testing::{system_transfer_ix, unsigned_v0_wire};
        use solana_address::Address;
        let d = Device::open_with(temp("send"), Settings::default(), TEST_KDF);
        d.create(Zeroizing::new("correct horse".into()));
        wait(&d, |v| v.unlocked);
        d.generate(String::new());
        let mine = wait(&d, |v| !v.wallets.is_empty()).wallets[0].address.clone();
        let me: Address = mine.parse().unwrap();
        let to = Address::from_str_const("B63AfSbthvDfR62VQ2pFG8k12c2nN7zztLgWKrRyALeH");
        let wire = unsigned_v0_wire(&me, &[system_transfer_ix(&me, &to, 42)], [7; 32]).unwrap();

        let rx = d.sign(vec![(mine.clone(), wire.clone())]);
        assert!(matches!(rx.blocking_recv().unwrap()[0], Err(VaultError::Refused(_))));

        let rx = d.sign_send(mine, wire.clone());
        let v = wait(&d, |v| v.review.is_some());
        let r = v.review.unwrap();
        assert!(r.swaps.is_empty() && r.always_asks());
        let out = r.send.unwrap();
        assert_eq!((out.amount, out.to.as_deref()), (42, Some(to.to_string().as_str())));
        d.decide(r.id, true);
        let signed = rx.blocking_recv().unwrap().remove(0).unwrap();
        assert_eq!(signed[65..], wire[65..]);
        assert_ne!(signed[1..65], [0u8; 64]);
        assert!(d.view().review.is_none());
    }

    fn base(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dad-data-dir-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_old_data_dir_is_moved_once_never_copied() {
        let base = base("moved");
        // Nothing yet: the new one, made by whoever writes first.
        assert_eq!(data_dir_in(&base), base.join(DATA_DIR));
        assert_eq!(migrate_data_dir_in(&base), Migration::None);

        let old = base.join(OLD_DATA_DIRS[0]);
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("vault.json"), b"{}").unwrap();
        // Before the move the old one is in use.
        assert_eq!(data_dir_in(&base), old);
        let m = migrate_data_dir_in(&base);
        assert_eq!(m, Migration::Moved { from: old.clone(), to: base.join(DATA_DIR) });
        assert!(!old.exists(), "one copy of the vault");
        assert_eq!(std::fs::read(base.join(DATA_DIR).join("vault.json")).unwrap(), b"{}");
        assert_eq!(data_dir_in(&base), base.join(DATA_DIR));
        // Once is enough.
        assert_eq!(migrate_data_dir_in(&base), Migration::None);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_oldest_name_moves_too_and_the_latest_wins() {
        let base = base("names");
        let oldest = base.join(OLD_DATA_DIRS[1]);
        std::fs::create_dir_all(&oldest).unwrap();
        assert_eq!(data_dir_in(&base), oldest);
        let latest = base.join(OLD_DATA_DIRS[0]);
        std::fs::create_dir_all(&latest).unwrap();
        assert_eq!(data_dir_in(&base), latest, "the latest name is the one in use");
        let m = migrate_data_dir_in(&base);
        assert_eq!(m, Migration::Moved { from: latest, to: base.join(DATA_DIR) });
        assert!(oldest.exists(), "an older directory is left alone");
        assert_eq!(migrate_data_dir_in(&base), Migration::None);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_solana_ui_data_dir_becomes_terminals_whole() {
        let base = base("renamed");
        let ui = base.join("solana-ui");
        std::fs::create_dir_all(&ui).unwrap();
        std::fs::write(ui.join("vault.json"), b"{}").unwrap();
        std::fs::write(ui.join("desktop.json"), b"{}").unwrap();
        // An older name still there is not the one in use.
        std::fs::create_dir_all(base.join(OLD_DATA_DIRS[1])).unwrap();
        assert_eq!(data_dir_in(&base), ui);
        let m = migrate_data_dir_in(&base);
        let new = base.join("solana-dad-terminal");
        assert_eq!(m, Migration::Moved { from: ui.clone(), to: new.clone() });
        assert!(!ui.exists());
        assert!(new.join("vault.json").exists() && new.join("desktop.json").exists());
        assert_eq!(data_dir_in(&base), new);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_new_data_dir_wins_and_the_old_is_left_alone() {
        let base = base("both");
        std::fs::create_dir_all(base.join(DATA_DIR)).unwrap();
        std::fs::create_dir_all(base.join(OLD_DATA_DIRS[0])).unwrap();
        assert_eq!(migrate_data_dir_in(&base), Migration::None);
        assert!(base.join(OLD_DATA_DIRS[0]).exists());
        assert_eq!(data_dir_in(&base), base.join(DATA_DIR));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_failed_move_keeps_the_old_data_dir_in_use() {
        // A base that cannot be written refuses the rename: read-only, on
        // Unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let base = base("kept");
            let old = base.join(OLD_DATA_DIRS[0]);
            std::fs::create_dir_all(&old).unwrap();
            std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o555)).unwrap();
            let m = migrate_data_dir_in(&base);
            std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o755)).unwrap();
            // Root writes anywhere: the move then simply happens.
            if let Migration::Kept { dir, why } = &m {
                assert_eq!(dir, &old);
                assert!(!why.is_empty());
                assert_eq!(data_dir_in(&base), old, "the old directory stays in use");
            } else {
                assert!(matches!(m, Migration::Moved { .. }));
            }
            let _ = std::fs::remove_dir_all(&base);
        }
    }
}
