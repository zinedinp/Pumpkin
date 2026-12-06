//! The zip-mod server API (`mod-server:*@0.2.0`): what a mod's server module
//! has besides the plugin world. Its imports join the plugin linker; its
//! exports are optional and looked up per module.

mod bindings;
pub mod look;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod wit_copy;

pub use bindings::mod_server;

use pumpkin_wasm_host_common::state::PluginHostState;
use wasmtime::component::{HasSelf, Linker};

/// Adds the API's imports (`mod-server:config/config`).
pub fn add_to_linker(linker: &mut Linker<PluginHostState>) -> wasmtime::Result<()> {
    mod_server::config::config::add_to_linker::<_, HasSelf<_>>(linker, |state| state)
}
