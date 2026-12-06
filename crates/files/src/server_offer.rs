//! Offering to install a language server, once.
//!
//! A file whose language has a server that is not installed says *No
//! language server* in its footer. The first such file of a language also
//! asks, there, whether to install it: one press runs the server's install
//! command in the workspace's terminal. It asks once: the other files of
//! the language do not ask in this run, and nobody is asked again for a
//! month, whatever was answered. A click on *No language server* brings
//! the offer back at any time.
//!
//! When each server was last offered is kept in the setting `lsp.offered`
//! (by the server's name, Unix milliseconds).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};

use ph_store::Store;

const KEY: &str = "lsp.offered";
/// How long before a server is offered again.
const AGAIN_AFTER: i64 = 30 * 24 * 60 * 60 * 1000;

#[derive(Default)]
struct Offers {
    store: Option<Store>,
    /// When each server was last offered.
    offered: HashMap<String, i64>,
    /// The file that shows each server's offer in this run.
    showing: HashMap<&'static str, PathBuf>,
}

static OFFERS: LazyLock<Mutex<Offers>> = LazyLock::new(Mutex::default);

fn offers() -> std::sync::MutexGuard<'static, Offers> {
    OFFERS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

/// Reads when servers were last offered. Call once at start; without it
/// nothing is offered (a file shown outside a workspace, a test).
pub fn init(store: Store) {
    let offered = store.setting::<HashMap<String, i64>>(KEY);
    let mut offers = offers();
    offers.offered = offered;
    offers.store = Some(store);
}

/// Whether `file` is the one to offer `server` now: it is the first of its
/// language to ask in this run, and the server was not offered in the last
/// month. Saying yes notes that it was offered (in the store: not for a
/// render to call).
pub(crate) fn claim(server: &'static str, file: &Path) -> bool {
    let mut offers = offers();
    if offers.store.is_none() {
        return false;
    }
    if let Some(showing) = offers.showing.get(server) {
        return showing == file;
    }
    let at = now();
    if !due(offers.offered.get(server).copied(), at) {
        return false;
    }
    offers.showing.insert(server, file.to_path_buf());
    offers.offered.insert(server.to_string(), at);
    if let Some(store) = &offers.store
        && let Err(err) = store.set_setting(KEY, &offers.offered)
    {
        tracing::warn!("noting that a language server was offered: {err:#}");
    }
    true
}

/// The offer of `server` was answered (installed, or not now): no file
/// shows it any more in this run.
pub(crate) fn answered(server: &'static str) {
    // Kept as shown by no file: `claim` then says no to every file.
    offers().showing.insert(server, PathBuf::new());
}

/// Whether a server last offered at `offered` is offered again at `now`.
fn due(offered: Option<i64>, now: i64) -> bool {
    offered.is_none_or(|offered| now - offered >= AGAIN_AFTER)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_is_offered_once_a_month() {
        let day = 24 * 60 * 60 * 1000;
        assert!(due(None, 0));
        assert!(!due(Some(0), day));
        assert!(!due(Some(0), 29 * day));
        assert!(due(Some(0), 30 * day));
    }
}
