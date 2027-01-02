//! Looks up, adds and removes block entities, and keeps their NBT for clients and the chunk.

use crate::block::entities::piston::PistonBlockEntity;
use crate::block::entities::{BlockEntity, block_entity_from_nbt};
use crate::world::World;
use crate::world::block_entities::bedrock::bedrock_chest_block_actor;
use crate::world::redstone::moving_blocks::MovingBlocks;
use pumpkin_data::Block;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::bedrock::client::block_actor_data::CBlockActorData;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::CBlockEntityData;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_world::chunk::{ChunkData, io::Dirtiable};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tracing::error;

pub enum BlockEntityLookup {
    Unloaded,
    Loaded(Option<Arc<dyn BlockEntity>>),
}

fn block_entity_nbt(block_entity: &dyn BlockEntity) -> NbtCompound {
    let mut nbt = NbtCompound::new();
    block_entity.write_internal(&mut nbt);
    nbt
}

impl World {
    /// Close container screens for all players who have a container open at the given block position.
    pub fn close_container_screens_at(&self, position: &BlockPos) {
        let players = self.players.load();
        for player in players.iter() {
            if player.open_container_pos.load() == Some(*position) {
                player.close_handled_screen();
            }
        }
    }

    /// The saved NBT of the block entity at the position, if any.
    pub fn get_block_entity_nbt(&self, block_pos: &BlockPos) -> Option<NbtCompound> {
        self.get_block_entity(block_pos)
            .map(|be| block_entity_nbt(be.as_ref()))
    }

    /// Like [`Self::get_block_entity_nbt`], for a caller already inside `read_chunk_sync`
    /// of the chunk holding `block_pos`. Reading that chunk again could deadlock.
    pub fn get_block_entity_nbt_in_chunk(
        &self,
        chunk: &ChunkData,
        block_pos: &BlockPos,
    ) -> Option<NbtCompound> {
        if let Some(entity) = self.get_live_block_entity(block_pos) {
            return Some(block_entity_nbt(entity.as_ref()));
        }
        chunk
            .pending_block_entities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(block_pos)
            .cloned()
    }

    pub(crate) fn save_heart_link(
        &self,
        heart: &crate::block::entities::creaking_heart::CreakingHeartBlockEntity,
    ) {
        let pos = heart.get_position();
        let chunk_pos = pos.chunk_position();
        self.level.read_chunk_sync(&chunk_pos, |chunk| {
            loop {
                // Read the heart outside the pending lock, as in write_block_entities_to_chunk.
                let revision = chunk.block_entity_snapshot_revision.load(Ordering::Acquire);
                let uuid = heart.creaking_uuid();
                let mut pending = chunk
                    .pending_block_entities
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if chunk.block_entity_snapshot_revision.load(Ordering::Relaxed) != revision {
                    continue;
                }
                let Some(live) = self.block_entities.get(&chunk_pos) else {
                    return;
                };
                if !live
                    .get(&pos)
                    .is_some_and(|entity| std::ptr::addr_eq(entity.as_ref(), heart))
                {
                    return;
                }
                if let Some(tag) = pending.get_mut(&pos) {
                    tag.child_tags.remove("creaking_uuid");
                    if let Some(uuid) = uuid {
                        tag.put_uuid("creaking", uuid);
                    } else {
                        tag.child_tags.remove("creaking");
                    }
                    chunk
                        .block_entity_snapshot_revision
                        .fetch_add(1, Ordering::Release);
                    chunk.mark_dirty(true);
                }
                break;
            }
        });
    }

    pub(crate) fn get_block_entity_if_chunk_loaded(&self, pos: &BlockPos) -> BlockEntityLookup {
        use pumpkin_data::block_properties::CreakingHeartLikeProperties;

        if !self.is_in_build_limit(*pos) {
            // No chunk load can provide a block entity outside the world.
            return BlockEntityLookup::Loaded(None);
        }
        let (chunk_pos, relative) = pos.chunk_and_chunk_relative_position();
        self.level
            .read_chunk_sync(&chunk_pos, |chunk| {
                let state = chunk.section.get_block_absolute_y(
                    relative.x as usize,
                    relative.y,
                    relative.z as usize,
                )?;
                if !state.to_block().has_block_entity() {
                    return None;
                }
                self.promote_block_entity(chunk, pos).or_else(|| {
                    // A legacy protector can load a generated heart before chunk activation.
                    if state.to_block() != &Block::CREAKING_HEART
                        || !CreakingHeartLikeProperties::from_state_id(state).natural
                        || chunk
                            .pending_block_entities
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .contains_key(pos)
                    {
                        return None;
                    }
                    crate::block::entities::creaking_heart::recover_generated_hearts(chunk);
                    self.promote_block_entity(chunk, pos)
                })
            })
            .map_or(BlockEntityLookup::Unloaded, BlockEntityLookup::Loaded)
    }

    pub fn get_block_entity(&self, block_pos: &BlockPos) -> Option<Arc<dyn BlockEntity>> {
        if let Some(entity) = self.get_live_block_entity(block_pos) {
            return Some(entity);
        }
        let chunk_pos = block_pos.chunk_position();

        self.level
            .read_chunk_sync(&chunk_pos, |chunk| {
                self.promote_block_entity(chunk, block_pos)
            })
            .flatten()
    }

    fn promote_block_entity(
        &self,
        chunk: &ChunkData,
        block_pos: &BlockPos,
    ) -> Option<Arc<dyn BlockEntity>> {
        let chunk_pos = block_pos.chunk_position();
        // Keep the saved entry locked until the live entity is installed so removal
        // cannot delete the NBT between reading and promoting it.
        let pending = chunk
            .pending_block_entities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(live) = self
            .block_entities
            .get(&chunk_pos)
            .and_then(|entities| entities.get(block_pos).cloned())
        {
            return Some(live);
        }
        let nbt = pending.get(block_pos)?;
        let entity = block_entity_from_nbt(nbt)?;
        if let Some(weak) = self.weak_self() {
            entity.set_world(weak);
        }
        let mut live = self.block_entities.entry(chunk_pos).or_default();
        if let Some(entity) = live.get(block_pos) {
            return Some(entity.clone());
        }
        if let Some(custom_data) = nbt
            .get_compound("PumpkinCustomData")
            .or_else(|| nbt.get_compound("BukkitValues"))
        {
            self.custom_block_entity_data
                .insert(*block_pos, custom_data.clone());
        }
        // Attached under the shard lock, so the flush finds the entity it queues.
        if let Some(changes) = entity.changes() {
            self.changed_block_entities.attach(changes, *block_pos);
        }
        live.insert(*block_pos, entity.clone());
        let heart = entity
            .as_any()
            .is::<crate::block::entities::creaking_heart::CreakingHeartBlockEntity>();
        if !heart {
            self.track_ticking_block_entity(chunk_pos, *block_pos, &entity);
        }
        if MovingBlocks::is_moving_block(entity.as_ref()) {
            self.moving_blocks.track_restored(*block_pos);
        }
        drop(live);
        drop(pending);
        if heart {
            self.refresh_heart_ticker(chunk, *block_pos);
        }
        Some(entity)
    }

    /// Vanilla `MovingPistonBlock.getCollisionShape`, block-local: the moved block at its
    /// current offset.
    #[must_use]
    pub fn moving_piston_collision_shapes(&self, pos: &BlockPos) -> Vec<BoundingBox> {
        self.get_block_entity(pos)
            .as_deref()
            .and_then(PistonBlockEntity::from_entity)
            .map(PistonBlockEntity::collision_shapes)
            .unwrap_or_default()
    }

    /// The block entity at `block_pos` if it is live, without restoring it from the chunk.
    #[must_use]
    pub fn get_live_block_entity(&self, block_pos: &BlockPos) -> Option<Arc<dyn BlockEntity>> {
        self.block_entities
            .get(&block_pos.chunk_position())
            .and_then(|entities| entities.get(block_pos).cloned())
    }

    fn pending_block_entity_nbt(
        block_entity: &dyn BlockEntity,
        block_pos: BlockPos,
        chunk_data_nbt: Option<&NbtCompound>,
    ) -> Option<NbtCompound> {
        let chunk_data_nbt = chunk_data_nbt?;
        // Spawner and vault client tags omit persistent server data.
        if matches!(
            block_entity.resource_location(),
            crate::block::entities::mob_spawner::MobSpawnerBlockEntity::ID
                | crate::block::entities::trial_spawner::TrialSpawnerBlockEntity::ID
                | crate::block::entities::vault::VaultBlockEntity::ID
        ) {
            return Some(block_entity_nbt(block_entity));
        }
        let mut full_nbt = chunk_data_nbt.clone();
        full_nbt.put_string("id", block_entity.resource_location().to_string());
        full_nbt.put_int("x", block_pos.0.x);
        full_nbt.put_int("y", block_pos.0.y);
        full_nbt.put_int("z", block_pos.0.z);
        if block_entity.has_loot_table() {
            let mut internal = NbtCompound::new();
            block_entity.write_internal(&mut internal);
            for key in ["LootTable", "LootTableSeed"] {
                if let Some(value) = internal.child_tags.remove(key) {
                    full_nbt.put(key, value);
                }
            }
        }
        Some(full_nbt)
    }

    pub fn add_block_entity(&self, block_entity: Arc<dyn BlockEntity>) {
        if let Some(weak) = self.weak_self() {
            // Only live NBT applications resolve sign text. Pending chunk entities
            // load their text before receiving a level in vanilla.
            if let Some(sign) = crate::block::entities::sign::SignEntityRef::from_block_entity(
                block_entity.as_ref(),
            ) {
                sign.resolve_lines(&weak);
            }
            block_entity.set_world(weak);
        }
        let block_pos = block_entity.get_position();
        let chunk_pos = block_pos.chunk_position();
        let revision = self.block_entity_snapshot_revision(chunk_pos);
        let block_entity_nbt = block_entity.chunk_data_nbt();
        let pending_nbt = Self::pending_block_entity_nbt(
            block_entity.as_ref(),
            block_pos,
            block_entity_nbt.as_ref(),
        );

        self.broadcast_block_entity_update(chunk_pos, block_pos, block_entity.as_ref());

        let state = self.get_block_state(&block_pos);
        if let Some(data) = bedrock_chest_block_actor(state.id, block_pos)
            .or_else(|| block_entity.bedrock_block_actor_data(state.id))
        {
            self.broadcast_to_chunk_bedrock(chunk_pos, &CBlockActorData::new(block_pos, data));
        }

        // Track after the insert: the moving block tick drops tracked positions it can't find.
        let moving = MovingBlocks::is_moving_block(block_entity.as_ref());
        let mut live = self.block_entities.entry(chunk_pos).or_default();
        let heart = state.id.to_block() == &Block::CREAKING_HEART;
        if !heart {
            self.track_ticking_block_entity(chunk_pos, block_pos, &block_entity);
        }
        // Attached under the shard lock, so the flush finds the entity it queues.
        if let Some(changes) = block_entity.changes() {
            self.changed_block_entities.attach(changes, block_pos);
        }
        let source = block_entity.clone();
        live.insert(block_pos, block_entity);
        if moving {
            self.moving_blocks.track(block_pos);
        }
        drop(live);
        if heart {
            self.level.read_chunk_sync(&chunk_pos, |chunk| {
                self.refresh_heart_ticker(chunk, block_pos);
            });
        }

        if let Some(full_nbt) = pending_nbt {
            self.store_block_entity_nbt(block_pos, &full_nbt, Some((&source, revision)));
        } else {
            self.level.read_chunk_sync(&chunk_pos, |chunk| {
                chunk.mark_dirty(true);
            });
        }
    }

    pub fn add_block_entity_nbt(&self, block_pos: BlockPos, nbt: &NbtCompound) {
        self.store_block_entity_nbt(block_pos, nbt, None);
    }

    /// `source` is the live entity that `nbt` was read from, with the chunk's
    /// [`Self::block_entity_snapshot_revision`] from before the read.
    fn store_block_entity_nbt(
        &self,
        block_pos: BlockPos,
        nbt: &NbtCompound,
        source: Option<(&Arc<dyn BlockEntity>, Option<u64>)>,
    ) {
        let chunk_pos = block_pos.chunk_position();
        self.level.read_chunk_sync(&chunk_pos, |chunk| {
            let mut pending = chunk
                .pending_block_entities
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // A listener or a concurrent removal can detach the entity during serialization.
            if let Some((entity, _)) = source
                && !self
                    .get_live_block_entity(&block_pos)
                    .is_some_and(|live| Arc::ptr_eq(&live, entity))
            {
                return;
            }
            pending.insert(block_pos, nbt.clone());
            let previous = chunk
                .block_entity_snapshot_revision
                .fetch_add(1, Ordering::Release);
            chunk.mark_dirty(true);
            // A save since the read may have written newer NBT and cleared the flag: save again.
            if let Some((entity, revision)) = source
                && revision != Some(previous)
                && let Some(changes) = entity.changes()
            {
                changes.mark_unsaved();
            }
            self.pending_block_entity_migrations.push(chunk_pos);
        });
    }

    pub(in crate::world) fn remove_empty_block_entity_chunk(&self, chunk: Vector2<i32>) {
        // Keep the live shard locked so a concurrent attach cannot lose its new queue.
        self.block_entities.remove_if(&chunk, |_, entities| {
            if !entities.is_empty() {
                return false;
            }
            self.changed_block_entities.remove_chunk(chunk);
            true
        });
    }

    pub fn remove_block_entity(&self, block_pos: &BlockPos) {
        let chunk_pos = block_pos.chunk_position();
        let remove_live = || {
            let detached = self
                .block_entities
                .get_mut(&chunk_pos)
                .and_then(|mut live| {
                    let removed = live.remove(block_pos);
                    if removed.as_ref().is_some_and(|entity| entity.is_ticking()) {
                        self.untrack_ticking_block_entity(chunk_pos, block_pos);
                    }
                    removed
                });
            if detached.is_some() {
                self.remove_empty_block_entity_chunk(chunk_pos);
            }
            detached
        };
        // The NBT copy also serves lazy loading; leaving it revives removed entities.
        let detached = self
            .level
            .read_chunk_sync(&chunk_pos, |chunk| {
                let mut pending = chunk
                    .pending_block_entities
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let removed = remove_live();
                let removed_pending = pending.remove(block_pos).is_some();
                if removed.is_some() || removed_pending {
                    self.custom_block_entity_data.remove(block_pos);
                    chunk.mark_dirty(true);
                }
                removed
            })
            .unwrap_or_else(|| {
                let removed = remove_live();
                if removed.is_some() {
                    self.custom_block_entity_data.remove(block_pos);
                }
                removed
            });
        if let Some(entity) = detached {
            entity.set_removed(self);
        }
        self.moving_blocks.untrack(block_pos);
    }

    /// Makes the saved moving blocks of a loaded chunk live in any range, like vanilla
    /// `registerAllBlockEntitiesAfterLevelLoad`, so they also finish in the ring.
    pub(in crate::world) fn restore_moving_blocks(&self, chunk_pos: Vector2<i32>) {
        let positions: Vec<BlockPos> = self
            .level
            .read_chunk_sync(&chunk_pos, |chunk| {
                chunk
                    .pending_block_entities
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .iter()
                    .filter(|(_, nbt)| nbt.get_string("id") == Some(PistonBlockEntity::ID))
                    .map(|(pos, _)| *pos)
                    .collect()
            })
            .unwrap_or_default();
        for pos in positions {
            self.get_block_entity(&pos);
        }
    }

    pub(in crate::world) fn migrate_pending_block_entities(&self, chunk_pos: Vector2<i32>) {
        let positions: Vec<BlockPos> = self
            .level
            .read_chunk_sync(&chunk_pos, |chunk| {
                chunk
                    .pending_block_entities
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .keys()
                    .copied()
                    .collect()
            })
            .unwrap_or_default();
        for pos in positions {
            let already_loaded = self
                .block_entities
                .get(&chunk_pos)
                .is_some_and(|m| m.contains_key(&pos));
            if !already_loaded && let Some(entity) = self.get_block_entity(&pos) {
                self.update_block_entity(&entity);
            }
        }
    }

    /// Refresh the chunk snapshot without sending a second packet for a queued block update.
    pub(crate) fn refresh_block_entity_nbt(&self, block_entity: &Arc<dyn BlockEntity>) {
        let block_pos = block_entity.get_position();
        let chunk_pos = block_pos.chunk_position();
        let revision = self.block_entity_snapshot_revision(chunk_pos);
        let block_entity_nbt = block_entity.chunk_data_nbt();
        if let Some(full_nbt) = Self::pending_block_entity_nbt(
            block_entity.as_ref(),
            block_pos,
            block_entity_nbt.as_ref(),
        ) {
            self.store_block_entity_nbt(block_pos, &full_nbt, Some((block_entity, revision)));
        } else {
            self.level.read_chunk_sync(&chunk_pos, |chunk| {
                chunk.mark_dirty(true);
            });
        }
    }

    pub(in crate::world) fn broadcast_block_entity_update(
        &self,
        chunk_pos: Vector2<i32>,
        block_pos: BlockPos,
        block_entity: &dyn BlockEntity,
    ) {
        let Some(nbt) = block_entity.update_packet_nbt() else {
            return;
        };
        match pumpkin_nbt::Nbt::from(nbt).try_write_unnamed() {
            Ok(bytes) => {
                self.broadcast_to_chunk(
                    chunk_pos,
                    &CBlockEntityData::new(
                        block_pos,
                        VarInt(block_entity.get_id() as i32),
                        bytes.as_ref().into(),
                    ),
                );
            }
            Err(error) => {
                error!("Failed to serialize block entity update at {block_pos:?}: {error}");
            }
        }
    }

    pub fn update_block_entity(&self, block_entity: &Arc<dyn BlockEntity>) {
        let block_pos = block_entity.get_position();
        let chunk_pos = block_pos.chunk_position();

        self.broadcast_block_entity_update(chunk_pos, block_pos, block_entity.as_ref());

        self.refresh_block_entity_nbt(block_entity);
        let state = self.get_block_state(&block_pos);
        if let Some(data) = bedrock_chest_block_actor(state.id, block_pos)
            .or_else(|| block_entity.bedrock_block_actor_data(state.id))
        {
            self.broadcast_to_chunk_bedrock(chunk_pos, &CBlockActorData::new(block_pos, data));
        }
    }
}
