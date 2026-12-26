//! **The engine's runtime**: a tokio runtime on a thread of its own, and
//! four tasks around the book.
//!
//! - **socket**: with a solana.dad key, one WebSocket to `rpc.solana.dad`,
//!   with `hubSubscribe` and
//!   one `poolSubscribe {mints: [m], closure: "always"}` per watched market.
//!   Frames go into the book as they arrive. A subscription's ack, a `gap`
//!   frame, a `dadGapNotification` or a `dead` slot asks the fetcher for the
//!   snapshot again; the merge by position makes the order irrelevant. On
//!   the same socket, the tapes the pages read and the wallets' balances
//!   ([`crate::wallets`]).
//! - **fetcher**: `getMarket`'s `pools` section per market (again after
//!   `retryAfterMs` while it is not `settled`) and the full `hub` snapshot,
//!   over which the hub frames that waited are applied.
//! - **accounts**: the pools' accounts, by `getMultipleAccounts`: those the
//!   router's modules read that the book does not hold, then every 30 s, and
//!   those of a pool a frame or a snapshot moved, at once; the `swap`
//!   program's config and the length of its program data.
//! - **swaps**: route again on the book at the click, one swap per wallet
//!   that trades, all built on one blockhash; hand the bytes to the signing
//!   device ([`dad_vault::Device`]), which shows the trader what they do in
//!   one review and signs only on approval; send them all at once, and
//!   follow each signature on the wallets' tape (`tradeSubscribe
//!   {signers}`) until it lands or its blockhash expires. A send or a burn
//!   ([`crate::transfer`]) goes the same way to the device, on a review of
//!   its own, and is followed by its status.
//! - **free**: without a key there is no socket ([`polled`]): solana.dad's
//!   free endpoint is asked the watched markets' snapshots again, one call a
//!   second at most, the tapes are off, and a swap is followed by its status.
//!
//! The UI reads the book under a read lock: a quote is a pure function of
//! it ([`crate::route::route`]), cheap enough to run at every frame.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use dad_frame::{Frame, Frames, Kind};
use dad_venue::Address;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;

use crate::connection::Connection;
use crate::api::{Answer, TapeEvent};
use crate::book::{Account, Book, Touched, HUB_MINTS};
use crate::build::{ata_hints, build, gather, trader_reads, BuildAsk, Gather};
use crate::catchup::{self, CatchUp, Missed, Since};
use crate::perp::{held, Known, PerpAccounts, PerpAsk, PerpBuilt, PerpWatch, Placed};
use crate::plan::{Plan, PlanView, RECHECK};
use crate::query::{Queries, Query, Snapshot, Tape, TapeLog};
use crate::route::{route, Ask, NoRoute, Route, ROUTE_MIDDLES};
use crate::rpc::{Http, ACCOUNTS_PER_CALL};
use crate::transfer::SendAsk;
use crate::wallets::{self, Balances, TOKEN_PROGRAMS};
use dad_vault::{Device, PerpAction, PerpOrder, Policy, Summary};

/// What a swap bids and how it is sent: set in the window's Settings, kept
/// in [`settings_path`] (`connection`). [`Engine::configure`] changes them
/// live. Where the engine connects is the account's ([`Endpoint`]); an old
/// file's `host` and `apiKey` are passed over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Config {
    /// The priority fee of a swap, in lamports.
    pub priority_lamports: u64,
    /// Send without the node's preflight simulation: faster, but a swap that
    /// would fail goes on chain and pays its fee.
    pub skip_preflight: bool,
    /// Send through the data plane's protected path (`mev_protection` of
    /// `sendTransaction`). Mainnet only: devnet and testnet refuse it.
    pub mev_protection: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            priority_lamports: 20_000,
            skip_preflight: false,
            mev_protection: false,
        }
    }
}

impl Config {
    /// What the window keeps (`connection` in [`settings_path`]), for the
    /// examples; the defaults until Settings sets one.
    pub fn saved() -> Config {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Settings {
            connection: Config,
        }
        std::fs::read(settings_path())
            .ok()
            .and_then(|b| serde_json::from_slice::<Settings>(&b).ok())
            .map(|s| s.connection)
            .unwrap_or_default()
    }
}

/// Where both sides connect: the data plane's host, and the account's key
/// in the path of both URLs. Without a key nothing connects. Never in a
/// `Debug` print with its key.
#[derive(Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub host: String,
    pub key: Option<String>,
}

impl std::fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Endpoint")
            .field("host", &self.host)
            .field("key", &self.key.as_ref().map(|_| ".."))
            .finish()
    }
}

impl Endpoint {
    fn path(&self) -> String {
        self.key.as_deref().map_or("/".to_string(), |k| format!("/{k}"))
    }

    pub fn http_url(&self) -> String {
        format!("https://{}{}", self.host, self.path())
    }

    /// The socket's URL: a key's only. The free endpoint has none.
    pub fn ws_url(&self) -> Option<String> {
        self.key.as_ref().map(|_| format!("wss://{}{}", self.host, self.path()))
    }

    /// Whether this is solana.dad's free endpoint: HTTP alone, one call a
    /// second.
    pub fn is_free(&self) -> bool {
        self.key.is_none()
    }
}

/// The window's settings file, `desktop.json` beside the default wallet file
/// in the platform's data directory: the connection, the wallet file's
/// place, the window's own choices.
pub fn settings_path() -> std::path::PathBuf {
    dad_vault::device::default_path().with_file_name("desktop.json")
}

/// The socket's state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Link {
    #[default]
    Connecting,
    Live,
    /// Free solana.dad: no socket, the markets asked again over HTTP.
    Polled,
    Down(String),
}

/// The markets the socket holds: those the UI watches and, for a route of
/// two steps, the middles of each ([`crate::book::Book::middles`]): a coin
/// quoted in another coin trades from SOL through that coin's market. Asked
/// again whenever a snapshot may have filed a pool with a new middle.
fn rewatch(shared: &Shared) {
    let mut want = shared.watching.lock().unwrap().clone();
    // On the free endpoint every market held is a `getMarket` every few
    // seconds and its pools' accounts, out of one call a second: the pair
    // on screen only, routed on its own pools.
    if !shared.http.is_free() {
        let book = shared.book.read().unwrap();
        for m in want.clone() {
            want.extend(book.middles(&m, ROUTE_MIDDLES));
        }
    }
    want.sort();
    want.dedup();
    shared.watch_tx.send_if_modified(|cur| {
        if *cur == want {
            return false;
        }
        *cur = want;
        true
    });
}

/// A watched market's snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarketSync {
    Fetching,
    /// Not settled yet: what is still coming.
    Pending(String),
    Settled,
    Failed(String),
}

/// What the UI shows of the engine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    pub link: Link,
    /// The socket's round trip, in ms: a ping and its pong, every few
    /// seconds. None while the link is not live, or before the first.
    pub ping_ms: Option<u32>,
    /// The region the pool stream comes from.
    pub origin: Option<String>,
    pub head: Option<u64>,
    pub pools: usize,
    pub hub: bool,
    pub markets: Vec<(Address, MarketSync)>,
    pub last_error: Option<String>,
}

/// Where a swap is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    Building,
    /// On the device, waiting for the trader's approval.
    Review,
    Sent { signature: String },
    Landed { signature: String, slot: u64 },
    Failed { signature: Option<String>, why: String },
}

struct Shared {
    book: RwLock<Book>,
    status: Mutex<Status>,
    device: Device,
    cfg: watch::Sender<Config>,
    /// Where both sides connect: the connection's.
    endpoint: watch::Sender<Endpoint>,
    /// The trader's choice of key and RPC.
    connection: Mutex<Connection>,
    /// One client for every task; its URL follows the endpoint.
    http: Http,
    queries: Queries,
    tape: TapeLog,
    plan: Arc<Plan>,
    /// The wallets' token accounts, as their streams keep them.
    balances: Balances,
    /// The markets the UI asks for ([`Engine::watch`]).
    watching: Mutex<Vec<Address>>,
    /// What the socket holds: those markets and their middles ([`rewatch`]).
    watch_tx: watch::Sender<Vec<Address>>,
}

impl Shared {
    /// SOL in USD: the tape's last price, else `getMarket`'s every 30 s.
    fn sol_usd(&self) -> Option<f64> {
        self.tape.sol_usd().or_else(|| match self.queries.get(&Query::SolUsd, Duration::from_secs(30)).value.as_deref() {
            Some(Answer::Price(p)) => Some(*p),
            _ => None,
        })
    }
}

/// A wallet's swap, and where it is told.
type Leg = (Address, Ask, watch::Sender<Progress>);

/// A wallet's perp order, where it is told, and where its build is.
type PerpLeg = (Address, PerpAsk, watch::Sender<Progress>, watch::Sender<Option<Placed>>);

/// A perp order built: its bytes, the answer, and what the device reads in them.
type PerpRead = (Vec<u8>, PerpBuilt, Summary);

enum Cmd {
    Swap(Vec<Leg>),
    Perp(Vec<PerpLeg>),
    Send(Address, SendAsk, watch::Sender<Progress>),
    CatchUp(Vec<Since>, watch::Sender<CatchUp>),
}

/// The handle the UI holds.
#[derive(Clone)]
pub struct Engine {
    shared: Arc<Shared>,
    wallets_tx: Arc<watch::Sender<Vec<Address>>>,
    cmd_tx: mpsc::UnboundedSender<Cmd>,
}

impl Engine {
    /// Start the runtime and its tasks, connected as `connection` says
    /// (free solana.dad, a key's, an RPC of the trader's own). Swaps are
    /// signed on `device`.
    pub fn start(cfg: Config, connection: Connection, device: Device) -> Engine {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let (query_tx, query_rx) = mpsc::unbounded_channel();
        let (tape, tape_rx) = TapeLog::new();
        let plan: Arc<Plan> = Arc::default();
        let connection = connection.clean();
        let endpoint = connection.endpoint();
        let http = Http::with_plan(endpoint.http_url(), Arc::clone(&plan));
        http.set_free(endpoint.is_free());
        http.set_own_rpc(connection.rpc_url());
        http.set_skip_preflight(cfg.skip_preflight);
        http.set_mev_protection(cfg.mev_protection);
        let cfg = watch::Sender::new(cfg);
        let (endpoint, endpoint_rx) = watch::channel(endpoint);
        let (watch_tx, watch_rx) = watch::channel(Vec::<Address>::new());
        let shared = Arc::new(Shared {
            book: RwLock::new(Book::new()),
            status: Mutex::new(Status::default()),
            device,
            cfg,
            endpoint,
            connection: Mutex::new(connection),
            http,
            queries: Queries::new(query_tx),
            tape,
            plan,
            balances: Balances::default(),
            watching: Mutex::default(),
            watch_tx,
        });
        let (wallets_tx, wallets_rx) = watch::channel(Vec::<Address>::new());
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let s = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("dad-engine".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("the engine's runtime");
                rt.block_on(run(s, endpoint_rx, watch_rx, wallets_rx, tape_rx, query_rx, cmd_rx));
            })
            .expect("the engine's thread");
        Engine {
            shared,
            wallets_tx: Arc::new(wallets_tx),
            cmd_tx,
        }
    }

    /// The wallets whose balances the socket streams: the vault's, while it
    /// is unlocked ([`crate::wallets`]).
    pub fn follow_wallets(&self, wallets: &[String]) {
        let mut want: Vec<Address> = wallets.iter().filter_map(|w| w.parse().ok()).collect();
        want.sort();
        want.dedup();
        self.wallets_tx.send_if_modified(|cur| {
            if *cur == want {
                return false;
            }
            *cur = want;
            true
        });
    }

    /// Whether the balances are streamed: every wallet followed has its
    /// subscriptions on the socket.
    pub fn balances_streamed(&self) -> bool {
        self.shared.balances.streamed()
    }

    /// How often a page asks a balance again: never while it is streamed
    /// (each notification changes it in the cache), else `every`.
    pub fn balances_every(&self, every: Duration) -> Duration {
        if self.balances_streamed() {
            Duration::MAX
        } else {
            every
        }
    }

    /// The markets to hold: the mints of the pair on screen. Hub mints are
    /// the hub's; every other mint is a `poolSubscribe` of its own, and so
    /// is each coin it is paired with that a route may cross ([`rewatch`]).
    pub fn watch(&self, mints: &[Address]) {
        let mut want: Vec<Address> = mints
            .iter()
            .filter(|m| !HUB_MINTS.contains(m) && **m != Address::default())
            .copied()
            .collect();
        want.sort();
        want.dedup();
        *self.shared.watching.lock().unwrap() = want;
        rewatch(&self.shared);
    }

    /// The best route of `ask` on what the book holds now.
    pub fn quote(&self, ask: &Ask) -> Result<Route, NoRoute> {
        route(&self.shared.book.read().unwrap(), ask)
    }

    pub fn status(&self) -> Status {
        let mut s = self.shared.status.lock().unwrap().clone();
        let book = self.shared.book.read().unwrap();
        s.origin.clone_from(&book.origin);
        s.head = book.head();
        s.pools = book.pools_len();
        s.hub = book.hub_live();
        s
    }

    pub fn decimals(&self, mint: &Address) -> Option<u8> {
        self.shared.book.read().unwrap().decimals(mint)
    }

    pub fn symbol(&self, mint: &Address) -> Option<String> {
        self.shared.book.read().unwrap().symbol(mint).map(str::to_string)
    }

    /// The pages' cache: what `q` answered, fetched again past `every`.
    pub fn query(&self, q: &Query, every: Duration) -> Snapshot {
        self.shared.queries.get(q, every)
    }

    pub fn queries(&self) -> &Queries {
        &self.shared.queries
    }

    /// Moves whenever what the pages read of the cache or the tape changes.
    /// The book is not in it: a quote is compared by what it says.
    pub fn changes(&self) -> u64 {
        self.shared.queries.changes() + self.shared.tape.changes()
    }

    /// The events of a tape subscription after `after`, and the number to
    /// pass next time. Reading it holds the subscription.
    pub fn tape(&self, t: &Tape, after: u64) -> (Vec<Arc<TapeEvent>>, u64) {
        self.shared.tape.read(t, after)
    }

    /// SOL in USD: the tape's last price, else `getMarket`'s every 30 s.
    pub fn sol_usd(&self) -> Option<f64> {
        self.shared.sol_usd()
    }

    pub fn config(&self) -> Config {
        self.shared.cfg.borrow().clone()
    }

    /// The settings changed: the next swap bids the fee, sends as they say.
    pub fn configure(&self, cfg: Config) {
        let s = &self.shared;
        if *s.cfg.borrow() == cfg {
            return;
        }
        s.http.set_skip_preflight(cfg.skip_preflight);
        s.http.set_mev_protection(cfg.mev_protection);
        s.cfg.send_replace(cfg);
    }

    /// The data plane's host both sides connect to.
    pub fn host(&self) -> String {
        self.shared.endpoint.borrow().host.clone()
    }

    /// The trader's key and RPC, as the engine runs with them.
    pub fn connection(&self) -> Connection {
        self.shared.connection.lock().unwrap().clone()
    }

    /// Another key or RPC: both sides connect again as it says.
    pub fn set_connection(&self, connection: Connection) {
        let s = &self.shared;
        let connection = connection.clean();
        s.http.set_own_rpc(connection.rpc_url());
        let endpoint = connection.endpoint();
        *s.connection.lock().unwrap() = connection;
        link(s, endpoint);
    }

    /// What the key's plan sells, as the server's answers said it.
    pub fn plan(&self) -> PlanView {
        self.shared.plan.view()
    }

    /// Ask the server again what was found closed: after an upgrade.
    pub fn recheck_plan(&self) {
        self.shared.plan.recheck();
        self.shared.queries.refresh_all();
        self.shared.tape.forget_refusals();
    }

    /// Why the server refused the tape subscription `t`, while it does.
    pub fn tape_refusal(&self, t: &Tape) -> Option<String> {
        self.shared.tape.refusal(t)
    }

    /// Swap each `(wallet, ask)` on the book as it is at the call, all at
    /// once: routed again and built on one blockhash, signed on the device
    /// once the trader approves the one review of them all, sent together.
    /// A receiver per swap follows it, in the order asked.
    pub fn swap(&self, legs: Vec<(Address, Ask)>) -> Vec<watch::Receiver<Progress>> {
        let (legs, rxs): (Vec<Leg>, Vec<_>) = legs
            .into_iter()
            .map(|(wallet, ask)| {
                let (tx, rx) = watch::channel(Progress::Building);
                ((wallet, ask, tx), rx)
            })
            .unzip();
        if let Err(mpsc::error::SendError(Cmd::Swap(legs))) = self.cmd_tx.send(Cmd::Swap(legs)) {
            for (_, _, tx) in legs {
                let _ = tx.send(Progress::Failed {
                    signature: None,
                    why: "the engine stopped".into(),
                });
            }
        }
        rxs
    }

    /// Place each `(wallet, ask)` perp order, all at once: built by
    /// `buildPerp`, read and signed on the device once the trader approves
    /// the one review of them all, sent together. A watch per order follows
    /// it, in the order asked, to its landing: a keeper executes it after.
    pub fn perp(&self, legs: Vec<(Address, PerpAsk)>) -> Vec<PerpWatch> {
        let (legs, watches): (Vec<PerpLeg>, Vec<PerpWatch>) = legs
            .into_iter()
            .map(|(wallet, ask)| {
                let (tx, progress) = watch::channel(Progress::Building);
                let (placed_tx, placed) = watch::channel(None);
                ((wallet, ask, tx, placed_tx), PerpWatch { progress, placed })
            })
            .unzip();
        if let Err(mpsc::error::SendError(Cmd::Perp(legs))) = self.cmd_tx.send(Cmd::Perp(legs)) {
            for (_, _, tx, _) in legs {
                let _ = tx.send(Progress::Failed {
                    signature: None,
                    why: "the engine stopped".into(),
                });
            }
        }
        watches
    }

    /// Send SOL or a token out of `wallet`, or burn a token of it: built on
    /// a fresh blockhash, read and signed on the device once the trader
    /// approves its own review (never skipped), sent, and followed by its
    /// status to the end.
    pub fn send(&self, wallet: Address, ask: SendAsk) -> watch::Receiver<Progress> {
        let (tx, rx) = watch::channel(Progress::Building);
        if let Err(mpsc::error::SendError(Cmd::Send(_, _, tx))) = self.cmd_tx.send(Cmd::Send(wallet, ask, tx)) {
            let _ = tx.send(Progress::Failed {
                signature: None,
                why: "the engine stopped".into(),
            });
        }
        rx
    }

    /// Ask DAD what each wallet did since its `seen_ms` ([`crate::catchup`]):
    /// `Running` until every wallet is answered, or failed.
    pub fn catch_up(&self, asks: Vec<Since>) -> watch::Receiver<CatchUp> {
        let (tx, rx) = watch::channel(CatchUp::Running);
        if let Err(mpsc::error::SendError(Cmd::CatchUp(asks, tx))) = self.cmd_tx.send(Cmd::CatchUp(asks, tx)) {
            let failed = asks
                .into_iter()
                .map(|s| Missed {
                    wallet: s.wallet,
                    error: Some("the engine stopped".into()),
                    ..Missed::default()
                })
                .collect();
            let _ = tx.send(CatchUp::Done(failed));
        }
        rx
    }
}

/// Both sides to `to`, if it is not where they are: another host or key
/// connects them again, and its plan is learned anew, since what the old key
/// was told says nothing of this one.
fn link(shared: &Shared, to: Endpoint) {
    if *shared.endpoint.borrow() == to {
        return;
    }
    shared.http.set_url(Some(to.http_url()));
    shared.http.set_free(to.is_free());
    shared.endpoint.send_replace(to);
    // After the URLs: a call reads the plan's epoch before its URL, so an
    // answer to the old key teaches the new plan nothing.
    shared.plan.reset();
    shared.queries.refresh_all();
    shared.tape.forget_refusals();
}

enum Fetch {
    Market(Address),
    Hub,
}

enum Want {
    /// Fetched now, then every [`WARM_EVERY`].
    Warm(Vec<Address>),
    /// Read now, once: what the free endpoint cannot stream.
    Now(Vec<Address>),
}

const WARM_EVERY: Duration = Duration::from_secs(30);
const ACCOUNT_BATCH: Duration = Duration::from_millis(250);

async fn run(
    shared: Arc<Shared>,
    endpoint_rx: watch::Receiver<Endpoint>,
    watch_rx: watch::Receiver<Vec<Address>>,
    wallets_rx: watch::Receiver<Vec<Address>>,
    tape_rx: watch::Receiver<Vec<Tape>>,
    query_rx: mpsc::UnboundedReceiver<Query>,
    mut cmd_rx: mpsc::UnboundedReceiver<Cmd>,
) {
    let http = shared.http.clone();
    let (fetch_tx, fetch_rx) = mpsc::unbounded_channel::<Fetch>();
    let (want_tx, want_rx) = mpsc::unbounded_channel::<Want>();
    let _ = want_tx.send(Want::Warm(vec![
        Address::new_from_array(dad_wire::consts::CONFIG_PDA),
        dad_token::address::RENT_SYSVAR,
    ]));
    tokio::spawn(fetcher(
        Arc::clone(&shared),
        http.clone(),
        fetch_tx.clone(),
        fetch_rx,
        want_tx.clone(),
    ));
    tokio::spawn(accounts(Arc::clone(&shared), http.clone(), want_rx));
    tokio::spawn(socket(
        Arc::clone(&shared),
        endpoint_rx,
        watch_rx,
        wallets_rx,
        tape_rx,
        fetch_tx,
        want_tx,
    ));
    tokio::spawn(answer(Arc::clone(&shared), http.clone(), query_rx));
    let s = Arc::clone(&shared);
    tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_secs(1));
        loop {
            every.tick().await;
            s.tape.sweep();
        }
    });
    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            Cmd::Swap(legs) => {
                tokio::spawn(swap(Arc::clone(&shared), http.clone(), legs));
            }
            Cmd::Perp(legs) => {
                tokio::spawn(perp(Arc::clone(&shared), http.clone(), legs));
            }
            Cmd::Send(wallet, ask, tx) => {
                tokio::spawn(transfer(Arc::clone(&shared), http.clone(), wallet, ask, tx));
            }
            Cmd::CatchUp(asks, tx) => {
                tokio::spawn(catchup::catch_up(http.clone(), asks, tx));
            }
        }
    }
}

/// The pages' fetches, each on its own task, into the cache.
async fn answer(shared: Arc<Shared>, http: Http, mut rx: mpsc::UnboundedReceiver<Query>) {
    while let Some(q) = rx.recv().await {
        let (shared, http) = (Arc::clone(&shared), http.clone());
        tokio::spawn(async move {
            let r = fetch(&shared, &http, &q).await;
            shared.queries.put(&q, r);
        });
    }
}

async fn fetch(shared: &Shared, http: &Http, q: &Query) -> Result<Answer, String> {
    Ok(match q {
        Query::Board {
            list,
            limit,
            window_secs,
            min_vol_usd,
        } => Answer::Board(http.board(*list, *limit, *window_secs, *min_vol_usd).await?),
        Query::Token(m) => Answer::Market(Box::new(http.token_page(m).await?)),
        Query::Perp(m) => Answer::Market(Box::new(
            http.page(m, &["state", "changes", "volume", "stats", "book"], Some("perp"))
                .await?,
        )),
        Query::Traders(m) => Answer::Market(Box::new(http.page(m, &["traders"], None).await?)),
        Query::Perps => Answer::Markets(http.markets(&[], &[], None).await?),
        Query::Names(ms) => Answer::Markets(http.name_rows(ms).await?),
        Query::Rows { markets, window_secs } => Answer::Markets(
            http.markets(markets, &["token", "state", "changes", "volume"], Some(*window_secs))
                .await?,
        ),
        Query::Trades {
            market,
            wallet,
            kind,
            limit,
        } => Answer::Trades(
            http.trades(market.as_deref(), wallet.as_deref(), *kind, *limit)
                .await?,
        ),
        Query::Candles { market, tf, kind, to_ms, limit } => {
            Answer::Candles(http.candles(market, tf, *limit, *kind, *to_ms).await?)
        }
        Query::Wallet(w) => Answer::Wallet(http.wallet_page(w).await?),
        Query::Lamports(ws) => Answer::Lamports(http.lamports(ws).await?),
        // The accounts one by one: the token stream goes on from them.
        Query::Holdings(w) => {
            let accounts = match http.token_accounts(w).await {
                Ok(a) => a,
                // Free solana.dad does not list an owner's accounts: those
                // of the markets on screen, by address, so a sell sees them.
                Err(e) if http.is_free() && !http.has_own_rpc() => {
                    let mints = shared.watching.lock().unwrap().clone();
                    http.token_accounts_of(w, &mints).await.map_err(|_| e)?
                }
                Err(e) => return Err(e),
            };
            Answer::Holdings(shared.balances.seed(w, accounts))
        }
        Query::Supply(m) => Answer::Supply(http.supply(m).await?),
        Query::Links(mint) => Answer::Links(crate::meta::links(mint).await?),
        Query::Logo(logo) => Answer::Logo(crate::meta::logo(logo).await?),
        Query::SolUsd => Answer::Price(http.sol_usd().await?),
    })
}

fn set_error(shared: &Shared, e: impl Into<String>) {
    shared.status.lock().unwrap().last_error = Some(e.into());
}

fn set_sync(shared: &Shared, m: Address, s: MarketSync) {
    let mut st = shared.status.lock().unwrap();
    match st.markets.iter_mut().find(|(k, _)| *k == m) {
        Some(e) => e.1 = s,
        None => st.markets.push((m, s)),
    }
}

// ---------------------------------------------------------------------
// socket
// ---------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq, Hash)]
enum Sub {
    Hub,
    Pools(Address),
    Tape(Tape),
    /// A wallet's lamports (`accountSubscribe`).
    Lamports(Address),
    /// A wallet's accounts of a token program (`programSubscribe`), by its
    /// index in [`TOKEN_PROGRAMS`].
    Tokens(Address, usize),
}

impl Sub {
    /// A wallet's subscriptions.
    fn of_wallet(w: Address) -> [Sub; 3] {
        [Sub::Lamports(w), Sub::Tokens(w, 0), Sub::Tokens(w, 1)]
    }

    /// The method and params that subscribe a wallet's `self`.
    fn wallet_ask(&self) -> Option<(&'static str, Value)> {
        Some(match self {
            Sub::Lamports(w) => ("accountSubscribe", wallets::lamports_params(w)),
            Sub::Tokens(w, p) => ("programSubscribe", wallets::tokens_params(w, TOKEN_PROGRAMS[*p])),
            _ => return None,
        })
    }

    /// The method that ends a wallet's `self`.
    fn wallet_end(&self) -> &'static str {
        match self {
            Sub::Lamports(_) => "accountUnsubscribe",
            _ => "programUnsubscribe",
        }
    }

    fn is_wallet(&self) -> bool {
        matches!(self, Sub::Lamports(_) | Sub::Tokens(..))
    }
}

async fn socket(
    shared: Arc<Shared>,
    mut endpoint_rx: watch::Receiver<Endpoint>,
    mut watch_rx: watch::Receiver<Vec<Address>>,
    mut wallets_rx: watch::Receiver<Vec<Address>>,
    mut tape_rx: watch::Receiver<Vec<Tape>>,
    fetch_tx: mpsc::UnboundedSender<Fetch>,
    want_tx: mpsc::UnboundedSender<Want>,
) {
    use tokio_tungstenite::tungstenite::Error as WsError;
    let mut backoff = Duration::from_millis(500);
    loop {
        // The epoch before the URL, as the HTTP side reads them: a refusal
        // of the old key is not the new one's.
        let epoch = shared.plan.epoch();
        let endpoint = endpoint_rx.borrow_and_update().clone();
        // Free solana.dad has no socket: the markets are asked again over
        // HTTP until another endpoint comes.
        let Some(url) = endpoint.ws_url() else {
            {
                let mut s = shared.status.lock().unwrap();
                s.link = Link::Polled;
                s.ping_ms = None;
            }
            tokio::select! {
                _ = polled(&shared, &mut watch_rx, &tape_rx, &fetch_tx) => {}
                _ = relinked(&mut endpoint_rx, &endpoint) => {}
            }
            backoff = Duration::from_millis(500);
            continue;
        };
        shared.status.lock().unwrap().link = Link::Connecting;
        // Another server or key ends the try, the connection or the wait:
        // the new one is asked at once.
        let connected = tokio::select! {
            r = tokio::time::timeout(SOCKET_CONNECT_WITHIN, tokio_tungstenite::connect_async(url.as_str())) => r,
            _ = relinked(&mut endpoint_rx, &endpoint) => continue,
        };
        let ours = |shared: &Shared| shared.plan.epoch() == epoch;
        // Refused for the plan (the key, its connections, its quota): asked
        // again only after a recheck's wait.
        let (why, plan) = match connected {
            Err(_) => (format!("connect: no answer in {} s", SOCKET_CONNECT_WITHIN.as_secs()), false),
            Ok(Ok((ws, _))) => {
                backoff = Duration::from_millis(500);
                shared.plan.socket_open();
                let why = tokio::select! {
                    why = session(&shared, ws, &mut watch_rx, &mut wallets_rx, &mut tape_rx, &fetch_tx, &want_tx) => why,
                    _ = relinked(&mut endpoint_rx, &endpoint) => "the connection changed".to_string(),
                };
                // No stream holds a balance any more: the pages ask again.
                shared.balances.set_streamed(false);
                let plan = ours(&shared) && shared.plan.socket_refused(None, &why);
                (why, plan)
            }
            Ok(Err(WsError::Http(resp))) => {
                let status = resp.status().as_u16();
                let plan = ours(&shared) && shared.plan.socket_refused(Some(status), "");
                (format!("connect: HTTP {status}"), plan)
            }
            Ok(Err(e)) => (format!("connect: {e}"), false),
        };
        {
            let mut book = shared.book.write().unwrap();
            let t = book.forget_states();
            book.hub_relink();
            wants(&want_tx, t);
        }
        {
            let mut s = shared.status.lock().unwrap();
            s.link = Link::Down(why);
            s.ping_ms = None;
        }
        if *endpoint_rx.borrow() != endpoint {
            backoff = Duration::from_millis(500);
            continue;
        }
        let wait = if plan { RECHECK.min(Duration::from_secs(30)) } else { backoff };
        backoff = (backoff * 2).min(Duration::from_secs(15));
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = relinked(&mut endpoint_rx, &endpoint) => backoff = Duration::from_millis(500),
        }
    }
}

/// How long the socket may take to open.
const SOCKET_CONNECT_WITHIN: Duration = Duration::from_secs(10);
/// How long a socket may stay silent, a ping unanswered, before it is
/// taken for dead: four pings.
const SOCKET_SILENT_WITHIN: Duration = Duration::from_secs(20);

/// Until the connection names another server or key than `at`.
async fn relinked(endpoint_rx: &mut watch::Receiver<Endpoint>, at: &Endpoint) {
    while endpoint_rx.changed().await.is_ok() {
        if *endpoint_rx.borrow_and_update() != *at {
            return;
        }
    }
    // The engine's handle is gone: nothing changes any more.
    std::future::pending::<()>().await
}

/// What the free endpoint answers for a live tape: it has no socket.
pub const FREE_NO_TAPE: &str = "Live feeds need a solana.dad key";
/// How often the free endpoint is asked a watched market's pools: each
/// market at least this far apart.
const POLL_MARKET: Duration = Duration::from_secs(3);
/// How often the free endpoint is asked the hub's snapshot.
const POLL_HUB: Duration = Duration::from_secs(30);

/// Free solana.dad: no socket. The watched markets' snapshots every
/// [`POLL_MARKET`] each (a pool the snapshot moved has its accounts read
/// again), the hub's every [`POLL_HUB`]; every tape refused ([`FREE_NO_TAPE`]), so a
/// swap is followed by its status; the balances asked by the pages. Never
/// returns: the caller ends it when the endpoint changes.
async fn polled(
    shared: &Arc<Shared>,
    watch_rx: &mut watch::Receiver<Vec<Address>>,
    tape_rx: &watch::Receiver<Vec<Tape>>,
    fetch_tx: &mpsc::UnboundedSender<Fetch>,
) {
    shared.balances.set_streamed(false);
    shared.book.write().unwrap().hub_relink();
    let mut hub_at: Option<Instant> = None;
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut asked: HashMap<Address, Instant> = HashMap::new();
    let mut last_market: Option<Instant> = None;
    loop {
        tick.tick().await;
        if hub_at.is_none_or(|at| at.elapsed() >= POLL_HUB) {
            hub_at = Some(Instant::now());
            let _ = fetch_tx.send(Fetch::Hub);
        }
        let watched = watch_rx.borrow_and_update().clone();
        asked.retain(|m, _| watched.contains(m));
        // One market every POLL_MARKET at most, a new one at once, else the
        // least recently asked: the rest of the budget is the pool accounts'
        // and the pages'.
        let fresh = watched.iter().find(|m| !asked.contains_key(*m));
        let due = fresh.or_else(|| {
            if last_market.is_some_and(|at| at.elapsed() < POLL_MARKET) {
                return None;
            }
            watched
                .iter()
                .filter(|m| asked.get(*m).is_none_or(|at| at.elapsed() >= POLL_MARKET))
                .min_by_key(|m| asked.get(*m).copied())
        });
        if let Some(m) = due.copied() {
            if !asked.contains_key(&m) {
                set_sync(shared, m, MarketSync::Fetching);
            }
            asked.insert(m, Instant::now());
            last_market = Some(Instant::now());
            let _ = fetch_tx.send(Fetch::Market(m));
        }
        // A copy: the log's lock is taken inside the watch's by `sweep`.
        let tapes = tape_rx.borrow().clone();
        for t in tapes.iter() {
            if shared.tape.refusal(t).is_none() {
                shared.tape.refuse(t, FREE_NO_TAPE.into());
            }
        }
    }
}

/// One connection, until it ends; the reason.
async fn session<S>(
    shared: &Arc<Shared>,
    ws: tokio_tungstenite::WebSocketStream<S>,
    watch_rx: &mut watch::Receiver<Vec<Address>>,
    wallets_rx: &mut watch::Receiver<Vec<Address>>,
    tape_rx: &mut watch::Receiver<Vec<Tape>>,
    fetch_tx: &mpsc::UnboundedSender<Fetch>,
    want_tx: &mpsc::UnboundedSender<Want>,
) -> String
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (mut sink, mut stream) = ws.split();
    let mut next_id: u64 = 1;
    // request id → what it subscribes; subscription id → what it is.
    let mut asked: HashMap<u64, Sub> = HashMap::new();
    let mut subs: HashMap<u64, Sub> = HashMap::new();
    let mut held: HashMap<Address, u64> = HashMap::new();
    let mut taped: HashMap<Tape, u64> = HashMap::new();
    // The wallets' subscriptions held: `Sub::of_wallet` -> subscription id.
    let mut streams: HashMap<Sub, u64> = HashMap::new();

    macro_rules! send {
        ($method:expr, $params:expr) => {{
            let id = next_id;
            next_id += 1;
            let body = json!({"jsonrpc": "2.0", "id": id, "method": $method, "params": $params});
            if let Err(e) = sink.send(Message::text(body.to_string())).await {
                return format!("send: {e}");
            }
            id
        }};
    }

    shared.book.write().unwrap().hub_relink();
    let id = send!("hubSubscribe", json!({}));
    asked.insert(id, Sub::Hub);
    let watched = watch_rx.borrow_and_update().clone();
    for m in watched {
        let id = send!("poolSubscribe", json!({"mints": [m.to_string()], "closure": "always"}));
        asked.insert(id, Sub::Pools(m));
        set_sync(shared, m, MarketSync::Fetching);
    }
    let tapes = tape_rx.borrow_and_update().clone();
    for t in tapes {
        if shared.tape.refused_within(&t, RECHECK) {
            continue;
        }
        let id = send!(t.method(), t.params());
        asked.insert(id, Sub::Tape(t));
    }
    let wallets = wallets_rx.borrow_and_update().clone();
    for s in wallets.into_iter().flat_map(Sub::of_wallet) {
        let Some((method, params)) = s.wallet_ask() else { continue };
        let id = send!(method, params);
        asked.insert(id, s);
    }
    shared.status.lock().unwrap().link = Link::Live;

    // The first ping goes at once, so the badge has a number early.
    let mut ping = tokio::time::interval(Duration::from_secs(5));
    let mut pinged: Option<Instant> = None;
    let mut heard = Instant::now();
    loop {
        tokio::select! {
            msg = stream.next() => {
                heard = Instant::now();
                let text = match msg {
                    None => return "closed".into(),
                    Some(Err(e)) => return format!("read: {e}"),
                    Some(Ok(Message::Text(t))) => t,
                    Some(Ok(Message::Close(c))) => {
                        return c.map_or("closed".into(), |c| format!("closed: {} {}", c.code, c.reason));
                    }
                    Some(Ok(Message::Pong(_))) => {
                        if let Some(at) = pinged.take() {
                            let ms = at.elapsed().as_millis().min(u32::MAX as u128) as u32;
                            shared.status.lock().unwrap().ping_ms = Some(ms);
                        }
                        continue;
                    }
                    Some(Ok(_)) => continue,
                };
                let Ok(v) = serde_json::from_str::<Incoming<'_>>(text.as_str()) else {
                    continue;
                };
                // An ack, or a refusal.
                if let Some(id) = v.id {
                    let Some(what) = asked.remove(&id) else { continue };
                    if let Some(e) = &v.error {
                        match what {
                            // The plan's tape caps, a method it does not
                            // sell: the page says so, and it is not asked
                            // again before a recheck.
                            Sub::Tape(t) => shared.tape.refuse(&t, shared.plan.tape_refused(e)),
                            Sub::Pools(m) => {
                                set_error(shared, format!("subscribe: {e}"));
                                set_sync(shared, m, MarketSync::Failed(e.to_string()));
                            }
                            Sub::Hub => set_error(shared, format!("subscribe: {e}")),
                            // The pages ask the balances again, as they did
                            // before the streams.
                            Sub::Lamports(_) | Sub::Tokens(..) => {
                                set_error(shared, format!("balance stream: {e}"));
                                shared.balances.set_streamed(false);
                            }
                        }
                        continue;
                    }
                    let Some(sub) = v.result.and_then(|r| serde_json::from_str::<u64>(r.get()).ok()) else { continue };
                    match &what {
                        Sub::Hub => { let _ = fetch_tx.send(Fetch::Hub); }
                        Sub::Pools(m) => {
                            held.insert(*m, sub);
                            let _ = fetch_tx.send(Fetch::Market(*m));
                        }
                        Sub::Tape(t) => {
                            // Ended while its ack was on the way.
                            if !tape_rx.borrow().contains(t) {
                                send!(unsubscribe(t.method()), json!([sub]));
                                continue;
                            }
                            shared.tape.held(t);
                            taped.insert(t.clone(), sub);
                        }
                        Sub::Lamports(w) | Sub::Tokens(w, _) => {
                            // Not followed any more while its ack was on the way.
                            if !wallets_rx.borrow().contains(w) {
                                send!(what.wallet_end(), json!([sub]));
                                continue;
                            }
                            streams.insert(what.clone(), sub);
                            // What changed before the stream is in no
                            // notification: fetched once, at the next read.
                            refresh_balance(shared, &what);
                            let all = wallets_rx
                                .borrow()
                                .iter()
                                .all(|w| Sub::of_wallet(*w).iter().all(|s| streams.contains_key(s)));
                            shared.balances.set_streamed(all);
                        }
                    }
                    subs.insert(sub, what);
                    continue;
                }
                let params = v.params.unwrap_or_default();
                let sub = params.subscription.and_then(|s| subs.get(&s).cloned());
                let result = params.result.map_or("", RawValue::get);
                if let Some(Sub::Tape(t)) = &sub {
                    let e = serde_json::from_str::<Value>(result).ok();
                    if let Some(e) = e.as_ref().and_then(TapeEvent::parse) {
                        shared.tape.push(t, e);
                    }
                    continue;
                }
                match v.method.as_deref().unwrap_or_default() {
                    "poolNotification" => {
                        let Ok(frames) = serde_json::from_str::<Frames>(result) else { continue };
                        pool_frames(shared, frames, sub, fetch_tx, want_tx, &held);
                    }
                    "hubNotification" => {
                        let Ok(f) = serde_json::from_str(result) else { continue };
                        let applied = shared.book.write().unwrap().hub_frame(f);
                        match applied {
                            Ok(t) => wants(want_tx, t),
                            Err(e) => {
                                set_error(shared, format!("hub: {e}"));
                                let _ = fetch_tx.send(Fetch::Hub);
                            }
                        }
                    }
                    "accountNotification" => {
                        let Some(Sub::Lamports(w)) = sub else { continue };
                        let r = serde_json::from_str::<Value>(result).ok();
                        let Some(l) = r.as_ref().and_then(wallets::notified_lamports) else { continue };
                        lamports_now(shared, &w.to_string(), l);
                    }
                    "programNotification" => {
                        let Some(Sub::Tokens(w, _)) = sub else { continue };
                        let Ok(r) = serde_json::from_str::<Value>(result) else { continue };
                        let Some((key, a)) = r.get("value").and_then(wallets::parse_token_account) else { continue };
                        let w = w.to_string();
                        if let Some(h) = shared.balances.account(&w, key, a) {
                            let q = Query::Holdings(w);
                            shared.queries.update(|k, _| (*k == q).then(|| Answer::Holdings(h.clone())));
                        }
                    }
                    "dadGapNotification" => match sub {
                        Some(Sub::Pools(m)) => { let _ = fetch_tx.send(Fetch::Market(m)); }
                        Some(Sub::Hub) => {
                            shared.book.write().unwrap().hub_relink();
                            let _ = fetch_tx.send(Fetch::Hub);
                        }
                        // A hole in a balance's stream: fetched again.
                        Some(s @ (Sub::Lamports(_) | Sub::Tokens(..))) => refresh_balance(shared, &s),
                        Some(Sub::Tape(_)) | None => {}
                    },
                    _ => {}
                }
            }
            changed = tape_rx.changed() => {
                if changed.is_err() {
                    return "the engine stopped".into();
                }
                let want: Vec<Tape> = tape_rx.borrow_and_update().clone();
                let gone: Vec<Tape> = taped.keys().filter(|t| !want.contains(t)).cloned().collect();
                for t in gone {
                    if let Some(sub) = taped.remove(&t) {
                        subs.remove(&sub);
                        send!(unsubscribe(t.method()), json!([sub]));
                    }
                }
                let asking: Vec<Tape> = asked
                    .values()
                    .filter_map(|s| match s { Sub::Tape(t) => Some(t.clone()), _ => None })
                    .collect();
                for t in want {
                    if taped.contains_key(&t) || asking.contains(&t) || shared.tape.refused_within(&t, RECHECK) {
                        continue;
                    }
                    let id = send!(t.method(), t.params());
                    asked.insert(id, Sub::Tape(t));
                }
            }
            changed = watch_rx.changed() => {
                if changed.is_err() {
                    return "the engine stopped".into();
                }
                let want: HashSet<Address> = watch_rx.borrow_and_update().iter().copied().collect();
                let gone: Vec<Address> = held.keys().filter(|m| !want.contains(m)).copied().collect();
                for m in gone {
                    if let Some(sub) = held.remove(&m) {
                        subs.remove(&sub);
                        send!("poolUnsubscribe", json!([sub]));
                    }
                    shared.status.lock().unwrap().markets.retain(|(k, _)| *k != m);
                }
                let asking: HashSet<Address> = asked
                    .values()
                    .filter_map(|s| match s { Sub::Pools(m) => Some(*m), _ => None })
                    .collect();
                for m in want {
                    if held.contains_key(&m) || asking.contains(&m) {
                        continue;
                    }
                    let id = send!("poolSubscribe", json!({"mints": [m.to_string()], "closure": "always"}));
                    asked.insert(id, Sub::Pools(m));
                    set_sync(shared, m, MarketSync::Fetching);
                }
            }
            changed = wallets_rx.changed() => {
                if changed.is_err() {
                    return "the engine stopped".into();
                }
                let want: Vec<Sub> = wallets_rx.borrow_and_update().iter().flat_map(|w| Sub::of_wallet(*w)).collect();
                let gone: Vec<Sub> = streams.keys().filter(|s| !want.contains(s)).cloned().collect();
                for s in gone {
                    if let Some(sub) = streams.remove(&s) {
                        subs.remove(&sub);
                        send!(s.wallet_end(), json!([sub]));
                    }
                }
                let asking: Vec<Sub> = asked.values().filter(|s| s.is_wallet()).cloned().collect();
                for s in want.iter().filter(|s| !streams.contains_key(s) && !asking.contains(s)) {
                    let Some((method, params)) = s.wallet_ask() else { continue };
                    let id = send!(method, params);
                    asked.insert(id, s.clone());
                }
                shared.balances.set_streamed(want.iter().all(|s| streams.contains_key(s)));
            }
            _ = ping.tick() => {
                let at = Instant::now();
                // A pong owed and nothing else heard for this long: the
                // connection died on the way (a network change, a lost NAT
                // entry) without a close. Asked again, the book from fresh
                // snapshots, rather than shown live while nothing comes.
                if pinged.is_some() && heard.elapsed() >= SOCKET_SILENT_WITHIN {
                    return format!("no answer in {} s", SOCKET_SILENT_WITHIN.as_secs());
                }
                if let Err(e) = sink.send(Message::Ping(Vec::new().into())).await {
                    return format!("ping: {e}");
                }
                // A pong still owed is not replaced: the round trip counts
                // from the first ping it answers.
                pinged.get_or_insert(at);
            }
        }
    }
}

/// A message of the socket, read once: what a notification carries stays
/// text until its own type reads it, with no tree of values in between.
#[derive(Deserialize)]
struct Incoming<'a> {
    id: Option<u64>,
    error: Option<Value>,
    #[serde(borrow)]
    result: Option<&'a RawValue>,
    #[serde(borrow)]
    method: Option<Cow<'a, str>>,
    #[serde(borrow)]
    params: Option<Params<'a>>,
}

#[derive(Deserialize, Default)]
struct Params<'a> {
    subscription: Option<u64>,
    #[serde(borrow)]
    result: Option<&'a RawValue>,
}

/// A wallet's lamports as its stream says them, into every answer that
/// holds them.
fn lamports_now(shared: &Shared, wallet: &str, lamports: u64) {
    shared.queries.update(|q, a| {
        let (Query::Lamports(ws), Answer::Lamports(held)) = (q, a) else { return None };
        let mut held = held.clone();
        let mut changed = false;
        for (w, l) in ws.iter().zip(held.iter_mut()) {
            if w == wallet && *l != Some(lamports) {
                *l = Some(lamports);
                changed = true;
            }
        }
        changed.then_some(Answer::Lamports(held))
    });
}

/// The balance a wallet's stream holds, fetched again at the next read: the
/// stream's start, or a hole in it.
fn refresh_balance(shared: &Shared, s: &Sub) {
    match s {
        Sub::Lamports(w) => {
            let w = w.to_string();
            shared.queries.refresh_where(|q| matches!(q, Query::Lamports(ws) if ws.contains(&w)));
        }
        Sub::Tokens(w, _) => {
            let q = Query::Holdings(w.to_string());
            shared.queries.refresh_where(|k| *k == q);
        }
        _ => {}
    }
}

/// `tradeSubscribe` → `tradeUnsubscribe`.
fn unsubscribe(method: &str) -> String {
    method.replace("Subscribe", "Unsubscribe")
}

fn pool_frames(
    shared: &Shared,
    frames: Frames,
    sub: Option<Sub>,
    fetch_tx: &mpsc::UnboundedSender<Fetch>,
    want_tx: &mpsc::UnboundedSender<Want>,
    held: &HashMap<Address, u64>,
) {
    let mut refetch = false;
    let mut pools = Vec::new();
    {
        let mut book = shared.book.write().unwrap();
        for f in frames.frames {
            match f {
                Frame::Pool(p) => pools.push(*p),
                Frame::Control(c) => match c.kind {
                    Kind::Hello => book.origin = c.origin,
                    Kind::Gap => refetch = true,
                    Kind::Dead => {
                        if let Some(slot) = c.slot {
                            let t = book.dead(slot);
                            wants(want_tx, t);
                            refetch = true;
                        }
                    }
                    _ => {}
                },
            }
        }
        let t = book.apply_frames(&pools);
        wants(want_tx, t);
    }
    if refetch {
        match sub {
            Some(Sub::Pools(m)) => {
                let _ = fetch_tx.send(Fetch::Market(m));
            }
            _ => {
                for m in held.keys() {
                    let _ = fetch_tx.send(Fetch::Market(*m));
                }
            }
        }
    }
}

/// What the book asks to read: the accounts it does not hold, kept fresh,
/// and those a frame made stale, now.
fn wants(want_tx: &mpsc::UnboundedSender<Want>, t: Touched) {
    if !t.wanted.is_empty() {
        let _ = want_tx.send(Want::Warm(t.wanted));
    }
    if !t.stale.is_empty() {
        let _ = want_tx.send(Want::Now(t.stale));
    }
}

// ---------------------------------------------------------------------
// fetcher
// ---------------------------------------------------------------------

/// How many times a market's snapshot is asked again while it is not settled.
const SETTLE_TRIES: u32 = 20;

async fn fetcher(
    shared: Arc<Shared>,
    http: Http,
    fetch_tx: mpsc::UnboundedSender<Fetch>,
    mut fetch_rx: mpsc::UnboundedReceiver<Fetch>,
    want_tx: mpsc::UnboundedSender<Want>,
) {
    let tries: Arc<Mutex<HashMap<Address, u32>>> = Arc::default();
    while let Some(f) = fetch_rx.recv().await {
        let (shared, http, fetch_tx, want_tx, tries) = (
            Arc::clone(&shared),
            http.clone(),
            fetch_tx.clone(),
            want_tx.clone(),
            Arc::clone(&tries),
        );
        tokio::spawn(async move {
            match f {
                Fetch::Market(m) => market(&shared, &http, m, &fetch_tx, &want_tx, &tries).await,
                Fetch::Hub => hub(&shared, &http, &fetch_tx, &want_tx).await,
            }
        });
    }
}

async fn market(
    shared: &Shared,
    http: &Http,
    m: Address,
    fetch_tx: &mpsc::UnboundedSender<Fetch>,
    want_tx: &mpsc::UnboundedSender<Want>,
    tries: &Mutex<HashMap<Address, u32>>,
) {
    let page = match http.market(&m).await {
        Ok(p) => p,
        Err(e) => {
            set_sync(shared, m, MarketSync::Failed(e.clone()));
            set_error(shared, e);
            return;
        }
    };
    let Some(pools) = page.pools else {
        set_sync(shared, m, MarketSync::Failed("no pools section".into()));
        return;
    };
    let (touched, other_region) = {
        let mut book = shared.book.write().unwrap();
        if let Some(sym) = page.token.and_then(|t| t.deploy).map(|d| d.symbol) {
            book.set_symbol(m, sym);
        }
        let t = book.apply_snapshot(&m, &pools);
        let other = book.origin.as_deref().is_some_and(|o| o != pools.origin);
        (t, other)
    };
    rewatch(shared);
    if other_region {
        // The stream and the snapshot of two regions: the snapshot may miss
        // what the stream's region already sent.
        set_error(
            shared,
            format!("snapshot from {}, stream from another region", pools.origin),
        );
    }
    wants(want_tx, touched);
    if pools.settled {
        tries.lock().unwrap().remove(&m);
        set_sync(shared, m, MarketSync::Settled);
        return;
    }
    let why = pools
        .pending
        .first()
        .map_or("pending".to_string(), |p| format!("{} {}", p.reason, p.key));
    set_sync(shared, m, MarketSync::Pending(why));
    let n = {
        let mut t = tries.lock().unwrap();
        let n = t.entry(m).or_insert(0);
        *n += 1;
        *n
    };
    if n <= SETTLE_TRIES {
        let wait = pools.retry_after_ms.unwrap_or(1_000).clamp(250, 5_000);
        tokio::time::sleep(Duration::from_millis(wait)).await;
        let _ = fetch_tx.send(Fetch::Market(m));
    }
}

async fn hub(
    shared: &Shared,
    http: &Http,
    fetch_tx: &mpsc::UnboundedSender<Fetch>,
    want_tx: &mpsc::UnboundedSender<Want>,
) {
    let retry = |ms: u64| {
        let tx = fetch_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            let _ = tx.send(Fetch::Hub);
        });
    };
    match http.hub().await {
        Ok(s) if s.ready => {
            let applied = shared.book.write().unwrap().hub_snapshot(&s);
            match applied {
                Ok(t) => wants(want_tx, t),
                Err(e) => {
                    set_error(shared, format!("hub snapshot: {e}"));
                    retry(1_000);
                }
            }
        }
        Ok(s) => retry(s.retry_after_ms.unwrap_or(1_000).clamp(250, 5_000)),
        Err(e) => {
            set_error(shared, e);
            retry(5_000);
        }
    }
}

// ---------------------------------------------------------------------
// accounts
// ---------------------------------------------------------------------

async fn accounts(shared: Arc<Shared>, http: Http, mut want_rx: mpsc::UnboundedReceiver<Want>) {
    let mut warm: HashSet<Address> = HashSet::new();
    let mut due: HashSet<Address> = HashSet::new();
    let mut last_warm = Instant::now();
    let mut tick = tokio::time::interval(ACCOUNT_BATCH);
    let program_data = Address::new_from_array(dad_wire::consts::PROGRAM_DATA);
    let mut program_bytes: Option<u32> = None;
    let mut program_read: Option<Instant> = None;
    loop {
        tokio::select! {
            w = want_rx.recv() => match w {
                None => return,
                Some(Want::Warm(keys)) => {
                    for k in keys {
                        if warm.insert(k) {
                            due.insert(k);
                        }
                    }
                }
                Some(Want::Now(keys)) => due.extend(keys),
            },
            _ = tick.tick() => {
                if program_read.is_none_or(|at| at.elapsed() >= WARM_EVERY) {
                    program_read = Some(Instant::now());
                    match http.account_len(&program_data).await {
                        Ok(Some(n)) => program_bytes = u32::try_from(n).ok(),
                        Ok(None) => program_bytes = None,
                        Err(e) => {
                            set_error(&shared, e);
                            program_read = None;
                        }
                    }
                }
                if last_warm.elapsed() >= WARM_EVERY {
                    last_warm = Instant::now();
                    due.extend(warm.iter().copied());
                }
                if due.is_empty() {
                    let mut book = shared.book.write().unwrap();
                    book.read_deploy(program_bytes);
                    continue;
                }
                // A call's worth at a time, each into the book as it comes: on
                // the free endpoint a round of every account takes a while,
                // and a refused call costs its own keys only.
                let keys: Vec<Address> = due.drain().collect();
                for chunk in keys.chunks(ACCOUNTS_PER_CALL) {
                    match http.accounts(chunk).await {
                        Ok(got) => {
                            let mut book = shared.book.write().unwrap();
                            let t = book.set_accounts(got);
                            book.read_deploy(program_bytes);
                            for k in t.wanted {
                                if warm.insert(k) {
                                    due.insert(k);
                                }
                            }
                        }
                        Err(e) => {
                            set_error(&shared, e);
                            due.extend(chunk.iter().copied());
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------
// swaps
// ---------------------------------------------------------------------

/// The fee payer's signature in a signed wire, base58: after the count in
/// legacy and v0, the last 64 bytes in v1 (`0x81` first, one signer).
fn signature_of(wire: &[u8]) -> Option<String> {
    let sig = if wire.first() == Some(&0x81) {
        wire.get(wire.len().checked_sub(64)?..)?
    } else {
        wire.get(1..65)?
    };
    Some(bs58::encode(sig).into_string())
}

/// A swap not on the tape yet is sent again this often.
const RESEND_EVERY: Duration = Duration::from_secs(2);
/// On the free endpoint (one call a second, no tape) a sent transaction is
/// looked at this often, and sent again at every other look: a minute of
/// following leaves the pages most of the budget.
const FREE_FOLLOW_EVERY: Duration = Duration::from_secs(3);

/// With the tape, a swap's status is asked at every this many looks: a swap
/// that failed on chain is never on the tape, and would show sent until its
/// blockhash ended.
const STATUS_EVERY_LOOKS: u32 = 2;

/// Whether a status is the chain's last word: failed, or confirmed.
fn settled(st: &crate::rpc::SigStatus) -> bool {
    st.err.is_some() || matches!(st.confirmation_status.as_deref(), Some("confirmed" | "finalized"))
}

/// How often a sent transaction is looked at.
fn follow_every(http: &Http) -> Duration {
    if http.is_free() {
        FREE_FOLLOW_EVERY
    } else {
        RESEND_EVERY
    }
}

/// Whether the `n`th look (from 1) sends the transaction again.
fn resends_at(http: &Http, n: u32) -> bool {
    !http.is_free() || n.is_multiple_of(2)
}
/// A blockhash lives 150 blocks, a minute or more: whether it ended is not
/// asked before this.
const HASH_ASKED_AFTER: Duration = Duration::from_secs(55);
/// A landing is followed this long for a retract: a slot more than 150
/// slots under the tip (~40 s) is never retracted.
const RETRACT_WINDOW: Duration = Duration::from_secs(45);

/// An approval this soon after the blockhash was asked signs a hash that
/// still lives (150 blocks, a minute or more): it is sent without asking.
const HASH_FRESH: Duration = Duration::from_secs(30);

async fn swap(shared: Arc<Shared>, http: Http, legs: Vec<Leg>) {
    let fail = |signature: Option<String>, why: String| Progress::Failed { signature, why };
    let fail_all = |legs: &[(String, Vec<u8>, u64, watch::Sender<Progress>)], why: &str| {
        for (.., tx) in legs {
            let _ = tx.send(fail(None, why.to_string()));
        }
    };
    // The wallets' trades on the tape (`tradeSubscribe {signers}`): where
    // the swaps are seen landing. Held from now, so the socket has it long
    // before the sends.
    let mut signers: Vec<String> = legs.iter().map(|(w, ..)| w.to_string()).collect();
    signers.sort();
    signers.dedup();
    let mine = Tape::Signers(signers);
    let (_, after) = shared.tape.read(&mine, u64::MAX);
    let priority_lamports = shared.cfg.borrow().priority_lamports;
    let hashed = Instant::now();
    let blockhash = match http.blockhash().await {
        Ok(b) => b,
        Err(e) => {
            for (.., tx) in &legs {
                let _ = tx.send(fail(None, e.clone()));
            }
            return;
        }
    };
    // Reuse the wallet inventory for ATA hints and for gathering stray sell
    // tokens. Only token sells need a fresh read when there is no inventory.
    let mut inventories = Vec::with_capacity(legs.len());
    for (user, ask, _) in &legs {
        let wallet = user.to_string();
        inventories.push(match shared.balances.accounts(&wallet) {
            Some(held) => held,
            None if ask.input != crate::WSOL => http.token_accounts(&wallet).await.unwrap_or_default(),
            None => Vec::new(),
        });
    }
    // The wallets' own accounts the legs read (a venue's volume account of
    // the trader), read before the build.
    let reads: Vec<Vec<Address>> = {
        let book = shared.book.read().unwrap();
        legs.iter()
            .map(|(user, ask, _)| route(&book, ask).map(|r| trader_reads(&book, &r, user)).unwrap_or_default())
            .collect()
    };
    let mut trader_accounts = Vec::with_capacity(legs.len());
    for keys in &reads {
        trader_accounts.push(if keys.is_empty() { Vec::new() } else { http.accounts(keys).await.unwrap_or_default() });
    }
    // Every swap routed and built on the same book and the same blockhash.
    let built: Vec<Result<crate::build::Built, String>> = {
        let book = shared.book.read().unwrap();
        legs.iter()
            .zip(&inventories)
            .zip(trader_accounts)
            .map(|(((user, ask, _), accounts), trader_accounts)| {
                let r = route(&book, ask).map_err(|e| format!("no route: {}", e.label()))?;
                let mints = std::iter::once(ask.input).chain(r.steps.iter().map(|s| s.output));
                let a = BuildAsk {
                    user: *user,
                    known: ata_hints(user, mints, accounts),
                    trader_accounts,
                    priority_lamports,
                    version: None,
                    blockhash: blockhash.clone(),
                };
                let b = build(&book, &r, &a).map_err(|e| e.to_string())?;
                let need = match ask.mode {
                    crate::Direction::ExactIn => ask.amount,
                    crate::Direction::ExactOut => u64::MAX,
                };
                let gathered = (ask.input != crate::WSOL)
                    .then(|| Gather::of(user, &ask.input, accounts, need)).flatten();
                match gathered {
                    Some(g) => gather(b, &g, &a),
                    None => Ok(b),
                }
            })
            .collect()
    };
    // The swaps that built: their wallet, bytes, last block, and watch.
    let mut ready = Vec::with_capacity(legs.len());
    for ((user, _, tx), b) in legs.into_iter().zip(built) {
        match b {
            Ok(b) => {
                let _ = tx.send(Progress::Review);
                ready.push((user.to_string(), b.wire, b.last_valid_block_height, tx));
            }
            Err(e) => {
                let _ = tx.send(fail(None, e));
            }
        }
    }
    if ready.is_empty() {
        return;
    }
    // The device reads the bytes itself and waits for the trader: one
    // review of every swap.
    let asked: Vec<(String, Vec<u8>)> = ready.iter().map(|(w, wire, ..)| (w.clone(), wire.clone())).collect();
    let signed = match holding(&shared.tape, &mine, shared.device.sign(asked)).await {
        Ok(s) => s,
        Err(_) => {
            fail_all(&ready, "the device stopped");
            return;
        }
    };
    // An approval that came late signs a blockhash that may have ended. A
    // quick one is not asked about: its swaps go out at once.
    if hashed.elapsed() >= HASH_FRESH {
        if let Ok(h) = http.block_height().await {
            if h > blockhash.last_valid_block_height {
                fail_all(&ready, "expired while waiting for approval");
                return;
            }
        }
    }
    // All sent together, each followed on its own.
    let sends = ready.into_iter().zip(signed).filter_map(|((_, _, last_valid, tx), s)| match s {
        Ok(signed) => Some(send(&shared, &http, &mine, after, hashed, last_valid, signed, tx)),
        Err(e) => {
            let _ = tx.send(fail(None, e.to_string()));
            None
        }
    });
    futures_util::future::join_all(sends).await;
}

/// Send one signed swap and follow it to its end.
#[allow(clippy::too_many_arguments)]
async fn send(
    shared: &Shared,
    http: &Http,
    mine: &Tape,
    after: u64,
    hashed: Instant,
    last_valid: u64,
    signed: Vec<u8>,
    tx: watch::Sender<Progress>,
) {
    let Some((sig, wire)) = send_once(http, &signed, &tx).await else {
        return;
    };
    let sent = Sent {
        sig: &sig,
        wire: &wire,
        hashed,
        last_valid,
    };
    confirm(shared, http, mine, after, &sent, &tx).await;
}

/// A swap on its way: what [`confirm`] follows.
struct Sent<'a> {
    sig: &'a str,
    wire: &'a str,
    /// When its blockhash was asked.
    hashed: Instant,
    last_valid: u64,
}

/// `fut`, with the tape `t` held while it runs: the socket ends a tape
/// nobody reads for a few seconds, and a review can last a minute.
async fn holding<F: std::future::Future>(tape: &TapeLog, t: &Tape, fut: F) -> F::Output {
    tokio::pin!(fut);
    let mut every = tokio::time::interval(Duration::from_secs(2));
    loop {
        tokio::select! {
            out = &mut fut => return out,
            _ = every.tick() => tape.hold(t),
        }
    }
}

/// Follow a sent swap on the wallet's tape, which streams at `processed`:
/// its trade is its landing (the tape carries the transactions that did not
/// fail), a `retract` naming it puts it back on its way (its slot lost; it
/// is sent again, and may come in another slot). Until it lands it is sent
/// again every [`RESEND_EVERY`], and its status is asked at every
/// [`STATUS_EVERY_LOOKS`]th look: the tape says nothing of a transaction that
/// failed, so a failure, or a confirmation the tape missed, ends the follow
/// there. Without the tape (the free endpoint) the status is asked at every
/// look, every [`FREE_FOLLOW_EVERY`], and the swap sent again every other
/// one. Once its blockhash ends the chain is asked once what became of it.
async fn confirm(shared: &Shared, http: &Http, mine: &Tape, mut after: u64, s: &Sent<'_>, tx: &watch::Sender<Progress>) {
    let fail = |why: String| Progress::Failed {
        signature: Some(s.sig.to_string()),
        why,
    };
    let mut wake = shared.tape.wake();
    let mut resend = tokio::time::interval(follow_every(http));
    // Just sent: the first resend is one period away.
    resend.reset();
    let mut looks = 0u32;
    let mut landed: Option<Instant> = None;
    // The first read before any wait: a trade may be in already.
    let mut tick = false;
    loop {
        // Read, it stays held.
        let (events, next) = shared.tape.read(mine, after);
        after = next;
        for e in &events {
            if e.kind == "trade" && e.signature == s.sig {
                // Every leg of a route is a trade of it: the first says it.
                if landed.is_none() {
                    landed = Some(Instant::now());
                    let slot = e.data.get("slot").and_then(Value::as_u64).unwrap_or_default();
                    let _ = tx.send(Progress::Landed {
                        signature: s.sig.to_string(),
                        slot,
                    });
                }
            } else if e.kind == "retract" && retracts(&e.data, s.sig) {
                landed = None;
                let _ = tx.send(Progress::Sent {
                    signature: s.sig.to_string(),
                });
                let _ = http.send(s.wire).await;
            }
        }
        match landed {
            Some(at) if at.elapsed() >= RETRACT_WINDOW => return,
            Some(_) => {}
            None if tick => {
                looks += 1;
                // The plan does not sell the tape: the chain's word, at each
                // look.
                if shared.tape.refusal(mine).is_some() {
                    if let Ok(Some(st)) = http.status(s.sig).await {
                        let _ = tx.send(outcome(s.sig, st));
                        return;
                    }
                } else if looks.is_multiple_of(STATUS_EVERY_LOOKS) {
                    // The tape carries what landed, never what failed: a
                    // swap the chain refused is told by its status, and one
                    // confirmed the tape missed is done.
                    if let Ok(Some(st)) = http.status(s.sig).await {
                        if settled(&st) {
                            let _ = tx.send(outcome(s.sig, st));
                            return;
                        }
                    }
                }
                if s.hashed.elapsed() >= HASH_ASKED_AFTER {
                    if let Ok(h) = http.block_height().await {
                        if h > s.last_valid {
                            let _ = tx.send(match http.status(s.sig).await {
                                Ok(Some(st)) => outcome(s.sig, st),
                                _ => fail("expired: the blockhash ended".into()),
                            });
                            return;
                        }
                    }
                }
                if resends_at(http, looks) {
                    let _ = http.send(s.wire).await;
                }
            }
            None => {}
        }
        tick = tokio::select! {
            r = wake.changed() => {
                if r.is_err() {
                    return;
                }
                false
            }
            _ = resend.tick() => true,
        };
    }
}

// ---------------------------------------------------------------------
// perp orders
// ---------------------------------------------------------------------

/// Build every order on the server, hold what the device reads in each to
/// what was asked, have the device sign them in one review, send them
/// together, follow each by its status: no tape carries a request (a keeper's
/// fill comes later, on the market's).
async fn perp(shared: Arc<Shared>, http: Http, legs: Vec<PerpLeg>) {
    let fail = |why: String| Progress::Failed { signature: None, why };
    let priority_lamports = shared.cfg.borrow().priority_lamports;
    let hashed = Instant::now();
    let builds =
        futures_util::future::join_all(legs.iter().map(|(wallet, ask, ..)| http.build_perp(wallet, ask, priority_lamports))).await;
    let b64 = base64::engine::general_purpose::STANDARD;
    // Each order as the device will read it, whatever its caps: those are
    // the device's to say.
    let caps = Policy { max_priority_lamports: u64::MAX, max_slippage_bps: 10_000 };
    let read: Vec<Result<PerpRead, String>> = legs
        .iter()
        .zip(builds)
        .map(|((wallet, ..), b)| {
            let b = b?;
            let wire = b64.decode(&b.transaction).map_err(|_| "buildPerp: the transaction is not base64")?;
            let read = dad_vault::sign::inspect(&wallet.to_bytes(), &wire, &caps).map_err(|e| e.to_string())?;
            Ok((wire, b, read))
        })
        .collect();
    // The positions a close is a part of or collateral comes out of, for how
    // much.
    let reduced = |o: &PerpOrder| {
        let reads = (o.action.closes() && !o.entire) || o.action == PerpAction::RemoveCollateral;
        o.position.as_ref().filter(|_| reads).and_then(|p| p.parse().ok())
    };
    let positions: Vec<Address> = read.iter().flatten().filter_map(|(.., s)| reduced(s.perp.as_ref()?)).collect();
    let accounts: HashMap<Address, Account> = if positions.is_empty() {
        HashMap::new()
    } else {
        http.accounts(&positions).await.unwrap_or_default().into_iter().collect()
    };
    // SOL's price, live or asked for now: the one the pages keep can be hours
    // old. What needs none does not wait for it.
    let priced = legs.iter().zip(&read).any(|((_, ask, ..), r)| {
        r.as_ref().is_ok_and(|(.., s)| s.perp.as_ref().is_some_and(|o| ask.needs_price(o)))
    });
    let sol_usd = match shared.tape.sol_usd() {
        None if priced => http.sol_usd().await.ok(),
        live => live,
    };
    // The orders that are the ones asked: their wallet, bytes, last block,
    // and watch.
    let mut ready = Vec::with_capacity(legs.len());
    for ((wallet, ask, tx, placed), r) in legs.into_iter().zip(read) {
        let checked = r.and_then(|(wire, b, read)| {
            let position = read.perp.as_ref().and_then(reduced).and_then(|p| match accounts.get(&p)? {
                Account::Present { account, .. } => held(&wallet, account),
                Account::Absent { .. } => None,
            });
            let mark = b.quote.as_ref().map(|q| q.mark.price_usd);
            let known = Known { position, mark, sol_usd };
            let checked = ask.check(&read, known);
            let order = read.perp.ok_or("buildPerp: the transaction is not a perp order")?;
            checked.map_err(|why| ask.told(&order, why))?;
            let closes = ask.closes(&order, known);
            Ok((wire, b, order, closes))
        });
        match checked {
            Ok((wire, b, order, closes)) => {
                let _ = placed.send(Some(Placed {
                    // The device's reading, not the answer's word: a cancel
                    // will name this order.
                    accounts: PerpAccounts { position: order.position, order: Some(order.order) },
                    quote: b.quote,
                    venue_form: b.venue_form,
                    closes,
                }));
                let _ = tx.send(Progress::Review);
                ready.push((wallet.to_string(), wire, b.last_valid_block_height, tx));
            }
            Err(e) => {
                let _ = tx.send(fail(e));
            }
        }
    }
    if ready.is_empty() {
        return;
    }
    let asked: Vec<(String, Vec<u8>)> = ready.iter().map(|(w, wire, ..)| (w.clone(), wire.clone())).collect();
    let Ok(signed) = shared.device.sign(asked).await else {
        for (.., tx) in &ready {
            let _ = tx.send(fail("the device stopped".into()));
        }
        return;
    };
    // A late approval signs blockhashes that may have ended.
    let height = if hashed.elapsed() >= HASH_FRESH { http.block_height().await.ok() } else { None };
    let sends = ready.into_iter().zip(signed).filter_map(|((_, _, last_valid, tx), s)| match s {
        Ok(_) if height.is_some_and(|h| h > last_valid) => {
            let _ = tx.send(fail("expired while waiting for approval".into()));
            None
        }
        Ok(signed) => Some(send_polled(&http, hashed, last_valid, signed, tx)),
        Err(e) => {
            let _ = tx.send(fail(e.to_string()));
            None
        }
    });
    futures_util::future::join_all(sends).await;
}

/// **The first send of a signed transaction**: its signature and its wire
/// in base64 once the node took it, told as sent; `None` once told why
/// not (a wire too short to sign, a node that refused it).
async fn send_once(http: &Http, signed: &[u8], tx: &watch::Sender<Progress>) -> Option<(String, String)> {
    let Some(sig) = signature_of(signed) else {
        let _ = tx.send(Progress::Failed {
            signature: None,
            why: "the signed wire is too short".into(),
        });
        return None;
    };
    let wire = base64::engine::general_purpose::STANDARD.encode(signed);
    if let Err(e) = http.send(&wire).await {
        let _ = tx.send(Progress::Failed {
            signature: Some(sig),
            why: e,
        });
        return None;
    }
    let _ = tx.send(Progress::Sent { signature: sig.clone() });
    Some((sig, wire))
}

/// Send one signed order or send, again every [`RESEND_EVERY`] (on the free
/// endpoint, every other [`FREE_FOLLOW_EVERY`]) until the chain says it is
/// confirmed or failed, or its blockhash ends.
async fn send_polled(http: &Http, hashed: Instant, last_valid: u64, signed: Vec<u8>, tx: watch::Sender<Progress>) {
    let Some((sig, wire)) = send_once(http, &signed, &tx).await else {
        return;
    };
    let mut every = tokio::time::interval(follow_every(http));
    // Just sent: the first look is one period away.
    every.reset();
    let mut looks = 0u32;
    loop {
        every.tick().await;
        looks += 1;
        if let Ok(Some(st)) = http.status(&sig).await {
            if settled(&st) {
                let _ = tx.send(outcome(&sig, st));
                return;
            }
            // Processed: in a block that may still be dropped.
            continue;
        }
        if hashed.elapsed() >= HASH_ASKED_AFTER {
            if let Ok(h) = http.block_height().await {
                if h > last_valid {
                    let _ = tx.send(match http.status(&sig).await {
                        Ok(Some(st)) => outcome(&sig, st),
                        _ => Progress::Failed {
                            signature: Some(sig.clone()),
                            why: "expired: the blockhash ended".into(),
                        },
                    });
                    return;
                }
            }
        }
        if resends_at(http, looks) {
            let _ = http.send(&wire).await;
        }
    }
}

// ---------------------------------------------------------------------
// sends and burns
// ---------------------------------------------------------------------

/// Build the send on a fresh blockhash and the wallet's token accounts, have
/// the device read it and wait for the trader, send it and follow it by its
/// status. A token account it closes says nothing on the stream: once it
/// lands, the wallet's tokens are fetched again.
async fn transfer(shared: Arc<Shared>, http: Http, wallet: Address, ask: SendAsk, tx: watch::Sender<Progress>) {
    let fail = |tx: &watch::Sender<Progress>, why: String| {
        let _ = tx.send(Progress::Failed { signature: None, why });
    };
    let owner = wallet.to_string();
    let priority_lamports = shared.cfg.borrow().priority_lamports;
    let hashed = Instant::now();
    let blockhash = match http.blockhash().await {
        Ok(b) => b,
        Err(e) => return fail(&tx, e),
    };
    let accounts = match ask {
        SendAsk::Sol { .. } => Vec::new(),
        _ => match shared.balances.accounts(&owner) {
            Some(a) => a,
            None => match http.token_accounts(&owner).await {
                Ok(a) => a,
                Err(e) => return fail(&tx, e),
            },
        },
    };
    let wire = match crate::transfer::build(&wallet, &ask, &accounts, &blockhash, priority_lamports) {
        Ok(w) => w,
        Err(e) => return fail(&tx, e),
    };
    let _ = tx.send(Progress::Review);
    let signed = match shared.device.sign_send(owner.clone(), wire).await {
        Ok(mut s) if !s.is_empty() => s.swap_remove(0),
        _ => return fail(&tx, "the device stopped".into()),
    };
    let signed = match signed {
        Ok(s) => s,
        Err(e) => return fail(&tx, e.to_string()),
    };
    // A late approval signs a blockhash that may have ended.
    if hashed.elapsed() >= HASH_FRESH {
        if let Ok(h) = http.block_height().await {
            if h > blockhash.last_valid_block_height {
                return fail(&tx, "expired while waiting for approval".into());
            }
        }
    }
    let end = tx.subscribe();
    send_polled(&http, hashed, blockhash.last_valid_block_height, signed, tx).await;
    if ask.mint().is_some() && matches!(*end.borrow(), Progress::Landed { .. }) {
        shared.queries.refresh(&Query::Holdings(owner));
    }
}

/// A retract's `data` names `sig`.
fn retracts(data: &Value, sig: &str) -> bool {
    data.get("signatures")
        .and_then(Value::as_array)
        .is_some_and(|l| l.iter().any(|x| x.as_str() == Some(sig)))
}

/// What the chain's status says of a swap.
fn outcome(sig: &str, st: crate::rpc::SigStatus) -> Progress {
    match st.err {
        None => Progress::Landed {
            signature: sig.to_string(),
            slot: st.slot,
        },
        Some(e) => Progress::Failed {
            signature: Some(sig.to_string()),
            why: format!("failed on chain: {e}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_or_a_confirmation_is_the_chains_last_word() {
        let st = |confirmation: &str, err: Option<Value>| crate::rpc::SigStatus {
            slot: 1,
            confirmation_status: Some(confirmation.into()),
            err,
        };
        assert!(settled(&st("processed", Some(json!({"InstructionError": [2, {"Custom": 6001}]})))));
        assert!(settled(&st("confirmed", None)) && settled(&st("finalized", None)));
        assert!(!settled(&st("processed", None)), "a processed slot may still be dropped");
    }

    #[test]
    fn the_free_endpoint_follows_a_send_slower_and_resends_every_other_look() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = Http::new("https://node.invalid/".into());
        assert_eq!(follow_every(&http), RESEND_EVERY);
        assert!((1..=4).all(|n| resends_at(&http, n)));
        http.set_free(true);
        assert_eq!(follow_every(&http), FREE_FOLLOW_EVERY);
        let resends: Vec<bool> = (1..=4).map(|n| resends_at(&http, n)).collect();
        assert_eq!(resends, [false, true, false, true]);
    }

    #[test]
    fn a_socket_message_is_read_once_its_frames_left_as_text() {
        let ack: Incoming = serde_json::from_str(r#"{"jsonrpc":"2.0","id":3,"result":17}"#).unwrap();
        assert_eq!((ack.id, ack.result.map(RawValue::get)), (Some(3), Some("17")));

        let refused: Incoming =
            serde_json::from_str(r#"{"jsonrpc":"2.0","id":4,"error":{"code":-32000,"message":"no"}}"#).unwrap();
        assert_eq!(refused.error.unwrap()["message"], "no");

        let note: Incoming = serde_json::from_str(
            r#"{"jsonrpc":"2.0","method":"poolNotification","params":{"subscription":17,"result":{"frames":[]}}}"#,
        )
        .unwrap();
        assert_eq!((note.id, note.method.as_deref()), (None, Some("poolNotification")));
        let params = note.params.unwrap();
        assert_eq!(params.subscription, Some(17));
        let frames: Frames = serde_json::from_str(params.result.unwrap().get()).unwrap();
        assert!(frames.frames.is_empty());

        // A gap says which subscription, and carries nothing.
        let gap: Incoming = serde_json::from_str(
            r#"{"jsonrpc":"2.0","method":"dadGapNotification","params":{"subscription":17}}"#,
        )
        .unwrap();
        let params = gap.params.unwrap();
        assert_eq!((params.subscription, params.result.is_none()), (Some(17), true));
    }

    #[test]
    fn a_retract_names_the_signatures_of_its_slot() {
        let e = TapeEvent::parse(&json!({"type": "retract", "timestamp": "2026-10-03T17:03:01Z",
            "data": {"reason": "abandoned", "signatures": ["33Gn", "4Ewj"], "slot": 452995200}}))
        .unwrap();
        assert_eq!((e.kind.as_str(), e.signature.as_str()), ("retract", ""));
        assert!(retracts(&e.data, "4Ewj"));
        assert!(!retracts(&e.data, "5j7s"));
    }
}
