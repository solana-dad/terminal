//! **The perp markets and their collaterals, by name**: what a venue
//! instruction names by its account only.
//!
//! GMTrade writes a price as USD for one atom of the market's index token,
//! and no byte of the order says how many atoms a whole one has: without this
//! table the signer could read neither the market's name nor its trigger. It
//! is GMTrade's own, read from its token map
//! (`7cEiyyEB2VGMtnKLb7Ro7SsJKYZVBZjpS8ihBD8jR938`) and its market accounts.
//! A market that is not here is not signed for: this version could not say
//! what it is.

use dad_token::pda;
use solana_address::Address;

use crate::perp::{GMTRADE_STORE, GM_STORE_ACCOUNT};

/// A GMTrade market.
pub(crate) struct Market {
    pub(crate) name: &'static str,
    /// Its market token: what it is listed under.
    pub(crate) token: &'static str,
    /// The decimals of its index token.
    pub(crate) decimals: u8,
}

/// The market whose account is `account`.
pub(crate) fn gmtrade(account: &[u8; 32]) -> Option<Market> {
    GMTRADE.iter().find_map(|&(name, token, decimals)| {
        let mint = Address::from_str_const(token);
        let seeds: [&[u8]; 3] = [b"market", GM_STORE_ACCOUNT.as_ref(), mint.as_ref()];
        let (derived, _) = pda::find(&seeds, &GMTRADE_STORE)?;
        (derived.to_bytes() == *account).then_some(Market { name, token, decimals })
    })
}

/// The decimals of the index token of the GMTrade market listed under `token`.
pub fn index_decimals(token: &str) -> Option<u8> {
    GMTRADE.iter().find(|m| m.1 == token).map(|m| m.2)
}

/// The name and the decimals of `mint`, when a perp market takes it as
/// collateral.
pub fn collateral(mint: &str) -> Option<(&'static str, u8)> {
    COLLATERALS.iter().find(|(_, m, _)| *m == mint).map(|&(name, _, decimals)| (name, decimals))
}

const COLLATERALS: [(&str, &str, u8); 14] = [
    ("APE", "C1MHyoTJpRTeS9AQCyspNVu2EWAYCZwmJ1jNkEArFP1f", 9),
    ("BOME", "ukHH6c7mMyiWCf1b9pnWe25TSpkDDt3H5pQZgZ74J82", 6),
    ("BONK", "DezXAZ8z7PnrnRJjz3wXBoRgixCa6xjnB7YaB1pPB263", 5),
    ("FARTCOIN", "9BB6NFEcjBCtnNLFko2FqVQBq8HHM13kCyYcdQbgpump", 6),
    ("MELANIA", "FUAfBo2jgks6gB4Z4LfZkqSZgzNucisEHqnNebaRxM1P", 6),
    ("TRUMP", "6p6xgHyF7AeE6TZkSmFsko444wqoP15icUSqi2jfGiPN", 6),
    ("USDC", "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v", 6),
    ("USDT", "Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB", 6),
    ("wBTC", "3NZ9JMVBmGAqocybic2c7LQCJScmgsAZ6vQqTDzcqmJh", 8),
    ("wETH", "7vfCXTUXx5WJV5JADk17DUJ4ksgau7utNKj4b963voxs", 8),
    ("wGMX", "9wX6Qz1Y5YQe71dfnFYFfZYXZhKqjYKQwdqfrRkmYUSX", 9),
    ("WIF", "EKpQGSJtjMFqKZ9KQanSqYXRcF8fBopzLHYxdM65zcjm", 6),
    ("wPUMP", "HTHR6CbWSqrVCB83onNwKKH1W3qpGoKbpqvs9sgK7PEC", 6),
    ("SOL", "So11111111111111111111111111111111111111112", 9),
];

/// The market, its token, its index token's decimals. Where a token has
/// several markets, the name ends with the two tokens of its pool.
const GMTRADE: [(&str, &str, u8); 101] = [
    ("AAPL-PERP", "GRT3cFnBkNNTs89wC9Q9qjU9JmZ6XTgu7fF4KRHgW5iR", 8),
    ("AAVE-PERP", "2dVHXNgzC7vvcsDi89S6crSkX3Y6HzPgZfmWqttEzvmo", 8),
    ("ADA-PERP", "4x3BBE2tx8fFG2V6BjHEWevo3j3jraYWTAHVfKTt31w2", 8),
    ("AMZN-PERP", "DWZHgZPGvvCTSAo1GrrEFsCwtRcxrU4BnTQokMMMN9Qe", 8),
    ("APE-PERP", "3oy9VYvMUh9iPRA4adCdGHJLPg2QUAqxupQZoaFR7vwV", 9),
    ("ARB-PERP", "5PRmYd1WbEb1onzHAqaxevt6vAU2fCRSBeJBqSsMmkEh", 8),
    ("ASTER-PERP · USDC-USDC", "EVDVoXejNDFumTNos8C84nWRTUXPYJqCAdWfei7TwxZC", 8),
    ("ASTER-PERP · USDT-USDT", "EgmB7CeymWucnEmVjpqKoXqTuZfMuxzPf89ZziU2gmPE", 8),
    ("AUD-PERP", "C54H1AwSVGfFUFSwemcnzXTf6ZnWvDrHMnuqVMRXTH97", 8),
    ("AVAX-PERP", "2wxH1sGLH4Rui6Ws4F1nFDHtW3aJDG1fAF3gZVJ7ktwV", 8),
    ("BCH-PERP · USDC-USDC", "7X3EpLG2yW7SzPzz9NYarouQGMsPkYxZJBGEhVkkdXWW", 8),
    ("BCH-PERP · WSOL-USDC", "sWvE7CfFpES3WCbgeM45ZvAXRm34c9ssdf8PEApTqaX", 8),
    ("BNB-PERP · USDC-USDC", "5bi8Ve65rhCjwP2ssmhwTQ7dtfRk5BSo6jYwtrJxkDQH", 8),
    ("BNB-PERP · WSOL-USDC", "J42dzcHkgmzU7MARv7k29TrkKaGQ1j2mTaYjkBkN7pn5", 8),
    ("BOME-PERP · BOME-USDC", "9WTdN24Fm2AjKdMeWZLJwVs8B9dE3NhoajXu9EtWdWC4", 6),
    ("BOME-PERP · USDC-USDC", "5tNb3BpKoU3UsRs2NTmeHeYynyFhQ1bpiaoD5iCrLWSD", 6),
    ("BOME-PERP · WSOL-USDC", "5q5x6DT4viJhTEtiFGkTRyDT9KDmYoGfZF3rERwjV8aV", 6),
    ("BONK-PERP · BONK-USDC", "ZoNHKGC8DUEskqG3T1ut3uL3KYWwb7kZnFmEn8Crqqu", 5),
    ("BONK-PERP · USDC-USDC", "996QqBhGoKfNike6G7aURTEoD7SX6CrJQw6DMnq354Nw", 5),
    ("BONK-PERP · WSOL-USDC", "BvC73rarCMrhEnk3JmqaLntpnrwfUCR5eTrf7HQu6ieg", 5),
    ("BTC-PERP · USDC-USDC", "Dqq58gS1TgRMDouUbdvhhzc51XXTNHG921WLxH9X2eB8", 8),
    ("BTC-PERP · WBTC-USDC", "7RNev94wKusSmFEqo3gvv1d1zMweP6sa2LtjJjroAvym", 8),
    ("BTC-PERP · WBTC-WBTC", "9JMZj2F9EEMLoJTpftpxSHeixoPZXXkbJ9qLH5vhPXWT", 8),
    ("BTC-PERP · WSOL-USDC", "EE889Nsvqkk3A82GXhxbCbpNkM6Fkqdgp8UNv5sZ2qU", 8),
    ("DOGE-PERP · USDC-USDC", "D8VqUfw81UPnreceozYSHbmwdGizk9C4ekV6fXZqr6YJ", 8),
    ("DOGE-PERP · WSOL-USDC", "BjEpsvvjca1cQ6KGaeULn6sp8hPsP7XhRvUhepPX181c", 8),
    ("DOT-PERP", "2Ek8kU98XKeH4ErvQcEGoEf2Q2xqBMEK6bfjanypVeZP", 8),
    ("ENA-PERP", "BgiWpn6fEU3duXEyZN49kHwjxMdazkJi1aZrUQGQkWJn", 8),
    ("ETH-PERP · USDC-USDC", "DAY6Qr1FKgJQFvjJAhFUZUWHzx8UbbbkRmt6G6AYswWG", 8),
    ("ETH-PERP · WETH-USDC", "5KSsaGZebQSAxZcYuzRz5JWCxoYztWYcfTcRBWLCwoMX", 8),
    ("ETH-PERP · WETH-WETH", "AC7iz89CBopxsuzoPU5drW59PB9rZJYpvqaedGxAjFeK", 8),
    ("ETH-PERP · WSOL-USDC", "73mxoziw5uKnrXSAKA693b225r5aru1Sdkn9msXznh4R", 8),
    ("EUR-PERP", "DLX3Aa17ebmyRp6Paxe16wn3QYtNVqdNH9AM9ZKLScfy", 9),
    ("FARTCOIN-PERP · FARTCOIN-USDC", "8qKq3aLMRbck7Q5TiWnkDnTAUc7QZNEHQv2dTagZAT7x", 6),
    ("FARTCOIN-PERP · USDC-USDC", "3t88GTQgD1Dyi4qX1BeW1zpJ1d4g8wXieFeX5VXpCTNo", 6),
    ("FARTCOIN-PERP · WSOL-USDC", "GErzt3fxfuQScQYtaKGGbgNtdk3LWDmKZ1YVZX2L4Tjc", 6),
    ("GBP-PERP", "FNCNNdBKjM2noAsEZsYbTRX2kXT1T4ig1CV2bjXTimAY", 9),
    ("GMX-PERP · WGMX-USDC", "CH7pboF6PnCTAuWZbhC1eLKsX6rjd2UAPG87oqsizxR2", 9),
    ("GMX-PERP · WSOL-USDC", "E6kfBQcdHL3fdWNaydrWViXVtQLTgpxzZicLy98ZNc5v", 9),
    ("GOOGL-PERP", "9vyRjXeJGKgikeQiqbVyL49tXwcMKFNnt5ig3TmsjyKT", 8),
    ("HYPE-PERP", "4GmYJA45W11rQYsWcq3CHvASY199wTQz2LFj8tQBqqWC", 9),
    ("LINK-PERP · USDC-USDC", "EFdTdjGE6hze8RD4XjwmQJRd8CD9Soq3rbPm53dPcMsx", 8),
    ("LINK-PERP · WSOL-USDC", "3pHXv5NsrxwkDdus2e1rTHoaNK9zUUnGwcwg1oeeCGzd", 8),
    ("LIT-PERP", "5MpBQqsNFhuSJL27NAJ8W25TQ8yZVr6PZezjrU74LbMq", 8),
    ("LTC-PERP · USDC-USDC", "5Sv9AETZBdR8JGpe3YMZJKzhvQmnLsAgcrfViJ8y8LB7", 8),
    ("LTC-PERP · WSOL-USDC", "527jUvh7guN8Fip96TeJhKWreeWdcwD9CFFwXG9mTiHQ", 8),
    ("MELANIA-PERP · MELANIA-USDC", "CMjQbzbL6vo7JUkVkCTUhUmuf1ML2sNooJQxJTpweMwc", 6),
    ("MELANIA-PERP · USDC-USDC", "HViSi2W1rwNYc5YtPynHADGLtitrmekpQGoGU561Zpoz", 6),
    ("MELANIA-PERP · WSOL-USDC", "CVYjDJknQnKUNFnuGrj75Lv6Pcm4AAencuYSZkQHQDtL", 6),
    ("META-PERP", "J3wiTkP3rfU23zJQX6sUU2z4iGAopC2kBxgGJMmMoY5M", 8),
    ("MSFT-PERP", "DCfNNYgxCxGUxg9ycQ8T5qHXmPDRt7qA81UGkLha4KWx", 8),
    ("MSTR-PERP", "6LDgChGwztBmUAqqusSv4VnWeAzUrZvewTDvyAaMynD7", 8),
    ("NEAR-PERP", "7p6syvfgMsUmCDjsX9wyBtXUk1zZoMH4WYquS83r1Scm", 9),
    ("NVDA-PERP", "Gi1dxHsgnVLg1JQYqKDWsTfXD9U9GvhPJDg7Has266FL", 8),
    ("NZD-PERP", "EatSc7mNnGBa1VoSq867bZntWJFYFmj51u9X3tCLRLRb", 8),
    ("ONDO-PERP", "31BzkcazjG25MZu9gbm5eezYb3b3ozEuQAvXdyftD7Q1", 8),
    ("PEPE-PERP · USDC-USDC", "4g6FhbTU5gYyqbFSudEsnZ7FgUAb5P9QAogJ6iVM6jYJ", 5),
    ("PEPE-PERP · WSOL-USDC", "BeyjceC5eXoq3pkmdoDHrE2UVwuYamAdXkM9GmphZFhE", 5),
    ("PUMP-PERP · USDC-USDC", "C1d1rAehpY5U79593gB7ne7V4CDErYgAcwpvjSMd3dok", 6),
    ("PUMP-PERP · WPUMP-USDC", "7yA3D8k5FmUb2jY2X8xiygtegybZEiD79BFiwEx1vNAG", 6),
    ("PUMP-PERP · WPUMP-WPUMP", "51jfNY9Wh7aBrLkGVqmuY362CZe8X9w7fysM7VeyKBRg", 6),
    ("QQQ-PERP", "6KTCEqyMG9eErgSkfbe5QTc6eYnPcgJ4bKK63VZWqZWG", 8),
    ("SHIB-PERP", "6kKGHF9tPoXvtyAGUY8mfuRCFXBw61xWfhfS4sSJbXFr", 6),
    ("SOL-PERP · USDC-USDC", "6UU9sF5fryafHDYPcmVcV7ucfnYs6iMVcvb8p7SBQgTc", 9),
    ("SOL-PERP · WSOL-USDC", "BwN2FWixP5JyKjJNyD1YcRKN1XhgvFtnzrPrkfyb4DkW", 9),
    ("SOL-PERP · WSOL-WSOL", "xiLDzynfr7JEoYinAEunZtdz9ubjVAqa5Ap7gJ9y43L", 9),
    ("SPCX-PERP", "5yhCwf9pEbX1t6uevDEgQu2m8q8dPuXi9LUgpPJkTurV", 8),
    ("SPY-PERP", "AxsNWzai8PPMBfVHFZxAZbn9wK24z86ozHkbbZCVtFDh", 8),
    ("SUI-PERP · USDC-USDC", "FWw1tetkZETBz4iyToM7K1VhBMcnQQpHzqbHa1eqkdWe", 9),
    ("SUI-PERP · WSOL-USDC", "2MS6KM17L6JjQfAPfkzjezKre3xKsARdRQVjrdd6Kvmf", 9),
    ("TAO-PERP", "2gYBsHNtxwj6Ydz159frrp7em7rT4KfEnk9a6AXDMyNV", 8),
    ("TON-PERP", "GX3bpUi5WyoJEjNjrLi3wPqV5xD9WcB1hEedLRSooi4H", 9),
    ("TRUMP-PERP · TRUMP-USDC", "Ac2FARLyGz8jdaT97tyHi1fgLFJ1dsbtQGg3YVxrk6q7", 6),
    ("TRUMP-PERP · USDC-USDC", "Eck19AsZP2sqGp4oAkrstTrgUmxjF6nQSQxiiHerweLg", 6),
    ("TRUMP-PERP · WSOL-USDC", "AyCysi8mWtHWs7TLe13tFPCB515kSQHmBqkszpAeEqbK", 6),
    ("TRX-PERP", "4QX94xP34zFJyeTxJQ4oJ4MeWcuRYViCDmxTjwAYN9Vp", 8),
    ("TSLA-PERP", "5vBmHGbDrPqJjLC87d8ZHmgt9YHximo5kEcBSnw3aKXs", 8),
    ("UNI-PERP · USDC-USDC", "6udTz3TdPfKRZQ1GF1L372DkpFoFu4Hz2HSpyjdXrMVr", 8),
    ("UNI-PERP · WSOL-USDC", "6dDEEisqtCL6Wh49gAHtXaoE9NkSKXHvLLuTqLPz9sDM", 8),
    ("USDCAD-PERP", "EERJDS82NSTazRF9jFdCGUTL6tBPg9FXe1yy7jvuS9V7", 9),
    ("USDCHF-PERP", "CF5KBpj9C3ZP4UnRBaaMbKghCyFGoUDVqAVfxu1ikZho", 8),
    ("USDJPY-PERP", "6WAqfHvHPixPNMUUUwK4ZiiUkQXe9X87smprTPR3rPqH", 8),
    ("USDMXN-PERP", "73LP1hqW5fphVvwX2HrwcHfLce1fLRvS1axH4GqVYNCp", 8),
    ("VVV-PERP", "A5wbRLowPh1T3CtD31KN25i6NqW7wk6Kc5fkED3qCLCn", 8),
    ("WIF-PERP · USDC-USDC", "BXcGhms3ZnikNcEzU3ivKZJ8ia2Xn9jV1J6Kn8dUdUUH", 6),
    ("WIF-PERP · WIF-USDC", "4H7wYvhiN3D3uZgt8SXjboKj9bMLdbNX23w3F1GisuvS", 6),
    ("WIF-PERP · WSOL-USDC", "FvuQqxh9MJLDXD1FvDdv5X4HecoTEYHJA5558z8ptim4", 6),
    ("WLD-PERP", "JA3xB9zFPBsWaAeDveLd3ia7maznJdL9qzLP81z5r73Z", 8),
    ("WLFI-PERP", "9uQdTgDAvZgTwPYFGyzTaotAjSZcUKndwhLuzsQt1vto", 6),
    ("WTI-PERP", "ZTn3eszWBDc96ryfYdmDZYd6cuaZ8WxfSCSG8GJnQ8d", 8),
    ("XAG-PERP", "F5EW8CrjYkksMvhm8nWBNY9HepUGLLqcXiq5tRftRPX2", 8),
    ("XAU-PERP", "HCEitzjS88T4x3EpZ14EkrcawbhnZdev48a2nQfwAi37", 8),
    ("XCU-PERP", "J2dWy224HDioMg5TMWd9jganuMGdiigs5YFZ6QkLVBew", 9),
    ("XLM-PERP", "2aGHXNEJAHmsiSVdz5h4stSjnLfohs79iSJdkDdZBs4F", 8),
    ("XMR-PERP", "4X9uP7QX3zqjwQUWJhVznodUYA7RLGquhR2E8WeZeNBk", 8),
    ("XPD-PERP", "94Mpdu745RWL2eBqu1SvuV2HnX9EfFQSGm3uxvfMBmv6", 8),
    ("XPL-PERP", "6D5w1vz5yqLUTXsCpFBUPcZ5AnbHBsgG6XVGpc2ZcttK", 8),
    ("XPT-PERP", "DHtPBDyjAW82GGUV244gZR3TfMtFuYewwQ4qwpPFAsCP", 8),
    ("XRP-PERP · USDC-USDC", "6vUDkCZqCNF2dZnPRHDySDDYvvvVPQGM68qie4cYBQHL", 6),
    ("XRP-PERP · WSOL-USDC", "FVUbre5BEnWKAN5ZxQ6MUgezS1X2ZUecq4HZDDsa1Q6i", 6),
    ("ZEC-PERP", "6RXHXFAXmAkNkgk59b15ycEKxYrdEYB8Sv7WiyUT24vj", 8),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_market_and_collateral_is_named_once() {
        let mut names: Vec<_> = GMTRADE.iter().map(|m| m.0).collect();
        let mut tokens: Vec<_> = GMTRADE.iter().map(|m| m.1).collect();
        for list in [&mut names, &mut tokens] {
            list.sort_unstable();
            list.dedup();
            assert_eq!(list.len(), GMTRADE.len());
        }
        assert_eq!(collateral("So11111111111111111111111111111111111111112"), Some(("SOL", 9)));
        assert_eq!(collateral("11111111111111111111111111111111"), None);
    }

    #[test]
    fn a_market_is_found_by_its_account() {
        let account = crate::keys::decode_address("3M4vW1u8RT3HJSWqgEN1WuiUJZuVjJLQYEWvCHCuk56g").unwrap();
        let m = gmtrade(&account).unwrap();
        assert_eq!((m.name, m.token, m.decimals), ("SOL-PERP · WSOL-USDC", "BwN2FWixP5JyKjJNyD1YcRKN1XhgvFtnzrPrkfyb4DkW", 9));
        assert!(gmtrade(&[7; 32]).is_none());
        assert_eq!((index_decimals(m.token), index_decimals("SOL-PERP")), (Some(9), None));
    }
}
