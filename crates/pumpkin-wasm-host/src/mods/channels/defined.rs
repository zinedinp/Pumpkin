//! The channels mods define (`data/<ns>/channels/*.toml`, [`pumpkin_mod::channel`]).
//!
//! Each player's client agrees on them in the `melon:mods` check at login. A packet on an agreed
//! channel is decoded and queued for the modules of the channel's mod that export
//! `mod-server:channels/handler`; what modules send is encoded for the player.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use pumpkin_core::entity::player::Player;
use pumpkin_core::server::Server;
use pumpkin_mod::channel::{self, Agreed, Packet, Sender};
use pumpkin_mod::proto::mods::{self as mods_proto, Mismatch, Outcome};
use pumpkin_protocol::java::client::play::CCustomPayload;
use pumpkin_util::text::TextComponent;
use pumpkin_util::text::color::NamedColor;
use tokio::sync::mpsc;
use tracing::warn;
use uuid::Uuid;

/// Packets a module's queue holds before more from clients are dropped.
const QUEUE: usize = 256;
/// Dropped packets are logged at most this often.
const LOG_EVERY: Duration = Duration::from_secs(10);

/// What the mod check agreed on with each player's client, and the modules that get packets.
#[derive(Default)]
pub struct Defined {
    sessions: Mutex<HashMap<Uuid, Session>>,
    receivers: Mutex<Vec<Arc<Receiver>>>,
    dropped: Throttle,
}

/// One player's agreement, from the login check on.
struct Session {
    channels: Vec<Agreed>,
    /// What does not fit but let the client in, for its chat once it joined.
    warn: Vec<Mismatch>,
    joined: bool,
}

/// A packet from a player, decoded, for a module's `receive`.
pub struct Incoming {
    pub player: Uuid,
    pub channel: String,
    pub packet: Packet,
}

/// The queue of a module that exports the channel handler.
pub struct Receiver {
    /// The mod whose channels it gets.
    owner: String,
    queue: mpsc::Sender<Incoming>,
}

impl Receiver {
    /// A receiver for mod `owner`'s channels, and the queue its module works off.
    #[must_use]
    pub fn new(owner: String) -> (Arc<Self>, mpsc::Receiver<Incoming>) {
        let (queue, packets) = mpsc::channel(QUEUE);
        (Arc::new(Self { owner, queue }), packets)
    }
}

impl Defined {
    fn sessions(&self) -> MutexGuard<'_, HashMap<Uuid, Session>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn receivers(&self) -> MutexGuard<'_, Vec<Arc<Receiver>>> {
        self.receivers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Keeps what the login check of `player` came to, until it leaves or its login ends.
    pub fn login(&self, player: Uuid, outcome: Outcome) {
        self.sessions().insert(
            player,
            Session {
                channels: outcome.channels,
                warn: outcome.warn,
                joined: false,
            },
        );
    }

    /// The login of `player` ended before it joined.
    pub fn abort(&self, player: Uuid) {
        let mut sessions = self.sessions();
        if sessions.get(&player).is_some_and(|session| !session.joined) {
            sessions.remove(&player);
        }
    }

    /// `player` joined: the warning of its login check goes to its chat.
    pub fn join(&self, player: &Player) {
        let warn = match self.sessions().get_mut(&player.gameprofile.id) {
            Some(session) => {
                session.joined = true;
                std::mem::take(&mut session.warn)
            }
            None => return,
        };
        if !warn.is_empty() {
            player.send_system_message(
                &TextComponent::text(mods_proto::warning(&warn)).color_named(NamedColor::Red),
            );
        }
    }

    pub fn leave(&self, player: Uuid) {
        self.sessions().remove(&player);
    }

    /// Forgets every player, when the host stops.
    pub fn clear(&self) {
        self.sessions().clear();
    }

    /// `channel` as agreed with `player`'s client.
    #[must_use]
    pub fn agreed(&self, player: Uuid, channel: &str) -> Option<Agreed> {
        self.sessions()
            .get(&player)?
            .channels
            .iter()
            .find(|agreed| agreed.name == channel)
            .cloned()
    }

    /// The players in game that agreed on `channel`.
    #[must_use]
    pub fn players(&self, channel: &str) -> Vec<Uuid> {
        self.sessions()
            .iter()
            .filter(|(_, session)| {
                session.joined && session.channels.iter().any(|a| a.name == channel)
            })
            .map(|(player, _)| *player)
            .collect()
    }

    pub fn register(&self, receiver: Arc<Receiver>) {
        self.receivers().push(receiver);
    }

    /// Removes `receiver`, by identity; its module's queue ends once it is drained.
    pub fn unregister(&self, receiver: &Arc<Receiver>) {
        self.receivers().retain(|r| !Arc::ptr_eq(r, receiver));
    }

    /// A payload on `channel` from `player`: queued for the channel's mod when agreed and valid,
    /// else dropped.
    pub fn on_payload(&self, player: &Player, channel: &str, data: &[u8]) {
        let uuid = player.gameprofile.id;
        let Some(agreed) = self.agreed(uuid, channel) else {
            return;
        };
        let Some(spec) = channel::find(channel) else {
            return;
        };
        let active = spec.feature_bits(&agreed.features);
        let packet = match channel::decode(&spec, data, active, Sender::Client) {
            Ok(packet) => packet,
            Err(error) => {
                self.dropped.warn(|| {
                    format!(
                        "Mod channel {channel}: dropped a packet from {}: {error}",
                        player.gameprofile.name
                    )
                });
                return;
            }
        };
        let receivers: Vec<_> = self
            .receivers()
            .iter()
            .filter(|r| r.owner == agreed.owner)
            .cloned()
            .collect();
        for receiver in receivers {
            let incoming = Incoming {
                player: uuid,
                channel: channel.to_owned(),
                packet: packet.clone(),
            };
            // A closed queue is a module that is off.
            if let Err(mpsc::error::TrySendError::Full(_)) = receiver.queue.try_send(incoming) {
                self.dropped.warn(|| {
                    format!(
                        "Mod channel {channel}: dropped a packet from {}: mod {} is behind",
                        player.gameprofile.name, receiver.owner
                    )
                });
            }
        }
    }

    /// Sends `packet` on mod `owner`'s `channel` to `player`, as a module of `owner` asks.
    ///
    /// # Errors
    /// The text the module gets: the player or channel is not there, or the packet does not fit.
    pub fn send(
        &self,
        server: &Server,
        uuid: Uuid,
        owner: &str,
        channel: &str,
        packet: &Packet,
    ) -> Result<(), String> {
        let agreed = self
            .agreed(uuid, channel)
            .ok_or_else(|| format!("channel {channel} is not active for player {uuid}"))?;
        if agreed.owner != owner {
            return Err(format!(
                "channel {channel} is mod {}'s, not {owner}'s",
                agreed.owner
            ));
        }
        let spec = channel::find(channel).ok_or_else(|| format!("no channel {channel}"))?;
        let player = server
            .get_player_by_uuid(uuid)
            .ok_or_else(|| format!("player {uuid} is not in game"))?;
        let data = channel::encode(
            &spec,
            packet,
            spec.feature_bits(&agreed.features),
            Sender::Server,
        )?;
        player.try_send_client_packet(&CCustomPayload::new(channel, &data));
        Ok(())
    }
}

/// Logs a warning at most once per [`LOG_EVERY`], counting the ones it held back.
#[derive(Default)]
struct Throttle {
    next: Mutex<Option<Instant>>,
    held: AtomicU64,
}

impl Throttle {
    fn warn(&self, text: impl FnOnce() -> String) {
        if !self.due() {
            self.held.fetch_add(1, Ordering::Relaxed);
            return;
        }
        match self.held.swap(0, Ordering::Relaxed) {
            0 => warn!("{}", text()),
            held => warn!("{} ({held} more since the last report)", text()),
        }
    }

    /// Whether the next report is due, and if so, when the one after it is.
    fn due(&self) -> bool {
        let now = Instant::now();
        let mut next = self.next.lock().unwrap_or_else(PoisonError::into_inner);
        if next.is_some_and(|next| now < next) {
            return false;
        }
        *next = Some(now + LOG_EVERY);
        true
    }
}
