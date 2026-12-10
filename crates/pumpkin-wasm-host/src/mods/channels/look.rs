//! `melon:look` ([`pumpkin_mod::proto::look`]): the server's lines for Melon's look panel. Mods'
//! modules add them as [`LookProvider`]s.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use pumpkin_core::entity::player::Player;
use pumpkin_core::plugin::PluginFuture;
use pumpkin_core::server::Server;
use pumpkin_mod::proto::look::{self as proto, Answer, CHANNEL, Request, VERSION};
pub use pumpkin_mod::proto::look::{Line, Target};
use pumpkin_protocol::java::client::play::CCustomPayload;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

use super::Channels;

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

/// The loaded providers.
#[derive(Default)]
pub struct Providers(Mutex<Vec<Arc<dyn LookProvider>>>);

impl Providers {
    pub(crate) fn list(&self) -> Vec<Arc<dyn LookProvider>> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Adds `provider`; the first one makes online clients start asking.
    pub fn register(&self, server: &Server, provider: Arc<dyn LookProvider>) {
        let was_empty = {
            let mut providers = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            providers.push(provider);
            providers.len() == 1
        };
        if was_empty {
            for player in server.get_all_players() {
                self.offer_channel(&player);
            }
        }
    }

    /// Removes `provider`, by identity.
    pub fn unregister(&self, provider: &Arc<dyn LookProvider>) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|p| !Arc::ptr_eq(p, provider));
    }

    /// `minecraft:register` with `melon:look` to a Java player, while any provider is loaded:
    /// only then does Melon ask.
    pub fn offer_channel(&self, player: &Player) {
        let any = !self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty();
        if any && player.client.java().is_some() {
            player.try_send_client_packet(&CCustomPayload::new(
                "minecraft:register",
                CHANNEL.as_bytes(),
            ));
        }
    }
}

/// One client's side of the channel.
#[derive(Default)]
pub(super) struct PlayerLook {
    /// The client sent a hello of [`VERSION`] or later.
    hello: bool,
    /// A request is being answered; others wait for the client's next one.
    busy: Arc<AtomicBool>,
}

/// A `melon:look` message: the hello, or a request from a client that sent one.
pub(super) fn on_payload(
    channels: &Channels,
    server: &Arc<Server>,
    player: &Arc<Player>,
    data: &[u8],
) {
    match proto::parse_request(data) {
        Some(Request::Hello(version)) => {
            player.try_send_client_packet(&CCustomPayload::new(CHANNEL, &proto::hello()));
            if version >= VERSION {
                channels.with(player.gameprofile.id, |p| p.look.hello = true);
            }
        }
        Some(Request::Look(target)) => {
            let busy = channels.with(player.gameprofile.id, |p| {
                p.look.hello.then(|| Arc::clone(&p.look.busy))
            });
            if let Some(busy) = busy {
                answer(&channels.look, server, player, target, busy);
            }
        }
        None => {}
    }
}

/// Asks every provider about a target in reach and sends each answer with lines. One request
/// per client at a time.
fn answer(
    providers: &Providers,
    server: &Arc<Server>,
    player: &Arc<Player>,
    target: Target,
    busy: Arc<AtomicBool>,
) {
    let providers = providers.list();
    if providers.is_empty() || !target_in_reach(player, target) {
        return;
    }
    if busy.swap(true, Ordering::Acquire) {
        return;
    }
    let busy = Busy(busy);
    let player = Arc::clone(player);
    server.spawn_task(async move {
        let _busy = busy;
        let uuid = player.gameprofile.id;
        for provider in &providers {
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

/// Clears the busy flag when the answer task ends, panics included.
struct Busy(Arc<AtomicBool>);

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Whether `target` lies within `range` + [`REACH_SLACK`] of `eye`.
#[must_use]
pub fn in_reach(eye: Vector3<f64>, target: Vector3<f64>, range: f64) -> bool {
    let reach = range + REACH_SLACK;
    eye.squared_distance_to_vec(&target) <= reach * reach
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
