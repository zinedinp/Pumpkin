//! `melon:look` ([`pumpkin_protocol::java::melon_look`]): the server's lines
//! for Melon's look panel. The server handles the channel; mods add the
//! lines through [`LookProvider`]s.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use pumpkin_protocol::java::client::play::CCustomPayload;
use pumpkin_protocol::java::melon_look::{self, Answer, CHANNEL, Request, VERSION};
pub use pumpkin_protocol::java::melon_look::{Element, ItemRef, Line, Target};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

use crate::entity::player::Player;
use crate::net::java::JavaClient;
use crate::plugin::PluginFuture;
use crate::server::Server;

/// Blocks past the interaction range a target may be, as in Jade's server check.
pub const REACH_SLACK: f64 = 2.0;

/// Adds lines to the look panel; a mod's server module.
pub trait LookProvider: Send + Sync {
    /// The mod id its answers carry as `source`.
    fn source(&self) -> &str;

    /// The lines for `target`, which `player` looks at; none to add nothing.
    fn gather(&self, player: uuid::Uuid, target: Target) -> PluginFuture<'_, Option<Gathered>>;
}

/// One provider's lines.
#[derive(Clone, Debug, PartialEq)]
pub struct Gathered {
    /// Lines sort by it, lowest first.
    pub order: i32,
    pub lines: Vec<Line>,
}

/// One client's side of the channel.
#[derive(Default)]
pub struct LookState {
    /// The client sent a hello of [`VERSION`] or later.
    hello: AtomicBool,
    /// A request is being answered; others wait for the client's next one.
    busy: Arc<AtomicBool>,
}

/// Adds `provider`; the first one makes online clients start asking.
pub fn register_provider(server: &Server, provider: &Arc<dyn LookProvider>) {
    let was_empty = server.look_providers.load().is_empty();
    server.look_providers.rcu(|providers| {
        let mut providers = Vec::clone(providers);
        providers.push(Arc::clone(provider));
        providers
    });
    if was_empty {
        for player in server.get_all_players() {
            offer_channel(&player, server);
        }
    }
}

/// Removes `provider`, by identity.
pub fn unregister_provider(server: &Server, provider: &Arc<dyn LookProvider>) {
    server.look_providers.rcu(|providers| {
        providers
            .iter()
            .filter(|p| !Arc::ptr_eq(p, provider))
            .cloned()
            .collect::<Vec<_>>()
    });
}

/// `minecraft:register` with `melon:look` to a Java player, while any
/// provider is loaded: only then does Melon ask.
pub fn offer_channel(player: &Player, server: &Server) {
    if player.client.java().is_some() && !server.look_providers.load().is_empty() {
        player.try_send_client_packet(&CCustomPayload::new(
            "minecraft:register",
            CHANNEL.as_bytes(),
        ));
    }
}

/// Whether `target` lies within `range` + [`REACH_SLACK`] of `eye`.
#[must_use]
pub fn in_reach(eye: Vector3<f64>, target: Vector3<f64>, range: f64) -> bool {
    let reach = range + REACH_SLACK;
    eye.squared_distance_to_vec(&target) <= reach * reach
}

impl JavaClient {
    /// A `melon:look` message: the hello, or a request from a client that sent one.
    pub fn handle_look_payload(&self, player: &Arc<Player>, server: &Arc<Server>, data: &[u8]) {
        match melon_look::parse_request(data) {
            Some(Request::Hello(version)) => {
                player.try_send_client_packet(&CCustomPayload::new(CHANNEL, &melon_look::hello()));
                if version >= VERSION {
                    self.look.hello.store(true, Ordering::Relaxed);
                }
            }
            Some(Request::Look(target)) if self.look.hello.load(Ordering::Relaxed) => {
                self.answer_look(player, server, target);
            }
            _ => {}
        }
    }

    /// Asks every provider about a target in reach and sends each answer
    /// with lines. One request per client at a time.
    fn answer_look(&self, player: &Arc<Player>, server: &Arc<Server>, target: Target) {
        let providers = server.look_providers.load_full();
        if providers.is_empty() || !target_in_reach(player, target) {
            return;
        }
        if self.look.busy.swap(true, Ordering::Acquire) {
            return;
        }
        let busy = Busy(Arc::clone(&self.look.busy));
        let player = Arc::clone(player);
        server.spawn_task(async move {
            let _busy = busy;
            let uuid = player.gameprofile.id;
            for provider in providers.iter() {
                let Some(gathered) = provider.gather(uuid, target).await else {
                    continue;
                };
                if gathered.lines.is_empty() {
                    continue;
                }
                let answer = Answer {
                    target,
                    source: provider.source().to_owned(),
                    order: gathered.order,
                    lines: gathered.lines,
                };
                player.try_send_client_packet(&CCustomPayload::new(CHANNEL, &answer.encode()));
            }
        });
    }
}

/// Clears the busy flag when the answer task ends, panics included.
struct Busy(Arc<AtomicBool>);

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// A loaded block (its centre) or an entity in the player's world, in reach.
fn target_in_reach(player: &Player, target: Target) -> bool {
    let world = player.world();
    let (position, range) = match target {
        Target::Block([x, y, z]) => {
            let pos = BlockPos::new(x, y, z);
            if !world.is_loaded(&pos) {
                return false;
            }
            (pos.to_centered_f64(), player.block_interaction_range())
        }
        Target::Entity(id) => {
            let Some(entity) = world.get_entity_by_id(id) else {
                return false;
            };
            (
                entity.get_entity().pos.load(),
                player.entity_interaction_range(),
            )
        }
    };
    in_reach(player.eye_position(), position, range)
}

#[cfg(test)]
mod tests {
    use super::in_reach;
    use pumpkin_util::math::vector3::Vector3;

    #[test]
    fn reach_is_the_range_plus_two() {
        let eye = Vector3::new(0.5, 64.5, 0.5);
        // Survival block range 4.5: up to 6.5 blocks away.
        assert!(in_reach(eye, Vector3::new(7.0, 64.5, 0.5), 4.5));
        assert!(!in_reach(eye, Vector3::new(7.01, 64.5, 0.5), 4.5));
        // Entity range 3.0: up to 5 blocks, in any direction.
        assert!(in_reach(eye, Vector3::new(3.5, 60.5, 0.5), 3.0));
        assert!(!in_reach(eye, Vector3::new(4.0, 60.5, 4.0), 3.0));
    }
}
