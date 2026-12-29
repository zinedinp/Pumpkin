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
use pumpkin_core::entity::player::Player;
use pumpkin_core::net::java::JavaClient;
use pumpkin_core::net::java::pending::PendingConnection;
use pumpkin_core::net::{ClientPlatform, GameProfile, PacketRateLimiter, PlayerConfig};
use pumpkin_core::plugin::mods::ModHost;
use pumpkin_core::plugin::player::player_chat::PlayerChatEvent;
use pumpkin_core::server::Server;
use pumpkin_data::packet::clientbound::play::CUSTOM_PAYLOAD;
use pumpkin_mod::channel::{self, Agreed, Field, Packet, Scalar, Sender};
use pumpkin_mod::config::Value;
use pumpkin_mod::proto::look::Element;
use pumpkin_mod::proto::mods::Outcome;
use pumpkin_mod::{Manifest, ModuleKind, PreparedMod, PreparedModule, Side};
use pumpkin_protocol::ConnectionState;
use pumpkin_protocol::ser::NetworkReadExt;
use tokio::io::{AsyncReadExt, DuplexStream};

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
    echoes(&host, &server, id).await;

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

/// A Java player in `server`'s first world, and the other end of its connection.
fn java_player(server: &Arc<Server>) -> (Arc<Player>, DuplexStream) {
    let (transport, peer) = tokio::io::duplex(1 << 16);
    let (read, write) = tokio::io::split(transport);
    let pending = PendingConnection::from_transport(
        Box::new(read),
        Box::new(write),
        ([127, 0, 0, 1], 25565).into(),
        0,
        PacketRateLimiter::new(false, 0.0, 0.0),
        Arc::downgrade(server),
    );
    let profile: GameProfile = serde_json::from_value(serde_json::json!({
        "id": uuid::Uuid::new_v4(),
        "name": "echo",
        "properties": [],
    }))
    .expect("a profile");
    let mut client = JavaClient::from_pending(pending, profile.clone(), PlayerConfig::default());
    client.connection_state.store(ConnectionState::Play);
    client.start_outgoing_packet_task();
    let world = server.worlds.load()[0].clone();
    let player = Arc::new(Player::new(
        Arc::new(ClientPlatform::Java(client)),
        profile,
        PlayerConfig::default(),
        &world,
        pumpkin_util::GameMode::Survival,
    ));
    player.client.set_player(player.clone());
    world
        .add_player(&player)
        .expect("the player joins the world");
    (player, peer)
}

/// The data of the first custom payload on `channel` that reaches `peer`.
async fn payload(peer: &mut DuplexStream, channel: &str) -> Vec<u8> {
    let mut received = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        let read = tokio::time::timeout(Duration::from_secs(10), peer.read(&mut chunk))
            .await
            .expect("the payload arrives")
            .expect("the connection is open");
        assert!(read > 0, "the connection closed");
        received.extend_from_slice(&chunk[..read]);
        let mut rest = received.as_slice();
        // Uncompressed frames: a length, then the packet id and body.
        while let Ok(length) = rest.get_var_int() {
            let Ok(length) = usize::try_from(length.0) else {
                break;
            };
            let Some((mut frame, after)) = rest.split_at_checked(length) else {
                break;
            };
            rest = after;
            if frame.get_var_int().is_ok_and(|id| id.0 == CUSTOM_PAYLOAD.0)
                && frame.get_str().is_ok_and(|name| &*name == channel)
            {
                return frame.to_vec();
            }
        }
    }
}

/// A packet of `counter:echo` from a player who agreed on it with feature `loud` comes back
/// from mod `id`'s module, through its `receive` and `send`.
async fn echoes(host: &WasmModHost, server: &Arc<Server>, id: &str) {
    const ECHO: &str = "counter:echo";
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mod_fixture");
    // The same spec in every test; only its owner, which the host takes from the agreement,
    // differs.
    channel::set_local(channel::load_dir(&fixture, id));
    let spec = channel::find(ECHO).expect("the fixture defines its channel");
    let (player, mut peer) = java_player(server);
    let agreed = Agreed {
        name: ECHO.to_owned(),
        owner: id.to_owned(),
        server_version: spec.version.clone(),
        client_version: spec.version.clone(),
        features: vec!["loud".to_owned()],
    };
    let defined = &host.channels.defined;
    defined.login(
        player.gameprofile.id,
        Outcome {
            channels: vec![agreed],
            ..Outcome::default()
        },
    );
    defined.join(&player);
    let uuid = player.gameprofile.id;
    // A late abort of the same login does not undo a join.
    defined.abort(uuid);
    assert_eq!(defined.players(ECHO), vec![uuid]);
    let loud = spec.feature_bits(&["loud".to_owned()]);
    let fields = vec![
        Field {
            name: "text".to_owned(),
            value: channel::Value::One(Scalar::Text("hello".to_owned())),
        },
        Field {
            name: "volume".to_owned(),
            value: channel::Value::One(Scalar::Unsigned(7)),
        },
    ];
    let ping = Packet {
        name: "ping".to_owned(),
        fields: fields.clone(),
    };
    let data = channel::encode(&spec, &ping, loud, Sender::Client).expect("ping fits the spec");
    defined.on_payload(&player, ECHO, &data);

    let echoed = payload(&mut peer, ECHO).await;
    let mut pong = channel::decode(&spec, &echoed, loud, Sender::Server).expect("a pong");
    pong.fields.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(
        pong,
        Packet {
            name: "pong".to_owned(),
            fields,
        }
    );
    defined.leave(uuid);
    assert!(defined.players(ECHO).is_empty());
}

#[test]
fn a_mod_block_tag_reaches_the_lookups_and_the_tags_packet() {
    use pumpkin_data::Block;
    use pumpkin_data::loaded_tags;
    use pumpkin_data::packet::CURRENT_MC_VERSION;
    use pumpkin_data::tag::{self, Taggable};
    use pumpkin_mod::registry::{BlockSpec, register_block};
    use pumpkin_protocol::ClientPacket;
    use pumpkin_protocol::java::client::config::CUpdateTags;

    let block = register_block(
        "tags_test:ore",
        &BlockSpec {
            tags: vec!["minecraft:mineable/pickaxe".into(), "tags_test:ores".into()],
            ..BlockSpec::default()
        },
    )
    .expect("the block registers");
    let id = block.id.as_u16();
    assert!(block.has_tag(&tag::Block::MINECRAFT_MINEABLE_PICKAXE));
    assert!(block.id.has_tag(tag::Block::MINECRAFT_MINEABLE_PICKAXE));
    assert_eq!(block.is_tagged_with("#mineable/pickaxe"), Some(true));
    assert_eq!(block.is_tagged_with("tags_test:ores"), Some(true));
    assert!(!block.has_tag(&tag::Block::MINECRAFT_MINEABLE_AXE));
    assert!(!Block::STONE.has_tag(&tag::Block::MINECRAFT_MINEABLE_AXE));

    // A data pack load, as on `/reload`, keeps what mods added.
    loaded_tags::load(std::collections::HashMap::new());
    assert!(block.has_tag(&tag::Block::MINECRAFT_MINEABLE_PICKAXE));

    let mut data = Vec::new();
    CUpdateTags::new(&loaded_tags::snapshot())
        .write_packet_data(&mut data, &CURRENT_MC_VERSION)
        .expect("the packet writes");
    let mut read = data.as_slice();
    let mut tags = Vec::new();
    for _ in 0..read.get_var_int().expect("a registry count").0 {
        let of_blocks = &*read.get_str().expect("a registry") == "minecraft:block";
        for _ in 0..read.get_var_int().expect("a tag count").0 {
            let name = read.get_str().expect("a tag name");
            let ids = (0..read.get_var_int().expect("an id count").0)
                .map(|_| read.get_var_int().expect("an id").0)
                .collect::<Vec<_>>();
            if of_blocks {
                tags.push((name, ids));
            }
        }
    }
    assert!(read.is_empty(), "nothing after the tags");
    let members = |name: &str| {
        tags.iter()
            .find(|(tag, _)| &**tag == name)
            .map(|(_, ids)| ids.clone())
    };
    let pickaxe = members("minecraft:mineable/pickaxe").expect("vanilla's tag is sent");
    assert!(pickaxe.contains(&i32::from(id)), "with the mod block");
    let stone = i32::from(Block::STONE.id.as_u16());
    assert!(pickaxe.contains(&stone), "and vanilla's members");
    assert_eq!(members("tags_test:ores"), Some(vec![i32::from(id)]));
    assert_eq!(
        tags.iter()
            .filter(|(tag, _)| &**tag == "minecraft:mineable/pickaxe")
            .count(),
        1,
        "a vanilla tag a mod adds to is sent once"
    );
}
