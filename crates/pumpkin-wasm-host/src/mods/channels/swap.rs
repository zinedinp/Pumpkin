//! `melon:swap` ([`pumpkin_mod::proto::swap`]): break and place in one step, so the neighbours
//! only ever see the new block.

use std::sync::Arc;

use pumpkin_core::block;
use pumpkin_core::entity::player::Player;
use pumpkin_core::server::Server;
use pumpkin_data::Block;
use pumpkin_mod::proto::swap::CHANNEL;
use pumpkin_protocol::ServerPacket;
use pumpkin_protocol::java::client::play::CCustomPayload;
use pumpkin_protocol::java::server::play::SUseItemOn;
use pumpkin_util::GameMode;
use pumpkin_util::Hand;
use pumpkin_world::world::BlockFlags;
use tracing::debug;

/// The client asked for `melon:swap`: registers it back, so it may send.
pub(super) fn accept(player: &Player) {
    player.try_send_client_packet(&CCustomPayload::new(
        "minecraft:register",
        CHANNEL.as_bytes(),
    ));
}

/// Breaks the clicked block without updating its neighbours, then places the held block into
/// the gap. If the placement fails, the neighbours get the updates a plain break would have
/// sent.
pub(super) fn on_payload(server: &Arc<Server>, player: &Arc<Player>, mut data: &[u8]) {
    let Some(client) = player.client.java() else {
        return;
    };
    let version = client.version.load();
    let Ok(use_item_on) = SUseItemOn::read(&mut data, &version) else {
        return;
    };
    let pos = use_item_on.position;
    let world = player.world();
    let quiet = BlockFlags::NOTIFY_LISTENERS | BlockFlags::UPDATE_KNOWN_SHAPE;
    if !player.has_client_loaded()
        || !can_swap(player, &use_item_on)
        || !player.break_block_with(&world, &pos, quiet)
    {
        client.update_sequence(use_item_on.sequence.0);
        player.sync_block_state(&world, pos);
        return;
    }
    let (gap_block, gap) = world.get_block_and_state_id(&pos);
    if let Err(error) = client.handle_use_item_on(player, &use_item_on, server) {
        debug!("{}: swap placement: {error:?}", player.gameprofile.name);
    }
    if world.get_block_state_id(&pos) == gap {
        world.update_neighbors_at(&pos, gap_block, None);
        server
            .block_registry
            .update_neighbors(&world, &pos, BlockFlags::NOTIFY_LISTENERS);
    }
}

/// In reach, a block item in the hand, and the block breaks at once: always in creative (unless
/// the tool can't), else by instant mining.
fn can_swap(player: &Arc<Player>, use_item_on: &SUseItemOn) -> bool {
    let pos = use_item_on.position;
    let Ok(hand) = Hand::from_packet_id(use_item_on.hand.0) else {
        return false;
    };
    let held = player.inventory().get_stack_in_hand(hand);
    if Block::from_item_id(held.item.id).is_none() || !player.can_interact_with_block_at(&pos, 1.0)
    {
        return false;
    }
    let world = player.world();
    let (block, state) = world.get_block_and_state(&pos);
    let gamemode = player.gamemode.load();
    if state.is_air()
        || world.server.upgrade().is_none_or(|server| {
            !player.may_destroy_block(&server, block, &player.inventory().held_item())
        })
    {
        return false;
    }
    gamemode == GameMode::Creative || block::calc_block_breaking(player, state, block) >= 1.0
}
