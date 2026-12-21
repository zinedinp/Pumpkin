#[allow(clippy::wildcard_imports)]
use super::*;

impl JavaClient {
    /// `ServerPlayer.requestDebugSubscriptions`: the packet holds the whole set, so
    /// leaving tick time out unsubscribes. Permissions are checked when sending.
    pub fn handle_debug_subscription_request(
        &self,
        player: &Arc<Player>,
        packet: &pumpkin_protocol::java::server::play::SDebugSubscriptionRequest,
    ) {
        player.subscribed_debug_sample.store(
            packet
                .wants(pumpkin_protocol::java::server::play::SDebugSubscriptionRequest::TICK_TIME),
            Ordering::Relaxed,
        );
    }
}
