//! Cached facts about the world that [entity islands](super::entity_islands) read.

use crate::entity::EntityBase;
use crate::world::World;
use pumpkin_data::entity::EntityType;
use std::sync::Arc;
use std::sync::atomic::Ordering;

impl World {
    #[must_use]
    pub(crate) fn has_any_poi_cached(&self) -> bool {
        self.has_any_poi_cached.load(Ordering::Acquire)
    }

    pub(crate) fn mark_poi_active(&self) {
        self.has_any_poi_cached.store(true, Ordering::Release);
    }

    #[must_use]
    pub(crate) fn has_any_raid_cached(&self) -> bool {
        self.has_any_raid_cached.load(Ordering::Acquire)
    }

    pub(crate) fn mark_raid_active(&self) {
        self.has_any_raid_cached.store(true, Ordering::Release);
    }

    #[must_use]
    pub(crate) fn any_player_hero_of_village_cached(&self) -> bool {
        self.any_player_hero_of_village_cached
            .load(Ordering::Acquire)
    }

    pub(crate) fn mark_hero_of_village_active(&self) {
        self.any_player_hero_of_village_cached
            .store(true, Ordering::Release);
    }

    #[must_use]
    pub(crate) fn any_trading_or_sleeping_villager_cached(&self) -> bool {
        self.any_trading_or_sleeping_villager_cached
            .load(Ordering::Acquire)
    }

    pub(crate) fn mark_trading_or_sleeping_villager_active(&self) {
        self.any_trading_or_sleeping_villager_cached
            .store(true, Ordering::Release);
    }

    pub(in crate::world) fn refresh_island_world_caches(&self, entities: &[Arc<dyn EntityBase>]) {
        let has_poi = self
            .portal_poi
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .has_any_poi();
        self.has_any_poi_cached.store(has_poi, Ordering::Release);
        let has_raid = !self
            .raids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .raid_map
            .is_empty();
        self.has_any_raid_cached.store(has_raid, Ordering::Release);
        let all_players = self.players.load();
        let any_hero = all_players.iter().any(|player| {
            player
                .living_entity
                .has_effect(&pumpkin_data::effect::StatusEffect::HERO_OF_THE_VILLAGE)
        });
        self.any_player_hero_of_village_cached
            .store(any_hero, Ordering::Release);
        let any_busy_villager = !has_poi
            && entities.iter().any(|entity| {
                entity.get_entity().entity_type == &EntityType::VILLAGER
                    && entity
                        .cast_any()
                        .downcast_ref::<crate::entity::passive::villager::VillagerEntity>()
                        .is_some_and(|villager| {
                            villager.is_trading.load(Ordering::Relaxed) || villager.is_sleeping()
                        })
            });
        self.any_trading_or_sleeping_villager_cached
            .store(any_busy_villager, Ordering::Release);
    }
}
