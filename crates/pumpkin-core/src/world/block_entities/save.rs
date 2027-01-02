//! Writes changed block entities back to their chunk.

use crate::block::entities::BlockEntity;
use crate::block::entities::changes::ChangeQueues;
use crate::world::World;
use crate::world::redstone::moving_blocks::MovingBlocks;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_world::chunk::{ChunkData, io::Dirtiable};
use rustc_hash::FxHashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Registers before clearing dirty flags and stays registered through snapshot publication.
struct BlockEntitySave<'a>(&'a ChunkData);

impl<'a> BlockEntitySave<'a> {
    fn start(chunk: &'a ChunkData) -> Self {
        chunk
            .block_entity_saves_in_flight
            .fetch_add(1, Ordering::AcqRel);
        Self(chunk)
    }
}

impl Drop for BlockEntitySave<'_> {
    fn drop(&mut self) {
        self.0
            .block_entity_saves_in_flight
            .fetch_sub(1, Ordering::Release);
    }
}

impl World {
    fn serialize_block_entity_nbt(&self, block_entity: &dyn BlockEntity) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        block_entity.write_internal(&mut nbt);
        if let Some(custom_data) = self
            .custom_block_entity_data
            .get(&block_entity.get_position())
            && !custom_data.is_empty()
        {
            nbt.put_compound("PumpkinCustomData", custom_data.clone());
        }
        nbt
    }

    pub(in crate::world) fn write_block_entities_to_chunk(
        &self,
        chunk: &ChunkData,
        block_entities: &[impl AsRef<dyn BlockEntity>],
    ) {
        let chunk_pos = Vector2::new(chunk.x, chunk.z);
        let _saving = BlockEntitySave::start(chunk);
        loop {
            let revision = chunk.block_entity_snapshot_revision.load(Ordering::Acquire);
            let is_live = |live: &FxHashMap<BlockPos, Arc<dyn BlockEntity>>,
                           pos: &BlockPos,
                           entity: &dyn BlockEntity| {
                live.get(pos)
                    .is_some_and(|current| std::ptr::addr_eq(current.as_ref(), entity))
            };
            let mut serialized: Vec<_> = {
                let Some(live) = self.block_entities.get(&chunk_pos) else {
                    return;
                };
                block_entities
                    .iter()
                    .map(|entity| (entity.as_ref().get_position(), entity.as_ref()))
                    .filter(|(pos, entity)| is_live(&live, pos, *entity))
                    // Clear dirty before reading live state so a concurrent mutation isn't lost,
                    // but only while the entity is in this world: another one may own it by now.
                    .inspect(|(_, entity)| entity.clear_dirty())
                    .map(|(pos, entity)| (pos, entity, NbtCompound::new()))
                    .collect()
            };
            for (_, entity, nbt) in &mut serialized {
                *nbt = self.serialize_block_entity_nbt(*entity);
            }
            let mut pending = chunk
                .pending_block_entities
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // NBT takes live entity locks. Retry outside the pending map lock if another
            // writer published a snapshot while we were reading the live state.
            if chunk.block_entity_snapshot_revision.load(Ordering::Relaxed) != revision {
                continue;
            }
            let Some(live) = self.block_entities.get(&chunk_pos) else {
                return;
            };
            serialized.retain(|(pos, entity, _)| is_live(&live, pos, *entity));
            if serialized.is_empty() {
                return;
            }
            pending.extend(serialized.into_iter().map(|(pos, _, nbt)| (pos, nbt)));
            chunk
                .block_entity_snapshot_revision
                .fetch_add(1, Ordering::Release);
            chunk.mark_dirty(true);
            break;
        }
    }

    pub(in crate::world) fn sync_block_entities_to_chunk(
        &self,
        chunk: &ChunkData,
        remove_from_world: bool,
    ) {
        let chunk_pos = Vector2::new(chunk.x, chunk.z);
        let mut block_entities: Vec<Arc<dyn BlockEntity>> = {
            let Some(chunk_block_entities) = self.block_entities.get(&chunk_pos) else {
                return;
            };
            chunk_block_entities.values().cloned().collect()
        };
        if block_entities.is_empty() {
            return;
        }

        let needs_sync = chunk.is_dirty() || {
            let pending = chunk
                .pending_block_entities
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            block_entities.iter().any(|be| {
                let pos = be.get_position();
                pending.get(&pos).is_none_or(|saved| {
                    be.has_unsaved_changes(saved) || {
                        let saved_custom_data = saved
                            .get_compound("PumpkinCustomData")
                            .or_else(|| saved.get_compound("BukkitValues"))
                            .filter(|data| !data.is_empty());
                        let custom_data = self.custom_block_entity_data.get(&pos);
                        custom_data.as_deref().filter(|data| !data.is_empty()) != saved_custom_data
                    }
                })
            })
        }
        // Another save may have cleared the flags and drops its NBT if the entities are removed
        // below. Checked after the flags, because it registers before it clears them.
        || chunk.block_entity_saves_in_flight.load(Ordering::Acquire) != 0;
        if needs_sync {
            self.write_block_entities_to_chunk(chunk, &block_entities);
        }
        if remove_from_world {
            // TODO: a change since the check above is lost. Vanilla `ChunkMap.scheduleUnload` saves
            // and unloads in one server thread task; here removal has to block changes first.
            if let Some(mut live) = self.block_entities.get_mut(&chunk_pos) {
                // A clean unload also makes saved listeners eligible for promotion again.
                chunk
                    .block_entity_snapshot_revision
                    .fetch_add(1, Ordering::Release);
                block_entities.retain(|entity| {
                    let pos = entity.get_position();
                    if !live
                        .get(&pos)
                        .is_some_and(|current| Arc::ptr_eq(current, entity))
                    {
                        return false;
                    }
                    live.remove(&pos);
                    if MovingBlocks::is_moving_block(entity.as_ref()) {
                        self.moving_blocks.untrack(&pos);
                    }
                    if entity.is_ticking() {
                        self.untrack_ticking_block_entity(chunk_pos, &pos);
                    }
                    true
                });
                drop(live);
                for entity in block_entities {
                    entity.set_removed(self);
                }
            }
            self.remove_empty_block_entity_chunk(chunk_pos);
        }
    }

    /// Serializes the live block entities of a chunk back into that chunk's block
    /// entity data. The live map is the source of truth while a chunk is loaded -
    /// `get_block_entity` takes the saved NBT out of the chunk when it wakes an
    /// entity up - so this has to run before the chunk is dropped, or everything
    /// the entity did since it was loaded is lost.
    pub(in crate::world) fn save_block_entities(&self, chunk_pos: Vector2<i32>) {
        self.level.read_chunk_sync(&chunk_pos, |chunk| {
            self.sync_block_entities_to_chunk(chunk, false);
        });
    }

    #[cfg(test)]
    pub(crate) fn flush_block_entities(self: &Arc<Self>) {
        self.flush_changed_block_entities(|queues| queues.drain_matching(|_| true));
    }

    /// Flush only the active chunks owned by this turn, including changes made by callbacks.
    pub(in crate::world) fn flush_block_entities_in<'a>(
        self: &Arc<Self>,
        chunks: impl Iterator<Item = &'a Vector2<i32>> + Clone,
    ) {
        self.flush_changed_block_entities(move |queues| queues.drain(chunks.clone()));
    }

    pub(in crate::world) fn flush_changed_block_entities(
        self: &Arc<Self>,
        drain: impl Fn(&ChangeQueues) -> Vec<BlockPos>,
    ) {
        /// Rounds before the rest waits for the next tick, in case callbacks keep changing
        /// each other.
        const MAX_ROUNDS: usize = 64;
        let mut unsaved = Vec::new();
        // The chunk system can take a published chunk back for relighting, with its entities
        // still live. Marked again after the drain, so they wait for the next tick.
        let mut skipped_comparators = Vec::new();
        let mut skipped_saves = Vec::new();
        // A comparator callback can change another entity, so drain until nothing is queued.
        for _ in 0..MAX_ROUNDS {
            let mut batch = drain(&self.changed_block_entities);
            if batch.is_empty() {
                break;
            }
            // Pushed from parallel ticks, so sort for a stable update order.
            batch.sort_unstable_by_key(|pos| (pos.0.x, pos.0.z, pos.0.y));
            batch.dedup();
            for pos in batch {
                // Taken under the shard lock, so not from an entity that moved to another world.
                let taken = self
                    .block_entities
                    .get(&pos.chunk_position())
                    .and_then(|live| {
                        let be = live.get(&pos)?;
                        Some((be.clone(), be.changes()?.take_pending()))
                    });
                // Removed or unloaded since it was queued.
                let Some((be, pending)) = taken else {
                    continue;
                };
                // Vanilla `BlockEntity.setChanged` -> `Level.updateNeighbourForOutputSignal`.
                if pending.comparator {
                    if let Some(state_id) = self.get_block_state_id_if_loaded(&pos) {
                        self.update_neighbour_for_output_signal(&pos, state_id.to_block());
                    } else {
                        skipped_comparators.push(be.clone());
                    }
                }
                if pending.unsaved {
                    unsaved.push(be);
                }
            }
        }
        unsaved.sort_unstable_by_key(|be| {
            let pos = be.get_position();
            (
                pos.chunk_position().x,
                pos.chunk_position().y,
                pos.0.x,
                pos.0.z,
                pos.0.y,
            )
        });
        unsaved.dedup_by(|a, b| Arc::ptr_eq(a, b));
        // A callback can save an entity it changed.
        unsaved.retain(|be| be.is_dirty());
        for group in unsaved
            .chunk_by(|a, b| a.get_position().chunk_position() == b.get_position().chunk_position())
        {
            let chunk_pos = group[0].get_position().chunk_position();
            let written = self.level.read_chunk_sync(&chunk_pos, |chunk| {
                self.write_block_entities_to_chunk(chunk, group);
            });
            if written.is_none() {
                skipped_saves.extend_from_slice(group);
            }
        }
        for changes in skipped_comparators.iter().filter_map(|be| be.changes()) {
            changes.mark_comparator();
        }
        for changes in skipped_saves.iter().filter_map(|be| be.changes()) {
            changes.mark_unsaved();
        }
    }

    pub(in crate::world) fn block_entity_snapshot_revision(
        &self,
        chunk_pos: Vector2<i32>,
    ) -> Option<u64> {
        self.level.read_chunk_sync(&chunk_pos, |chunk| {
            chunk.block_entity_snapshot_revision.load(Ordering::Acquire)
        })
    }
}
