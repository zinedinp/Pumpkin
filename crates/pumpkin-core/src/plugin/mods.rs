//! Zip mods run in a mod host beside the plugin manager, not in it: they are not in `plugins/`
//! or in the plugin list, and their server modules start and stop with their mod.

use std::sync::Arc;

use super::BoxFuture;
use crate::server::Server;

/// Prepares the enabled zip mods and runs their server modules. Pumpkin calls it; the host (such
/// as `pumpkin-wasm-host`'s) knows what a mod is.
pub trait ModHost: Send + Sync {
    /// Prepares the mods and registers their blocks and items, before the worlds load (chunks
    /// hold mod block ids). Blocking. An error stops the server's start.
    fn prepare(&self) -> Result<(), String>;

    /// Starts the prepared mods' modules, once, after the plugins loaded.
    fn start<'a>(&'a self, server: &'a Arc<Server>) -> BoxFuture<'a, ()>;

    /// Once per game tick. Must not wait for the modules.
    fn tick(&self, server: &Arc<Server>);

    /// Stops every module, before the plugins unload.
    fn stop<'a>(&'a self, server: &'a Arc<Server>) -> BoxFuture<'a, ()>;
}
