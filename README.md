# Daddy's terminal

A desktop app to trade, track and manage Solana wallets. Native, in Rust
([GPUI](https://www.gpui.rs)), for Windows, macOS and Linux. Everything runs on
your computer: the keys, the route, the transaction and its signature. The
market data comes from [solana.dad](https://solana.dad).

- **Your keys stay here.** Wallets live in an encrypted vault file
  (Argon2id + ChaCha20-Poly1305). A signing device inside the app reads every
  transaction itself and signs only what you approve on its review, the way a
  hardware wallet does. It refuses any platform fee, referral or third-party
  recipient: 0 platform fees.
- **Routed and built locally.** Quotes and swaps are computed on this machine,
  on a book of pools kept from solana.dad's streams, with the same route and
  build code solana.dad's servers use.
- **Multi-wallet.** Trade with one wallet or many at once, each with its own
  amount or a share of what it holds; one review for all of them.
- **Markets.** Monitor (new launches, about to migrate, migrated), Discover
  (movers), a token's desk with its chart, trades and top traders, perpetuals
  (Jupiter Perps and others), a portfolio of every wallet, and a Tracker that
  follows any wallet's trades, perps and launches.
- **Send, receive, burn**, each on its own review.

## Build and run

You need Rust (the version in `Cargo.toml`'s `rust-version` or newer, from
[rustup](https://rustup.rs)) and git.

```sh
git clone https://github.com/solana-dad/terminal
cd terminal
cargo run --release -p dad-desktop
```

The binary is `target/release/terminal` (`terminal.exe` on Windows).
Cargo fetches the route search, the venues and the transaction build from
[solana-dad/router](https://github.com/solana-dad/router), at the revision
`Cargo.toml` pins.

System packages for the window:

- **Linux** (Debian/Ubuntu): `sudo apt install build-essential pkg-config libfontconfig-dev libfreetype-dev libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev libx11-xcb-dev libwayland-dev libvulkan1`
  and a Vulkan driver (`mesa-vulkan-drivers`).
- **macOS**: Xcode's command line tools (`xcode-select --install`).
- **Windows**: Visual Studio's C++ build tools.

## Connecting

Out of the box the app reads solana.dad's **free** endpoint: no key, no
sign-up. It is HTTP only and allows one call a second per address, so the app
asks the markets on screen again every few seconds instead of streaming them,
routes on each market's deepest pools, and the live feeds (the tape, the
Tracker) are off. Quotes, swaps, sends and
every page work; without your own RPC, the holdings list only the tokens of
the markets you have open.

In **Settings › Connection**:

- **solana.dad key**: a key from [solana.dad](https://solana.dad) connects to
  `rpc.solana.dad` with every stream (pools, hub, tape, balances) at your
  plan's rates. This is the full-speed mode. Clear the key to go back to free.
- **Your RPC** (optional, either way): any Solana RPC endpoint of yours. The
  standard calls go there: sending transactions and their status, the
  blockhash, balances and accounts. solana.dad's own methods (markets, the
  book, trades, charts) always go to solana.dad.

## Your data

Everything is in the app's data directory: `%APPDATA%\solana-dad-terminal`,
`~/Library/Application Support/solana-dad-terminal`, or
`$XDG_DATA_HOME/solana-dad-terminal` (`~/.local/share/solana-dad-terminal`).
The app was called solana-ui before: at its first start, a `solana-ui` folder
in the same place (or one of the app's older names) becomes this one, moved
whole, so the vault, the settings and the tracked wallets carry over.

| File | What it holds |
| --- | --- |
| `vault.json` | Your wallets, encrypted with your password. Back it up. |
| `desktop.json` | Settings: the connection (your solana.dad key and RPC), the signer's caps, the theme, tabs, tracked wallets. In the clear but readable by you alone; it holds no wallet key. A file that does not read is kept beside it as `desktop.unread`; a key or RPC you change or take out in Settings goes from there too. |
| `tracker.json` | What tracked wallets did. |

The vault opens at start: create it on the first run (a password of 8 or
more), unlock it after. It locks itself after 15 minutes away. Another vault
file can be picked at its door or in Settings › Vault.

### The signer

Settings › Signing sets what the signing device accepts: the most priority
fee a swap may bid, the most slippage it may allow, whether each order waits
for your review (on by default), and how swaps are sent (preflight, MEV
protection on solana.dad). A transaction outside those caps is refused
whatever asked for it.

## Workspace

| Crate | Directory | What it is |
| --- | --- | --- |
| `dad-vault` | `vault/` | The signing device: the encrypted wallet file, the signer that reads and signs swaps, perp orders, sends and burns, and the thread that holds the keys |
| `dad-desktop-engine` | `engine/` | The book (pools, accounts, hub), the route, the build, the runtime that keeps them and sends what the device signed, the connection |
| `dad-chart` | `chart/` | The chart: [raze-charts](https://github.com/razedotbot/raze-charts)' financial widget (MIT), ported to Rust |
| `dad-desktop` | `app/` | The window (binary `terminal`) |

Checks:

```sh
cargo test --workspace
cargo clippy --workspace --all-targets --locked -- -D warnings
python3 checks/cleanup.py
```

`checks/cleanup.py` is the cleanup pass: it reports public items nothing
uses, code repeated in two places, notes to self and code left in comments,
dependencies never used, and clippy's lints of slow paths, unstable logic and
pointless code (`checks/cleanup-lints.txt`). `--repeat 3 --crates <a,b>`
runs those crates' tests three times and names a test that fails in some
runs only. A change adds no finding; one kept on purpose goes into
`checks/cleanup-accepted.txt` with its reason.

The engine's examples print what the app does without a window, against the
connection in `desktop.json` (free when it has no key):

```sh
cargo run -p dad-desktop-engine --example quote -- SOL <mint> 100000000
cargo run -p dad-desktop-engine --example snapshot -- SOL <mint> 10000000 <wallet>
```

`snapshot` builds a swap and simulates it (`simulateTransaction`, signature
not checked): nothing is signed or sent.

## License

MIT. See [LICENSE](LICENSE). Geist (OFL) and Lucide icons (ISC) are bundled
under their own licences.
