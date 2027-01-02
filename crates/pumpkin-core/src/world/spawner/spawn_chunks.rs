//! Counts the chunks near players, which scales the mob caps.

use crate::world::World;
use crate::world::spawner::natural_spawner;
use pumpkin_util::math::vector2::Vector2;
use rustc_hash::FxHashMap;

#[cfg(test)]
pub(in crate::world) fn natural_spawn_chunk_count(
    player_chunks: impl Iterator<Item = Vector2<i32>>,
) -> i32 {
    NaturalSpawnChunkCache::default().count(player_chunks.collect())
}

#[derive(Default)]
pub(in crate::world) struct NaturalSpawnChunkCache {
    player_chunks: Vec<Vector2<i32>>,
    watcher_counts: FxHashMap<Vector2<i32>, u32>,
}

impl NaturalSpawnChunkCache {
    pub(in crate::world) fn count(&mut self, mut player_chunks: Vec<Vector2<i32>>) -> i32 {
        player_chunks.sort_unstable_by_key(|pos| (pos.x, pos.y));
        player_chunks.dedup();
        if self.player_chunks != player_chunks {
            let offsets = pumpkin_data::chunk_view_lut::get_chebyshev_square(
                natural_spawner::SPAWN_DISTANCE_CHUNK,
            );
            let mut i = 0;
            let mut j = 0;
            while i < self.player_chunks.len() || j < player_chunks.len() {
                let cmp = match (self.player_chunks.get(i), player_chunks.get(j)) {
                    (Some(a), Some(b)) => (a.x, a.y).cmp(&(b.x, b.y)),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => break,
                };
                match cmp {
                    std::cmp::Ordering::Equal => {
                        i += 1;
                        j += 1;
                    }
                    std::cmp::Ordering::Less => {
                        let old = self.player_chunks[i];
                        for &(dx, dz) in offsets {
                            let pos = old.add_raw(i32::from(dx), i32::from(dz));
                            if let std::collections::hash_map::Entry::Occupied(mut entry) =
                                self.watcher_counts.entry(pos)
                            {
                                *entry.get_mut() -= 1;
                                if *entry.get() == 0 {
                                    entry.remove();
                                }
                            }
                        }
                        i += 1;
                    }
                    std::cmp::Ordering::Greater => {
                        let new = player_chunks[j];
                        for &(dx, dz) in offsets {
                            let pos = new.add_raw(i32::from(dx), i32::from(dz));
                            *self.watcher_counts.entry(pos).or_default() += 1;
                        }
                        j += 1;
                    }
                }
            }
            self.player_chunks = player_chunks;
        }
        self.watcher_counts.len() as i32
    }
}

impl World {
    pub(in crate::world) fn count_natural_spawn_chunks(
        &self,
        player_chunks: impl Iterator<Item = Vector2<i32>>,
    ) -> i32 {
        self.natural_spawn_chunk_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .count(player_chunks.collect())
    }
}
