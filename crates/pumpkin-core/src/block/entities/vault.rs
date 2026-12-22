use super::BlockEntity;
use crate::entity::Entity;
use crate::entity::ai::util::RandomExt;
use crate::entity::item::ItemEntity;
use crate::world::World;
use pumpkin_data::Block;
use pumpkin_data::block_properties::{VaultLikeProperties, VaultState};
use pumpkin_data::entity::EntityType;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::world::WorldEvent;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;
use rustc_hash::FxHashSet;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// `VaultBlockEntity.Server.UNLOCKING_DELAY_TICKS`
const UNLOCKING_DELAY_TICKS: i64 = 14;
/// `VaultState.DELAY_BEFORE_FIRST_EJECTION_TICKS`, `DELAY_BETWEEN_EJECTIONS_TICKS` and
/// `DELAY_AFTER_LAST_EJECTION_TICKS` are all 20.
const EJECTION_DELAY_TICKS: i64 = 20;

/// The ejection part of `VaultServerData`.
#[derive(Default)]
struct VaultEjection {
    items_to_eject: Vec<ItemStack>,
    total_ejections_needed: i32,
    state_updating_resumes_at: i64,
}

impl VaultEjection {
    /// `VaultServerData.ejectionProgress`
    fn ejection_progress(&self) -> f32 {
        if self.total_ejections_needed == 1 {
            1.0
        } else {
            1.0 - (self.items_to_eject.len() as f32 - 1.0)
                / (self.total_ejections_needed as f32 - 1.0)
        }
    }
}

pub struct VaultBlockEntity {
    pub position: BlockPos,
    pub config: Mutex<Option<NbtCompound>>,
    pub server_data: Mutex<Option<NbtCompound>>,
    pub shared_data: Mutex<Option<NbtCompound>>,
    pub rewarded_players: Mutex<FxHashSet<Uuid>>,
    ejection: Mutex<VaultEjection>,
}

impl BlockEntity for VaultBlockEntity {
    fn resource_location(&self) -> &'static str {
        Self::ID
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn from_nbt(nbt: &pumpkin_nbt::compound::NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self {
            position,
            config: Mutex::new(nbt.get_compound("config").cloned()),
            server_data: Mutex::new(nbt.get_compound("server_data").cloned()),
            shared_data: Mutex::new(nbt.get_compound("shared_data").cloned()),
            rewarded_players: Mutex::new(FxHashSet::default()),
            ejection: Mutex::new(VaultEjection::default()),
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        if let Ok(cfg) = self.config.lock()
            && let Some(cfg) = cfg.as_ref()
        {
            nbt.put_compound("config", cfg.clone());
        }
        if let Ok(data) = self.server_data.lock()
            && let Some(data) = data.as_ref()
        {
            nbt.put_compound("server_data", data.clone());
        }
        if let Ok(shared) = self.shared_data.lock()
            && let Some(shared) = shared.as_ref()
        {
            nbt.put_compound("shared_data", shared.clone());
        }
    }

    /// `VaultBlockEntity.Server.tick`, only the `UNLOCKING` and `EJECTING` states.
    fn tick(&self, world: &Arc<World>) {
        let (block, state_id) = world.get_block_and_state_id(&self.position);
        if block != &Block::VAULT {
            return;
        }
        let props = VaultLikeProperties::from_state_id(state_id);
        let now = world.get_world_age();
        let (next_state, ejected) = {
            let mut ejection = self
                .ejection
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if now < ejection.state_updating_resumes_at {
                return;
            }
            // `VaultState.tickAndGetNext`
            match props.vault_state {
                VaultState::Unlocking => {
                    ejection.state_updating_resumes_at = now + EJECTION_DELAY_TICKS;
                    (VaultState::Ejecting, None)
                }
                VaultState::Ejecting => {
                    ejection.state_updating_resumes_at = now + EJECTION_DELAY_TICKS;
                    if ejection.items_to_eject.is_empty() {
                        // `markEjectionFinished`; no connected player tracking, so back to ACTIVE.
                        ejection.total_ejections_needed = 0;
                        (VaultState::Active, None)
                    } else {
                        let progress = ejection.ejection_progress();
                        let stack = ejection
                            .items_to_eject
                            .pop()
                            .unwrap_or_else(|| ItemStack::EMPTY.clone());
                        (VaultState::Ejecting, Some((stack, progress)))
                    }
                }
                VaultState::Inactive | VaultState::Active => return,
            }
        };
        if let Some((stack, progress)) = ejected {
            Self::eject_result_item(world, self.position, stack, progress);
        }
        if next_state != props.vault_state {
            Self::set_vault_state(world, self.position, block, props, next_state);
        }
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        if let Ok(shared) = self.shared_data.try_lock()
            && let Some(ref shared) = *shared
        {
            nbt.put_compound("shared_data", shared.clone());
        }
        Some(nbt)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl VaultBlockEntity {
    pub const ID: &'static str = "minecraft:vault";

    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            config: Mutex::new(None),
            server_data: Mutex::new(None),
            shared_data: Mutex::new(None),
            rewarded_players: Mutex::new(FxHashSet::default()),
            ejection: Mutex::new(VaultEjection::default()),
        }
    }

    /// `VaultBlockEntity.Server.unlock`
    pub fn unlock(
        &self,
        world: &Arc<World>,
        block: &Block,
        props: VaultLikeProperties,
        items_to_eject: Vec<ItemStack>,
    ) {
        {
            let mut ejection = self
                .ejection
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            ejection.total_ejections_needed = items_to_eject.len() as i32;
            ejection.items_to_eject = items_to_eject;
            ejection.state_updating_resumes_at = world.get_world_age() + UNLOCKING_DELAY_TICKS;
        };
        Self::set_vault_state(world, self.position, block, props, VaultState::Unlocking);
    }

    /// `VaultBlockEntity.Server.setVaultState`, then `VaultState.onTransition`
    /// (`onExit` of the old state, `onEnter` of the new one).
    fn set_vault_state(
        world: &Arc<World>,
        pos: BlockPos,
        block: &Block,
        mut props: VaultLikeProperties,
        new_state: VaultState,
    ) {
        let old_state = props.vault_state;
        props.vault_state = new_state;
        world.set_block_state(&pos, props.to_state_id(block), BlockFlags::NOTIFY_ALL);

        if old_state == VaultState::Ejecting {
            world.play_block_sound(Sound::BlockVaultCloseShutter, SoundCategory::Blocks, pos);
        }
        let ominous = i32::from(props.ominous);
        match new_state {
            VaultState::Inactive => {
                world.sync_world_event(WorldEvent::AnimationVaultDeactivate, pos, ominous);
            }
            VaultState::Active => {
                world.sync_world_event(WorldEvent::AnimationVaultActivate, pos, ominous);
            }
            VaultState::Unlocking => {
                world.play_block_sound(Sound::BlockVaultInsertItem, SoundCategory::Blocks, pos);
            }
            VaultState::Ejecting => {
                world.play_block_sound(Sound::BlockVaultOpenShutter, SoundCategory::Blocks, pos);
            }
        }
    }

    /// `VaultState.ejectResultItem`, spawning like `DropItemDispenseBehavior.spawnItem`
    /// with accuracy 2 facing up.
    fn eject_result_item(world: &Arc<World>, pos: BlockPos, stack: ItemStack, progress: f32) {
        let spawn_pos = Vector3::new(
            f64::from(pos.0.x) + 0.5,
            f64::from(pos.0.y) + 1.2 - 0.125,
            f64::from(pos.0.z) + 0.5,
        );
        let entity = Entity::new(world.clone(), spawn_pos, &EntityType::ITEM);
        let mut rng = rand::rng();
        let spread = 0.017_227_5 * 2.0;
        let velocity = Vector3::new(
            rng.triangle(0.0, spread),
            rng.triangle(0.2, spread),
            rng.triangle(0.0, spread),
        );
        if world.fire_item_spawn_event(&entity, &stack) {
            let item_entity = ItemEntity::new_with_velocity(entity, stack, velocity, 0);
            world.spawn_entity(Arc::new(item_entity));
        }

        world.sync_world_event(WorldEvent::AnimationVaultEjectItem, pos, 0);
        world.play_sound_raw(
            Sound::BlockVaultEjectItem as u16,
            SoundCategory::Blocks,
            &pos.to_centered_f64(),
            1.0,
            0.4f32.mul_add(progress, 0.8),
        );
    }

    pub fn has_rewarded(&self, player_id: &Uuid) -> bool {
        self.rewarded_players
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(player_id)
    }

    pub fn mark_rewarded(&self, player_id: Uuid) {
        self.rewarded_players
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(player_id);
    }
}
