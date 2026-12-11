//! The zip-mod server API (`mod-server:*@0.3.0`): the worlds a mod's server module exports,
//! run by the mod host apart from plugins. `module` is required, `look-provider` and
//! `channel-handler` optional.

pub mod bindings;
pub mod channels;
mod config;
pub mod look;
pub mod module;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod wit_copy;

pub use bindings::module::mod_server;

use crate::state::PluginHostState;
use wasmtime::component::{HasSelf, Linker};

/// Adds the API's imports (`mod-server:config/config`, `mod-server:channels/channels`).
pub fn add_to_linker(linker: &mut Linker<PluginHostState>) -> wasmtime::Result<()> {
    mod_server::config::config::add_to_linker::<_, HasSelf<_>>(linker, |state| state)?;
    mod_server::channels::types::add_to_linker::<_, HasSelf<_>>(linker, |state| state)?;
    mod_server::channels::channels::add_to_linker::<_, HasSelf<_>>(linker, |state| state)
}
