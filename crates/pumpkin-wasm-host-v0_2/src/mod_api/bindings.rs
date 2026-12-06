//! Host bindings of the zip-mod server API (`pumpkin-plugin-wit/mod-server`,
//! a copy of pumpkin-mod's `wit/server`), world `look-provider`.

wasmtime::component::bindgen!({
    // Dependency order, as `pumpkin_mod::wit::SERVER_PACKAGES`.
    path: [
        "../pumpkin-plugin-wit/mod-server/config",
        "../pumpkin-plugin-wit/mod-server/look",
        "../pumpkin-plugin-wit/mod-server/module",
    ],
    world: "mod-server:module/look-provider",
    imports: { default: trappable },
    exports: { default: async | store | trappable },
});
