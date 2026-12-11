//! The mod host's test module. It counts its ticks and answers look requests with the count and
//! the config value `greeting`. `init` fails when the config value `fail_init` is true. With the
//! feature `plugin` it also registers a chat handler in `on-load`, and `init` fails unless
//! `on-load` ran first. `tick` never returns when the config value `hang_tick` is true. On the
//! channel `counter:echo` (`data/counter/channels/echo.toml`) it answers a `ping` with a `pong`
//! of the same fields.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use pumpkin_mod_server::channels::{self, Packet};
use pumpkin_mod_server::config::{self, Value};
use pumpkin_mod_server::look::{self, Answer, Element, Request};

static TICKS: AtomicU64 = AtomicU64::new(0);
static LOADED: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct Counter;

impl pumpkin_mod_server::Module for Counter {
    fn init(&mut self) -> Result<(), String> {
        if matches!(config::get("fail_init"), Some(Value::Boolean(true))) {
            return Err("the config asks init to fail".into());
        }
        if cfg!(feature = "plugin") && !LOADED.load(Ordering::SeqCst) {
            return Err("init ran before on-load".into());
        }
        Ok(())
    }

    fn tick(&mut self, _tick: u64) {
        if matches!(config::get("hang_tick"), Some(Value::Boolean(true))) {
            #[allow(clippy::empty_loop)]
            loop {}
        }
        TICKS.fetch_add(1, Ordering::SeqCst);
    }
}

pumpkin_mod_server::register_module!(Counter);

struct Look;

impl look::Provider for Look {
    async fn gather(_request: Request) -> Option<Answer> {
        let greeting = match config::get("greeting") {
            Some(Value::Text(text)) => text,
            _ => "none".into(),
        };
        let ticks = TICKS.load(Ordering::SeqCst);
        Some(Answer {
            order: 0,
            lines: vec![vec![Element::Text(format!(
                "ticks={ticks} greeting={greeting}"
            ))]],
        })
    }
}

pumpkin_mod_server::register_look!(Look);

struct Echo;

impl channels::Handler for Echo {
    async fn receive(player: String, channel: String, packet: Packet) {
        if packet.name == "ping" {
            let pong = Packet {
                name: "pong".into(),
                fields: packet.fields,
            };
            // The host's test sees a missing pong.
            let _ = channels::send(&player, &channel, &pong);
        }
    }
}

pumpkin_mod_server::register_channel_handler!(Echo);

#[cfg(feature = "plugin")]
mod plugin {
    use std::sync::atomic::Ordering;

    use pumpkin_mod_server::plugin::events::{
        EventHandler, EventPriority, EventRef, PlayerChatEvent,
    };
    use pumpkin_mod_server::plugin::server::Server;
    use pumpkin_mod_server::plugin::{Context, Plugin, PluginMetadata, Result, register_plugin};

    struct Chat;

    impl EventHandler<PlayerChatEvent> for Chat {
        async fn handle(&self, _server: Server, _event: EventRef<'_, PlayerChatEvent>) {}
    }

    struct Events;

    impl Plugin for Events {
        fn new() -> Self {
            Self
        }

        fn metadata(&self) -> PluginMetadata {
            PluginMetadata {
                name: "counter-plugin".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                authors: Vec::new(),
                description: env!("CARGO_PKG_DESCRIPTION").into(),
                dependencies: Vec::new(),
                // The host grants the mod's manifest permissions, not these.
                permissions: vec!["sys.env".into()],
            }
        }

        fn on_load(&self, context: Context) -> impl Future<Output = Result<()>> {
            context.register_event_handler::<PlayerChatEvent, _>(
                Chat,
                EventPriority::Normal,
                false,
            );
            super::LOADED.store(true, Ordering::SeqCst);
            std::future::ready(Ok(()))
        }
    }

    register_plugin!(Events);
}
