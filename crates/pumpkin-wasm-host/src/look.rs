//! A module's `mod-server:look/provider` export as the server's
//! [`LookProvider`].

use std::sync::{Arc, Weak};

use pumpkin_core::net::java::play::look::LookProvider;
use pumpkin_wasm_host_common::plugin::WasmPlugin;

/// A loaded look export; v0.2 modules only.
#[cfg(feature = "v0_2")]
pub type Export = pumpkin_wasm_host_v0_2::mod_api::look::Look;
/// A loaded look export; none without the v0.2 host.
#[cfg(not(feature = "v0_2"))]
#[expect(clippy::empty_enums, reason = "no look exports without the v0.2 host")]
pub enum Export {}

/// The provider for `export`, answering as `source`.
#[cfg(feature = "v0_2")]
pub fn provider(plugin: Weak<WasmPlugin>, source: String, export: Export) -> Arc<dyn LookProvider> {
    Arc::new(v0_2::WasmLook {
        plugin,
        source,
        export,
        warned: std::sync::atomic::AtomicBool::new(false),
    })
}

/// The provider for `export`; there are none without the v0.2 host.
#[cfg(not(feature = "v0_2"))]
#[expect(
    clippy::needless_pass_by_value,
    reason = "same signature as the v0.2 build"
)]
pub fn provider(
    _plugin: Weak<WasmPlugin>,
    _source: String,
    export: Export,
) -> Arc<dyn LookProvider> {
    match export {}
}

#[cfg(feature = "v0_2")]
mod v0_2 {
    use std::sync::Weak;
    use std::sync::atomic::{AtomicBool, Ordering};

    use pumpkin_core::net::java::play::look::{Gathered, LookProvider, Target};
    use pumpkin_core::plugin::PluginFuture;
    use pumpkin_wasm_host_common::plugin::WasmPlugin;

    pub struct WasmLook {
        pub plugin: Weak<WasmPlugin>,
        pub source: String,
        pub export: super::Export,
        /// A failed call was logged; later ones stay quiet.
        pub warned: AtomicBool,
    }

    impl LookProvider for WasmLook {
        fn source(&self) -> &str {
            &self.source
        }

        fn gather(&self, player: uuid::Uuid, target: Target) -> PluginFuture<'_, Option<Gathered>> {
            Box::pin(async move {
                let plugin = self.plugin.upgrade()?;
                match self.export.gather(&plugin.store, player, target).await {
                    Ok(gathered) => gathered,
                    Err(error) => {
                        if !self.warned.swap(true, Ordering::Relaxed) {
                            tracing::warn!("{}: look `gather` failed: {error}", self.source);
                        }
                        None
                    }
                }
            })
        }
    }
}
