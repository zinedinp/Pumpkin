//! Melon's plugin channels on the server, as handlers on the player events.
//!
//! `melon:look` gives the look panel's lines, `melon:swap` breaks and places in one step and
//! `melon:movement` allows custom movement states. The payloads are `pumpkin_mod::proto`'s.
//! The channels mods define themselves are in [`defined`].

pub mod defined;
pub mod look;
mod movement;
mod swap;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use pumpkin_core::entity::player::Player;
use pumpkin_core::plugin::api::events::player::player_custom_payload::PlayerCustomPayloadEvent;
use pumpkin_core::plugin::api::events::player::player_join::PlayerJoinEvent;
use pumpkin_core::plugin::api::events::player::player_leave::PlayerLeaveEvent;
use pumpkin_core::plugin::api::events::player::player_register_channel::PlayerRegisterChannelEvent;
use pumpkin_core::plugin::api::events::player::player_unregister_channel::PlayerUnregisterChannelEvent;
use pumpkin_core::plugin::{BoxFuture, EventPriority, EventRwHandler};
use pumpkin_core::server::Server;
use pumpkin_mod::proto;
use uuid::Uuid;

/// The handlers' source in the plugin manager.
pub const SOURCE: &str = "mod:melon";

/// The channels' state: the look providers, what each player's client registered and the
/// mods' own channels.
#[derive(Default)]
pub struct Channels {
    pub look: look::Providers,
    pub defined: defined::Defined,
    players: Mutex<HashMap<Uuid, PlayerChannels>>,
}

/// One player's side of the channels.
#[derive(Default)]
struct PlayerChannels {
    /// The Melon channels its client registered.
    registered: HashSet<&'static str>,
    look: look::PlayerLook,
    movement: movement::PlayerMovement,
}

impl Channels {
    fn players(&self) -> MutexGuard<'_, HashMap<Uuid, PlayerChannels>> {
        self.players.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `f` on `player`'s state.
    fn with<R>(&self, player: Uuid, f: impl FnOnce(&mut PlayerChannels) -> R) -> R {
        f(self.players().entry(player).or_default())
    }

    fn has_channel(&self, player: Uuid, channel: &str) -> bool {
        self.players()
            .get(&player)
            .is_some_and(|p| p.registered.contains(channel))
    }

    /// Adds the handlers to `server`'s plugin manager, under [`SOURCE`].
    pub fn register(self: &Arc<Self>, server: &Server) {
        let handler = Arc::new(Handler(Arc::clone(self)));
        let manager = &server.plugin_manager;
        let source = || Some(SOURCE.to_owned());
        manager.register_blocking::<PlayerCustomPayloadEvent, _>(
            handler.clone(),
            EventPriority::Normal,
            source(),
        );
        manager.register_blocking::<PlayerRegisterChannelEvent, _>(
            handler.clone(),
            EventPriority::Normal,
            source(),
        );
        manager.register_blocking::<PlayerUnregisterChannelEvent, _>(
            handler.clone(),
            EventPriority::Normal,
            source(),
        );
        manager.register_blocking::<PlayerJoinEvent, _>(
            handler.clone(),
            EventPriority::Normal,
            source(),
        );
        manager.register_blocking::<PlayerLeaveEvent, _>(handler, EventPriority::Normal, source());
    }

    /// Takes the handlers off `server`'s plugin manager again.
    pub fn unregister(&self, server: &Server) {
        drop(server.plugin_manager.unregister_handlers(SOURCE));
        self.players().clear();
        self.defined.clear();
    }

    fn on_payload(&self, server: &Arc<Server>, player: &Arc<Player>, channel: &str, data: &[u8]) {
        match channel {
            proto::look::CHANNEL => look::on_payload(self, server, player, data),
            proto::swap::CHANNEL => swap::on_payload(server, player, data),
            proto::movement::CHANNEL => movement::on_payload(self, server, player, data),
            _ => self.defined.on_payload(player, channel, data),
        }
    }

    fn on_register(&self, player: &Player, channel: &str) {
        let Some(channel) = [
            proto::look::CHANNEL,
            proto::swap::CHANNEL,
            proto::movement::CHANNEL,
        ]
        .into_iter()
        .find(|c| *c == channel) else {
            return;
        };
        self.with(player.gameprofile.id, |p| p.registered.insert(channel));
        match channel {
            proto::swap::CHANNEL => swap::accept(player),
            proto::movement::CHANNEL => movement::send_allowed(player),
            _ => {}
        }
    }

    fn on_unregister(&self, player: &Player, channel: &str) {
        if let Some(p) = self.players().get_mut(&player.gameprofile.id) {
            p.registered.retain(|c| *c != channel);
        }
    }
}

struct Handler(Arc<Channels>);

/// One handler type for every event the channels need.
macro_rules! handle {
    ($event:ty, |$channels:ident, $server:ident, $e:ident| $body:expr) => {
        impl EventRwHandler<$event> for Handler {
            fn handle<'a>(
                &'a self,
                $server: &'a Arc<Server>,
                $e: &'a mut $event,
            ) -> BoxFuture<'a, ()> {
                let $channels = &self.0;
                Box::pin(async move { $body })
            }
        }
    };
}

handle!(PlayerCustomPayloadEvent, |channels, server, event| {
    channels.on_payload(server, &event.player, &event.channel, &event.data);
});
handle!(PlayerRegisterChannelEvent, |channels, _server, event| {
    channels.on_register(&event.player, &event.channel);
});
handle!(PlayerUnregisterChannelEvent, |channels, _server, event| {
    channels.on_unregister(&event.player, &event.channel);
});
handle!(PlayerJoinEvent, |channels, _server, event| {
    channels.look.offer_channel(&event.player);
    channels.defined.join(&event.player);
});
handle!(PlayerLeaveEvent, |channels, _server, event| {
    channels.players().remove(&event.player.gameprofile.id);
    channels.defined.leave(event.player.gameprofile.id);
});
