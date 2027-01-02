//! Tracks which block entities tick and collects them for a tick.

use crate::block::entities::BlockEntity;
use crate::world::World;
use crate::world::chunks::active_chunks::TickingChunks;
use crate::world::redstone::moving_blocks::MovingBlocks;
use dashmap::DashMap;
use pumpkin_data::Block;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_world::chunk::ChunkData;
use rustc_hash::{FxBuildHasher, FxHashMap};
use std::sync::Arc;

impl World {
    pub(in crate::world) fn ring_moving_blocks(&self, active: &TickingChunks) -> Vec<BlockPos> {
        // Clean the shared index once before distributing pistons across regions.
        self.moving_blocks.prune_unloaded(self);
        self.moving_blocks.in_chunks(|pos| {
            active.includes(pos)
                && !active.area.contains(&pos)
                && active.area.in_block_ticking_range(pos)
        })
    }

    /// Block events also start pistons one chunk beyond entity ticking range.
    // TODO: vanilla also ticks other block entities in the ring.
    pub(in crate::world) fn block_entities_to_tick(
        self: &Arc<Self>,
        active: &TickingChunks,
    ) -> Vec<Arc<dyn BlockEntity>> {
        let mut block_entities = Self::active_block_entities(&self.ticking_block_entities, active);
        block_entities.extend(
            self.ring_moving_blocks(active)
                .iter()
                .filter_map(|pos| self.get_live_block_entity(pos))
                .filter(|be| MovingBlocks::is_moving_block(be.as_ref())),
        );
        self.retain_ready_block_entities(&mut block_entities);
        block_entities
    }

    pub(in crate::world) fn retain_ready_block_entities(
        self: &Arc<Self>,
        block_entities: &mut Vec<Arc<dyn BlockEntity>>,
    ) {
        // Moving pistons must see saved entities before their first collision pass.
        if !self.moving_blocks.is_empty() {
            block_entities.retain(|entity| {
                if !MovingBlocks::is_moving_block(entity.as_ref()) {
                    return true;
                }
                let chunk = entity.get_position().chunk_position();
                if self.level.are_entities_loaded(chunk) {
                    return true;
                }
                self.request_entity_chunk(chunk);
                false
            });
        }
    }

    fn active_block_entities(
        entities: &DashMap<Vector2<i32>, FxHashMap<BlockPos, Arc<dyn BlockEntity>>, FxBuildHasher>,
        active_chunks: &TickingChunks,
    ) -> Vec<Arc<dyn BlockEntity>> {
        let mut snapshot = Vec::new();
        if entities.len() < active_chunks.area.len() {
            for chunk in entities {
                if active_chunks.contains(*chunk.key()) {
                    snapshot.extend(chunk.values().cloned());
                }
            }
        } else {
            for pos in active_chunks
                .area
                .iter()
                .filter(|&&pos| active_chunks.includes(pos))
            {
                if let Some(chunk) = entities.get(pos) {
                    snapshot.extend(chunk.values().cloned());
                }
            }
        }
        snapshot
    }

    pub(in crate::world) fn refresh_heart_ticker(&self, chunk: &ChunkData, pos: BlockPos) {
        use pumpkin_data::block_properties::{CreakingHeartLikeProperties, CreakingHeartState};

        // Keep the same lock order as block replacement: section, live entities, tickers.
        chunk.section.with_blocks(|sections| {
            let y = (pos.0.y - chunk.section.min_y) as usize;
            let Some(section) = sections.get(y / pumpkin_world::chunk::CHUNK_WIDTH) else {
                return;
            };
            let local = pos.section_relative_position();
            let state = section.get(local.x as usize, local.y as usize, local.z as usize);
            if state.to_block() != &Block::CREAKING_HEART {
                return;
            }
            let chunk_pos = pos.chunk_position();
            if let Some(live) = self.block_entities.get(&chunk_pos)
                && let Some(entity) = live.get(&pos)
            {
                if CreakingHeartLikeProperties::from_state_id(state).creaking_heart_state
                    == CreakingHeartState::Uprooted
                {
                    self.untrack_ticking_block_entity(chunk_pos, &pos);
                } else {
                    self.track_ticking_block_entity(chunk_pos, pos, entity);
                }
            }
        });
    }

    pub(in crate::world) fn track_ticking_block_entity(
        &self,
        chunk_pos: Vector2<i32>,
        block_pos: BlockPos,
        block_entity: &Arc<dyn BlockEntity>,
    ) {
        if block_entity.is_ticking() {
            self.ticking_block_entities
                .entry(chunk_pos)
                .or_default()
                .insert(block_pos, block_entity.clone());
        } else {
            self.untrack_ticking_block_entity(chunk_pos, &block_pos);
        }
    }

    pub(in crate::world) fn untrack_ticking_block_entity(
        &self,
        chunk_pos: Vector2<i32>,
        block_pos: &BlockPos,
    ) {
        let removed = self
            .ticking_block_entities
            .get_mut(&chunk_pos)
            .is_some_and(|mut live| live.remove(block_pos).is_some());
        if removed {
            self.ticking_block_entities
                .remove_if(&chunk_pos, |_, entities| entities.is_empty());
        }
    }
}
