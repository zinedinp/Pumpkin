//! `melon:movement` ([`pumpkin_mod::proto::movement`]): the server tells a client which custom
//! movement states its mods allow, grants a started one its grace and shows it to the players
//! that see the mover. The states come from [`pumpkin_mod::registry::movement`].

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use pumpkin_core::entity::EntityBase;
use pumpkin_core::entity::player::Player;
use pumpkin_core::server::Server;
use pumpkin_mod::proto::movement::{CHANNEL, MovementPayload};
use pumpkin_mod::registry::movement::{self, MovementSpec};
use pumpkin_protocol::java::client::play::CCustomPayload;
use tracing::debug;

use super::Channels;

/// One player's started states.
#[derive(Default)]
pub(super) struct PlayerMovement {
    /// Per state: the server tick from which it may start again.
    ready_at: HashMap<String, i32>,
}

fn send(player: &Player, payload: &MovementPayload) {
    player.try_send_client_packet(&CCustomPayload::new(CHANNEL, &payload.encode()));
}

/// `Allowed`, to a client that just registered the channel.
pub(super) fn send_allowed(player: &Player) {
    let ids = movement::movements().into_iter().map(|m| m.id).collect();
    send(player, &MovementPayload::Allowed(ids));
}

/// A `melon:movement` payload from `player`'s client.
pub(super) fn on_payload(
    channels: &Channels,
    server: &Arc<Server>,
    player: &Arc<Player>,
    data: &[u8],
) {
    match MovementPayload::decode(data) {
        Ok(MovementPayload::Start { id }) => start(channels, server, player, &id),
        Ok(other) => debug!("{}: unexpected {other:?}", player.gameprofile.name),
        Err(e) => debug!("{}: {e}", player.gameprofile.name),
    }
}

/// `Start`: an allowed state off cooldown gets its grace and is shown.
// TODO(mods): an unknown or cooling-down start is dropped silently; the client keeps moving and
// only the move checks answer. A `Denied` reply would let it stop the state.
fn start(channels: &Channels, server: &Server, player: &Player, id: &str) {
    let Some(spec) = movement::movement(id) else {
        debug!("{} started unknown movement {id}", player.gameprofile.name);
        return;
    };
    let tick = server.tick_count.load(Ordering::Relaxed);
    let cooldown = i32::try_from(spec.cooldown_ticks).unwrap_or(i32::MAX);
    let ready = channels.with(player.gameprofile.id, |p| {
        let ready_at = &mut p.movement.ready_at;
        if ready_at.get(id).is_some_and(|ready| tick < *ready) {
            return false;
        }
        ready_at.insert(spec.id.clone(), tick.saturating_add(cooldown));
        true
    });
    if !ready {
        return;
    }
    grant(player, &spec, tick);
    if spec.broadcast {
        show(channels, player, &spec.id);
    }
}

fn grant(player: &Player, spec: &MovementSpec, tick: i32) {
    let grace = i32::try_from(spec.grace_ticks).unwrap_or(i32::MAX);
    player.grant_move_allowance(tick, grace, spec.extra_speed);
}

/// `Started` to every player that sees `player` and listens.
fn show(channels: &Channels, player: &Player, id: &str) {
    let entity = player.get_entity();
    let world = entity.world.load_full();
    let Some(tracked) = world.entity_tracker.get_tracked_entity(entity.entity_id) else {
        return;
    };
    let payload = MovementPayload::Started {
        entity_id: entity.entity_id,
        id: id.to_owned(),
    };
    for watcher in tracked.watchers() {
        if channels.has_channel(watcher.gameprofile.id, CHANNEL) {
            send(&watcher, &payload);
        }
    }
}
