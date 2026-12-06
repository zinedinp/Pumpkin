//! Real modules on the v0.2 linker: one with the look export, one without.
//!
//! The components are built elsewhere; a test whose component is missing
//! says so and passes. Build them with:
//! - with look: `cargo build --release --target wasm32-wasip3` in
//!   `glance/glance/wasm/server/look` (or set `PUMPKIN_LOOK_WASM`);
//! - without: `cargo build --profile fast -p pumpkin-plugin-api-v0_2
//!   --example sdk_helpers --target wasm32-wasip3` here (or `PUMPKIN_PLAIN_WASM`).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pumpkin_protocol::java::melon_look::Target;
use pumpkin_wasm_host_common::concurrent_store::{
    self, LegacySyncReentry, StoreMode, TokioSpawner,
};
use pumpkin_wasm_host_common::state::PluginHostState;
use wasmtime::component::{Component, Linker};
use wasmtime::{Config, Engine};

use super::look::gathered;
use super::mod_server::look::elements::{Element, Item};
use crate::mod_api::bindings::exports::mod_server::look::provider::Answer;
use crate::{LoadedPlugin, add_to_linker, init_plugin, prepare_plugin};

fn component_path(variable: &str, default: &[&str]) -> Option<PathBuf> {
    let path = std::env::var_os(variable).map_or_else(
        || {
            default.iter().fold(
                Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf(),
                |path, part| path.join(part),
            )
        },
        PathBuf::from,
    );
    if path.exists() {
        Some(path)
    } else {
        // The test harness shows stderr of a test, so the skip stays visible.
        let _ = writeln!(
            std::io::stderr(),
            "skipped: no component at {}",
            path.display()
        );
        None
    }
}

/// The engine and linker the server builds for v0.2 plugins.
fn engine_and_linker() -> (Engine, Linker<PluginHostState>) {
    let mut config = Config::new();
    config.wasm_component_model(true);
    config.wasm_component_model_async(true);
    config.concurrency_support(true);
    config.gc_support(true);
    config.wasm_gc(true);
    config.wasm_exceptions(true);
    config.wasm_function_references(true);
    let engine = Engine::new(&config).expect("engine");
    let mut linker = Linker::new(&engine);
    wasmtime_wasi::p2::add_to_linker_async(&mut linker).expect("wasi p2");
    wasmtime_wasi_http::p2::add_only_http_to_linker_async(&mut linker).expect("wasi-http p2");
    wasmtime_wasi::p3::add_to_linker(&mut linker).expect("wasi p3");
    wasmtime_wasi_http::p3::add_to_linker(&mut linker).expect("wasi-http p3");
    add_to_linker(&mut linker).expect("plugin and mod API");
    (engine, linker)
}

async fn load(path: &Path) -> LoadedPlugin {
    let (engine, linker) = engine_and_linker();
    let component = Component::from_file(&engine, path).expect("component");
    let instance_pre = linker
        .instantiate_pre(&component)
        .expect("imports satisfied");
    let prepared = prepare_plugin(&instance_pre).expect("plugin exports");
    init_plugin(&engine, prepared, &LegacySyncReentry::new(), None)
        .await
        .expect("instantiated")
}

#[tokio::test(flavor = "multi_thread")]
async fn module_with_look_instantiates_and_gathers() {
    let Some(path) = component_path(
        "PUMPKIN_LOOK_WASM",
        &[
            "..",
            "..",
            "..",
            "glance",
            "glance",
            "wasm",
            "server",
            "look",
            "target",
            "wasm32-wasip3",
            "release",
            "look.wasm",
        ],
    ) else {
        return;
    };
    let loaded = load(&path).await;
    let look = loaded.look.expect("the look export is found");
    let store = concurrent_store::start_legacy_store(
        loaded.store,
        LegacySyncReentry::new(),
        Arc::new(TokioSpawner::new(tokio::runtime::Handle::current())),
        StoreMode::Concurrent,
    )
    .await
    .expect("store");
    // Outside a zip mod the config has no `server_contents`, so Glance adds nothing.
    let answer = look
        .gather(&store, uuid::Uuid::nil(), Target::Block([0, 64, 0]))
        .await
        .expect("gather runs");
    assert_eq!(answer, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn module_without_look_instantiates() {
    let Some(path) = component_path(
        "PUMPKIN_PLAIN_WASM",
        &[
            "..",
            "..",
            "target",
            "wasm32-wasip3",
            "fast",
            "examples",
            "sdk_helpers.wasm",
        ],
    ) else {
        return;
    };
    let loaded = load(&path).await;
    assert!(loaded.look.is_none());
    assert_eq!(loaded.metadata.name, "sdk-helpers");
}

#[test]
fn answers_convert_to_the_protocol() {
    let answer = Answer {
        order: 500,
        lines: vec![vec![
            Element::Text(r#"{"translate":"k"}"#.into()),
            Element::Item(Item {
                id: "minecraft:coal".into(),
                count: 7,
            }),
            Element::Space(4),
        ]],
    };
    let gathered = gathered(answer);
    assert_eq!(gathered.order, 500);
    assert_eq!(
        gathered.lines,
        vec![vec![
            pumpkin_protocol::java::melon_look::Element::Text(r#"{"translate":"k"}"#.into()),
            pumpkin_protocol::java::melon_look::Element::Item(
                pumpkin_protocol::java::melon_look::ItemRef {
                    id: "minecraft:coal".into(),
                    count: 7,
                }
            ),
            pumpkin_protocol::java::melon_look::Element::Space(4),
        ]]
    );
}
