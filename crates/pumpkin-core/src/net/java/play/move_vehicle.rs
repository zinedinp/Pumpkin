#[allow(clippy::wildcard_imports)]
use super::*;

use crate::entity::player::move_check::{self, MoveAttempt, MoveVerdict, Mover};
use pumpkin_util::math::wrap_degrees;

impl JavaClient {
    #[expect(clippy::too_many_lines)]
    pub fn handle_move_vehicle(
        &self,
        player: &Arc<Player>,
        packet: &SMoveVehicle,
        server: &Server,
        regions: &mut crate::world::PacketRegions<'_>,
    ) {
        // A movement packet was received this tick — tracked for SClientTickEnd zeroing.
        self.received_movement_this_tick
            .store(true, Ordering::Relaxed);

        if !(packet.x.is_finite()
            && packet.y.is_finite()
            && packet.z.is_finite()
            && packet.yaw.is_finite()
            && packet.pitch.is_finite())
        {
            self.try_kick(&TextComponent::translate_cross(
                translation::java::MULTIPLAYER_DISCONNECT_INVALID_VEHICLE_MOVEMENT,
                translation::java::MULTIPLAYER_DISCONNECT_INVALID_VEHICLE_MOVEMENT,
                [],
            ));
            return;
        }

        if player
            .awaiting_teleport
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
            || !player.has_client_loaded()
        {
            return;
        }

        let entity = player.get_entity();
        let Some(vehicle) = entity.get_root_vehicle() else {
            player.entered_lava_pos.store(None);
            return;
        };

        if !player.controls(vehicle.as_ref()) {
            Self::reset_unsteered_vehicle(player, server, vehicle.as_ref(), packet);
            return;
        }
        // Vanilla `vehicleFirstGoodX`: a vehicle mounted this tick moves from the next one on.
        let first_good = player
            .move_check
            .vehicle_first_good(vehicle.get_entity().entity_id);
        let Some(first_good) = first_good
            .filter(|_| self.last_vehicle_id.load() == Some(vehicle.get_entity().entity_id))
        else {
            return;
        };

        let pos = Player::clamp_client_position(Vector3::new(packet.x, packet.y, packet.z));
        let vehicle_entity = vehicle.get_entity();
        let old_pos = vehicle_entity.pos.load();
        // Before anything changes: the packet runs again once its region is there.
        if !regions.block(BlockPos::floored_v(pos)) {
            return;
        }
        let last_pos = entity.pos.load();
        // "Moved too quickly" runs in `move_check` below (`MovedTooQuickly`).
        let old_y = old_pos.y;
        // Vanilla's `absSnapTo` keeps the client's rotation even for a refused move.
        vehicle_entity.set_rotation(wrap_degrees(packet.yaw), wrap_degrees(packet.pitch));
        let attempt = MoveAttempt {
            mover: Mover::Vehicle(vehicle.as_ref()),
            start: old_pos,
            target: pos,
            first_good,
            packets: 1,
            fall_flying: false,
            extra_speed: player
                .move_allowance
                .extra_speed(server.tick_count.load(Ordering::Relaxed)),
            runs_normally: server.tick_rate_manager.runs_normally(),
        };
        if move_check::run(&server.move_checks.load(), player, &attempt) == MoveVerdict::Reject {
            player.reset_client_vehicle(vehicle.as_ref());
            return;
        }
        vehicle_entity.set_pos(pos);
        // Vanilla `handlePlayerKnownMovement`: the driver moves as its vehicle did.
        entity.movement.store(pos - old_pos);
        vehicle_entity
            .on_ground
            .store(packet.on_ground, Ordering::Relaxed);
        vehicle_entity.emit_client_movement(vehicle.as_ref(), pos - old_pos);
        vehicle.check_fall_damage(vehicle.as_ref(), pos.y - old_y, packet.on_ground);

        let world = player.world();
        self.update_vehicle_floating(server, &world, vehicle.as_ref());

        let vehicle_pos = pos.to_block_pos();
        let check_below = BlockPos::new(vehicle_pos.0.x, vehicle_pos.0.y - 1, vehicle_pos.0.z);
        let in_lava = world.get_block(&vehicle_pos) == &pumpkin_data::Block::LAVA
            || world.get_block(&check_below) == &pumpkin_data::Block::LAVA;

        if in_lava {
            let start_pos = player.entered_lava_pos.load().unwrap_or(pos);
            if player.entered_lava_pos.load().is_none() {
                player.entered_lava_pos.store(Some(pos));
            }
            let dx = pos.x - start_pos.x;
            let dz = pos.z - start_pos.z;
            let distance_horizontal = dx.hypot(dz);
            player.trigger_advancement(
                crate::entity::player::advancement::trigger::AdvancementTrigger::RideEntityInLava {
                    distance_horizontal,
                    dimension: world.dimension.minecraft_name.to_string(),
                    vehicle_type: Some(format!(
                        "minecraft:{}",
                        vehicle_entity.entity_type.resource_name
                    )),
                },
            );
        } else {
            player.entered_lava_pos.store(None);
        }

        crate::entity::position_riders(vehicle.as_ref());
        let new_pos = entity.pos.load();
        let distance = last_pos.squared_distance_to_vec(&new_pos).sqrt();
        let cm = (distance * 100.0).round() as i32;
        if cm > 0 {
            let stat = player.get_movement_statistic();
            player.increment_stat(
                pumpkin_data::statistic::StatisticCategory::Custom,
                stat as i32,
                cm,
            );
        }
        chunker::update_position(player);
    }

    /// The client moves a vehicle the server says it doesn't steer: put it back
    /// once a second, or when it is off by a block.
    fn reset_unsteered_vehicle(
        player: &Player,
        server: &Server,
        vehicle: &dyn crate::entity::EntityBase,
        packet: &SMoveVehicle,
    ) {
        let pos = Vector3::new(packet.x, packet.y, packet.z);
        let tick = server.tick_count.load(Ordering::Relaxed);
        let far = vehicle
            .get_entity()
            .pos
            .load()
            .squared_distance_to_vec(&pos)
            > 1.0;
        if player.move_check.vehicle_reset_due(tick, far) {
            tracing::warn!(
                "{} was expected to be controlling vehicle {} but was not. Resetting vehicle position.",
                player.gameprofile.name,
                vehicle.get_entity().entity_type.resource_name
            );
            player.reset_client_vehicle(vehicle);
        }
    }

    fn update_vehicle_floating(
        &self,
        server: &Server,
        world: &World,
        vehicle: &dyn crate::entity::EntityBase,
    ) {
        let allow_flight = server
            .management_hub
            .settings
            .allow_flight
            .load(Ordering::Relaxed);
        let vehicle_entity = vehicle.get_entity();
        let floating = !allow_flight
            && !vehicle.is_flying_vehicle()
            && !vehicle_entity.has_no_gravity()
            && world.no_blocks_around(vehicle, vehicle_entity.bounding_box.load());
        self.client_vehicle_is_floating
            .store(floating, Ordering::Relaxed);
    }
}
