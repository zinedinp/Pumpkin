//! The zip-mod server API (`mod-server:*@0.3.0`): the worlds a mod's server module exports,
//! run by the mod host apart from plugins. `module` is required, `look-provider` optional.

pub mod bindings;
pub mod look;
pub mod module;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod wit_copy;

pub use bindings::module::mod_server;

use pumpkin_wasm_host_common::state::PluginHostState;
use wasmtime::component::{HasSelf, Linker};

/// Adds the API's imports (`mod-server:config/config`).
pub fn add_to_linker(linker: &mut Linker<PluginHostState>) -> wasmtime::Result<()> {
    mod_server::config::config::add_to_linker::<_, HasSelf<_>>(linker, |state| state)
}
