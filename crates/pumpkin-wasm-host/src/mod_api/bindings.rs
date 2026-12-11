//! Host bindings of the zip-mod server API, one module per world.
//!
//! The WIT is `pumpkin-plugin-wit/mod-server`, a copy of pumpkin-mod's `wit/server`. Each world
//! also has the bindings for native (`cdylib`) modules: `native` (pumpkin-mod's sequential
//! bindgen) calls a module on its own store, one call at a time; `native_concurrent` (Pumpkin's
//! bindgen) calls it on a concurrent store, for a module that also uses the plugin API.

macro_rules! define_world {
    ($world:literal) => {
        wasmtime::component::bindgen!({
            path: "../pumpkin-plugin-wit/mod-server",
            world: $world,
            imports: { default: trappable },
            exports: { default: async | store | trappable },
        });

        pub mod native {
            pumpkin_mod_native::bindgen!({
                path: "../pumpkin-plugin-wit/mod-server",
                world: $world,
                store_data: crate::state::PluginHostState,
                imports: { default: trappable },
            });
        }

        pub mod native_concurrent {
            pumpkin_native_wit::bindgen!({
                path: "../pumpkin-plugin-wit/mod-server",
                world: $world,
                store_data: crate::state::PluginHostState,
                imports: { default: trappable },
            });
        }
    };
}

/// World `module`: the config and channels imports and the `lifecycle` export.
pub mod module {
    define_world!("mod-server:module/module");
}

/// World `look-provider`: the `mod-server:look/provider` export.
pub mod look_provider {
    define_world!("mod-server:module/look-provider");
}

/// World `channel-handler`: the `mod-server:channels/handler` export.
pub mod channel_handler {
    define_world!("mod-server:module/channel-handler");
}
