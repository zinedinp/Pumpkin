//! Zip mods run in a mod host beside the plugin manager, not in it: they are not in `plugins/`
//! or in the plugin list, and their server modules start and stop with their mod.

use std::sync::Arc;

use uuid::Uuid;

use super::BoxFuture;
use crate::server::Server;

/// A login plugin query: a channel and its payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoginQuery {
    pub channel: String,
    pub data: Vec<u8>,
}

/// Prepares the enabled zip mods and runs their server modules. Pumpkin calls it; the host (such
/// as `pumpkin-wasm-host`'s) knows what a mod is.
pub trait ModHost: Send + Sync {
    /// Prepares the mods and registers their blocks and items, before the worlds load (chunks
    /// hold mod block ids). Blocking. An error stops the server's start. Runs once: a host
    /// may prepare before [`crate::PumpkinServer::new`] (to upgrade a world with the mods'
    /// blocks known), and later calls give the first result.
    fn prepare(&self) -> Result<(), String>;

    /// Starts the prepared mods' modules, once, after the plugins loaded.
    fn start<'a>(&'a self, server: &'a Arc<Server>) -> BoxFuture<'a, ()>;

    /// Once per game tick. Must not wait for the modules.
    fn tick(&self, server: &Arc<Server>);

    /// Stops every module, before the plugins unload.
    fn stop<'a>(&'a self, server: &'a Arc<Server>) -> BoxFuture<'a, ()>;

    /// What every joining client is asked before its login succeeds, such as whether it runs
    /// the mods; none lets clients in unasked. A vanilla client answers that it did not
    /// understand.
    fn login_query(&self) -> Option<LoginQuery> {
        None
    }

    /// Whether `player`'s client, which gave `answer` to [`Self::login_query`], may join;
    /// `answer` is none when it did not understand the query. The error is the text it is
    /// turned away with. What the host agreed on with a client it lets in stays until the
    /// player leaves, or until [`Self::login_aborted`].
    fn check_login(&self, player: Uuid, answer: Option<&[u8]>) -> Result<(), String> {
        let _ = (player, answer);
        Ok(())
    }

    /// The login of `player`, which [`Self::check_login`] let in, ended before the player
    /// joined.
    fn login_aborted(&self, player: Uuid) {
        let _ = player;
    }
}
