//! Which vehicle a player steers, for `handleMoveVehicle` and `handlePaddleBoat`.
//!
//! The server checks the client's vehicle moves ([`super::move_check`]) and
//! snaps the client back with `ClientboundMoveVehiclePacket` when it refuses one.

use std::sync::Arc;

use pumpkin_protocol::java::client::play::CMoveVehicle;

use crate::entity::EntityBase;

use super::Player;

impl Player {
    /// Whether this player is `vehicle`'s controlling passenger.
    pub fn controls(&self, vehicle: &dyn EntityBase) -> bool {
        vehicle
            .get_controlling_passenger()
            .is_some_and(|p| p.get_entity().entity_id == self.entity_id())
    }

    /// `getControlledVehicle`: what this player rides and steers.
    pub fn controlled_vehicle(&self) -> Option<Arc<dyn EntityBase>> {
        self.get_entity()
            .get_vehicle()
            .filter(|vehicle| self.controls(vehicle.as_ref()))
    }

    /// The root vehicle when this player steers it: the one whose moves
    /// the client sends.
    pub(crate) fn steered_root_vehicle(&self) -> Option<Arc<dyn EntityBase>> {
        self.get_entity()
            .get_root_vehicle()
            .filter(|vehicle| self.controls(vehicle.as_ref()))
    }

    /// `ClientboundMoveVehiclePacket.fromEntity`: put the client's vehicle
    /// back where the server has it.
    pub fn reset_client_vehicle(&self, vehicle: &dyn EntityBase) {
        let entity = vehicle.get_entity();
        let pos = entity.pos.load();
        self.try_send_client_packet(&CMoveVehicle::new(
            pos.x,
            pos.y,
            pos.z,
            entity.yaw.load(),
            entity.pitch.load(),
        ));
    }
}
