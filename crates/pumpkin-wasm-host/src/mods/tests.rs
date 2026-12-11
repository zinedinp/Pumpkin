//! The mod host with the test module of `tests/mod_fixture`, built four ways by its `build.sh`
//! (Wasm and native, each without and with the plugin API). A test whose build is missing passes
//! with a note on stderr (`--nocapture` shows it). Each test uses its own mod id and build: a
//! native library loads once per process.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::channels::look::Target;
use crate::concurrent_store::LegacySyncReentry;
use pumpkin_core::plugin::mods::ModHost;
use pumpkin_core::plugin::player::player_chat::PlayerChatEvent;
use pumpkin_core::server::Server;
use pumpkin_mod::config::Value;
use pumpkin_mod::proto::look::Element;
use pumpkin_mod::{Manifest, ModuleKind, PreparedMod, PreparedModule, Side};

use super::WasmModHost;

/// A build of the test module, or `None` (with a note) when `build.sh` has not made it.
fn fixture(kind: ModuleKind, plugin: bool) -> Option<PathBuf> {
    let mut path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mod_fixture/target");
    if plugin {
        path.push("plugin");
    }
    match kind {
        ModuleKind::Wasm => path.push("wasm32-wasip3/release/counter.wasm"),
        ModuleKind::Native => path.push(format!(
            "release/{}counter{}",
            std::env::consts::DLL_PREFIX,
            std::env::consts::DLL_SUFFIX
        )),
    }
    if path.exists() {
        Some(path)
    } else {
        // Shown with `--nocapture`.
        let _ = writeln!(
            std::io::stderr(),
            "skipped: no test module at {} (run tests/mod_fixture/build.sh)",
            path.display()
        );
        None
    }
}

/// A server with its world and `mods/` in `dir`.
async fn test_server(dir: &Path) -> Arc<Server> {
    let basic = pumpkin_config::BasicConfiguration {
        default_level_name: dir.join("world").to_string_lossy().into_owned(),
        ..Default::default()
    };
    Server::new(
        basic,
        pumpkin_config::AdvancedConfiguration::default(),
        pumpkin_config::TelemetryConfig::default(),
        pumpkin_core::data::VanillaData::default(),
        Vec::new(),
    )
    .await
    .expect("a fresh world sets up")
}

/// A mod host for the `mods/` in `dir`.
fn test_host(dir: &Path) -> WasmModHost {
    let config = pumpkin_mod::ModsConfig {
        dir: dir.join("mods"),
        ..pumpkin_mod::ModsConfig::default()
    };
    WasmModHost::new(LegacySyncReentry::new(), config)
}

/// Mod `id` with the one server module `counter` at `path`.
fn counter_mod(id: &str, kind: ModuleKind, path: PathBuf) -> PreparedMod {
    let native = if kind == ModuleKind::Native {
        "[provides.native]\nmodules = [\"server/counter\"]\n"
    } else {
        ""
    };
    let manifest = Manifest::parse(&format!(
        "[mod]\nid = \"{id}\"\nversion = \"0.1.0\"\nname = \"Counter\"\nside = \"server\"\n\
         api = 2\npermissions = []\n\n[provides.modules]\nserver = [\"counter\"]\n{native}\n\
         [origin]\nai = \"none\"\nkind = \"original\"\n"
    ))
    .expect("the test manifest is valid");
    PreparedMod {
        manifest,
        zip_path: PathBuf::new(),
        extracted: PathBuf::new(),
        modules: vec![PreparedModule {
            mod_id: id.to_owned(),
            side: Side::Server,
            name: "counter".to_owned(),
            kind,
            path,
        }],
        steps: Vec::new(),
    }
}

/// The text of the look line mod `id` gives, if it gives one.
async fn look_line(host: &WasmModHost, id: &str) -> Option<String> {
    let providers = host.channels.look.list();
    let provider = providers.iter().find(|provider| provider.source() == id)?;
    let gathered = provider
        .gather(uuid::Uuid::nil(), Target::Block([0, 64, 0]))
        .await?;
    match gathered.lines.first()?.first()? {
        Element::Text(text) => Some(text.clone()),
        _ => None,
    }
}

/// Ticks `host` until mod `id`'s look line shows ticks, and returns it.
async fn ticked_line(host: &WasmModHost, server: &Arc<Server>, id: &str) -> String {
    for _ in 0..200 {
        host.tick(server);
        tokio::time::sleep(Duration::from_millis(10)).await;
        let line = look_line(host, id).await.expect("the module answers");
        if !line.starts_with("ticks=0 ") {
            return line;
        }
    }
    panic!("mod {id} never counted a tick");
}

/// Starts mod `id` from `path`, ticks it and checks its config read, then stops it.
async fn runs_and_stops(id: &str, kind: ModuleKind, path: PathBuf, plugin: bool) {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = test_server(dir.path()).await;
    let config = [("greeting".to_owned(), Value::Text("hi".into()))];
    pumpkin_mod::live::publish(id, config.into_iter().collect());

    let host = test_host(dir.path());
    host.start_all(&server, &[counter_mod(id, kind, path)])
        .await;
    assert_eq!(host.running().len(), 1, "the module started");
    assert!(
        server.plugin_manager.active_plugins().is_empty(),
        "it is no plugin"
    );
    assert_eq!(
        server.plugin_manager.has_handlers::<PlayerChatEvent>(),
        plugin,
        "only the plugin API registers a handler"
    );

    let line = ticked_line(&host, &server, id).await;
    assert!(line.ends_with(" greeting=hi"), "config reaches it: {line}");

    host.stop(&server).await;
    assert!(host.running().is_empty());
    assert_eq!(
        look_line(&host, id).await,
        None,
        "its look provider is gone"
    );
    assert!(
        !server.plugin_manager.has_handlers::<PlayerChatEvent>(),
        "its handlers are gone"
    );
    server.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn wasm_module_runs_and_stops() {
    if let Some(path) = fixture(ModuleKind::Wasm, false) {
        runs_and_stops("counter-wasm", ModuleKind::Wasm, path, false).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn native_module_runs_and_stops() {
    if let Some(path) = fixture(ModuleKind::Native, false) {
        runs_and_stops("counter-native", ModuleKind::Native, path, false).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn wasm_module_with_the_plugin_api_runs_and_stops() {
    if let Some(path) = fixture(ModuleKind::Wasm, true) {
        runs_and_stops("counter-wasm-plugin", ModuleKind::Wasm, path, true).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn native_module_with_the_plugin_api_runs_and_stops() {
    if let Some(path) = fixture(ModuleKind::Native, true) {
        runs_and_stops("counter-native-plugin", ModuleKind::Native, path, true).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_init_leaves_the_module_off() {
    let Some(path) = fixture(ModuleKind::Wasm, false) else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let server = test_server(dir.path()).await;
    let id = "counter-fails";
    let config = [("fail_init".to_owned(), Value::Bool(true))];
    pumpkin_mod::live::publish(id, config.into_iter().collect());

    let host = test_host(dir.path());
    host.start_all(&server, &[counter_mod(id, ModuleKind::Wasm, path)])
        .await;
    assert!(host.running().is_empty(), "the module is off");
    assert_eq!(look_line(&host, id).await, None);
    host.tick(&server);
    host.stop(&server).await;
    server.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hanging_wasm_tick_runs_out_of_time() {
    let Some(path) = fixture(ModuleKind::Wasm, false) else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let server = test_server(dir.path()).await;
    let id = "counter-hangs";
    let config = [("hang_tick".to_owned(), Value::Bool(true))];
    pumpkin_mod::live::publish(id, config.into_iter().collect());

    let host = test_host(dir.path());
    host.start_all(&server, &[counter_mod(id, ModuleKind::Wasm, path)])
        .await;
    let running = host.running();
    assert_eq!(running.len(), 1, "init went through");
    host.tick(&server);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !running[0].off.load(Ordering::SeqCst) {
        assert!(
            std::time::Instant::now() < deadline,
            "the hanging tick was not interrupted"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    host.stop(&server).await;
    server.stop();
}
