//! **Where the app connects**, set in Settings › Connection: solana.dad
//! free (no key), a solana.dad key, an RPC of the trader's own
//! (`dad_desktop_engine::connection`). Kept in `desktop.json` as `dad`.

use dad_desktop_engine::connection::web_url;
use dad_desktop_engine::Connection;
use gpui_kit::*;

use crate::shell::Desk;

impl Desk {
    /// Another key or RPC: kept, and the engine connects as it says.
    pub fn set_connection(&mut self, connection: Connection, cx: &mut Context<Self>) {
        let connection = connection.clean();
        if connection == self.prefs.dad {
            return;
        }
        self.prefs.set_dad(connection.clone());
        self.engine.set_connection(connection);
        self.plan = self.engine.plan();
        cx.notify();
    }

    /// A web page in the browser: web addresses only.
    pub fn open_link(&self, url: &str, cx: &mut App) {
        if web_url(url) {
            cx.open_url(url);
        }
    }
}
