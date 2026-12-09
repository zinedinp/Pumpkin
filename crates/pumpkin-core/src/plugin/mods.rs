//! Zip mods' server modules run in a mod host beside the plugin manager, not in it: they are not
//! in `plugins/` or in the plugin list, and they start and stop with their mod.

use std::sync::Arc;

use super::BoxFuture;
use crate::server::Server;

/// Runs the server modules of the enabled zip mods. Pumpkin calls it; the host (such as
/// `pumpkin-wasm-host`'s) loads the modules and calls them.
pub trait ModHost: Send + Sync {
    /// Loads and starts the modules of `mods`, once, after the plugins loaded.
    fn start<'a>(
        &'a self,
        server: &'a Arc<Server>,
        mods: &'a [pumpkin_mod::PreparedMod],
    ) -> BoxFuture<'a, ()>;

    /// Once per game tick. Must not wait for the modules.
    fn tick(&self, server: &Arc<Server>);

    /// Stops every module, before the plugins unload.
    fn stop<'a>(&'a self, server: &'a Arc<Server>) -> BoxFuture<'a, ()>;
}
