use super::BlockEntity;
use super::trial_spawner::PlayerDetector;
use crate::entity::ai::util::RandomExt;
use crate::entity::item::ItemEntity;
use crate::entity::player::Player;
use crate::entity::{Entity, EntityBase};
use crate::world::World;
use crate::world::loot::{LootContextParameters, generate_loot_from_handle};
use indexmap::IndexSet;
use pumpkin_data::Block;
use pumpkin_data::attributes::Attributes;
use pumpkin_data::block_properties::{VaultLikeProperties, VaultState};
use pumpkin_data::entity::EntityType;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::statistic::StatisticCategory;
use pumpkin_data::world::WorldEvent;
use pumpkin_inventory::screen_handler::InventoryPlayer;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::{chunk::io::Dirtiable, world::BlockFlags};
use rand::RngExt;
use std::sync::{Arc, Mutex, MutexGuard};
use uuid::Uuid;

/// `VaultBlockEntity.Server.UNLOCKING_DELAY_TICKS`
const UNLOCKING_DELAY_TICKS: i64 = 14;
/// `VaultBlockEntity.Server.INSERT_FAIL_SOUND_BUFFER_TICKS`
const INSERT_FAIL_SOUND_BUFFER_TICKS: i64 = 15;
/// `VaultBlockEntity.Server.DISPLAY_CYCLE_TICK_RATE`
const DISPLAY_CYCLE_TICK_RATE: i64 = 20;
/// `VaultState.UPDATE_CONNECTED_PLAYERS_TICK_RATE`
const UPDATE_CONNECTED_PLAYERS_TICK_RATE: i64 = 20;
/// `VaultState.DELAY_BEFORE_FIRST_EJECTION_TICKS`, `DELAY_BETWEEN_EJECTIONS_TICKS` and
/// `DELAY_AFTER_LAST_EJECTION_TICKS` are all 20.
const EJECTION_DELAY_TICKS: i64 = 20;
/// `VaultServerData.MAX_REWARD_PLAYERS`
const MAX_REWARD_PLAYERS: usize = 128;
/// `VaultConfig.DEFAULT.lootTable()`: `BuiltInLootTables.TRIAL_CHAMBERS_REWARD`.
const DEFAULT_LOOT_TABLE: &str = "minecraft:chests/trial_chambers/reward";
/// `VaultConfig.DEFAULT.activationRange()`
const DEFAULT_ACTIVATION_RANGE: f64 = 4.0;
/// `VaultConfig.DEFAULT.deactivationRange()`
const DEFAULT_DEACTIVATION_RANGE: f64 = 4.5;
/// `VaultConfig.playerDetector`. `entitySelector` is always `SELECT_FROM_LEVEL`, the world's players.
const PLAYER_DETECTOR: PlayerDetector = PlayerDetector::IncludingCreativePlayers;

/// `UUIDUtil.CODEC_LINKED_SET` in a lenient field: one bad entry drops the whole set.
fn read_uuid_set(nbt: &NbtCompound, name: &str) -> IndexSet<Uuid> {
    nbt.get_list(name)
        .and_then(|list| list.iter().map(NbtTag::extract_uuid).collect())
        .unwrap_or_default()
}

fn write_uuid_set(nbt: &mut NbtCompound, name: &str, uuids: &IndexSet<Uuid>) {
    if !uuids.is_empty() {
        nbt.put_list(name, uuids.iter().map(|id| NbtTag::uuid(*id)).collect());
    }
}

/// `VaultConfig`, with `VaultConfig.DEFAULT` when the `config` tag is absent or invalid.
struct VaultConfig {
    loot_table: String,
    activation_range: f64,
    deactivation_range: f64,
    key_item: ItemStack,
    override_loot_table_to_display: Option<String>,
}

impl Default for VaultConfig {
    fn default() -> Self {
        Self {
            loot_table: DEFAULT_LOOT_TABLE.to_owned(),
            activation_range: DEFAULT_ACTIVATION_RANGE,
            deactivation_range: DEFAULT_DEACTIVATION_RANGE,
            key_item: ItemStack::new(1, &Item::TRIAL_KEY),
            override_loot_table_to_display: None,
        }
    }
}

impl VaultConfig {
    /// `VaultConfig.CODEC`, including `validate`.
    fn from_nbt(nbt: &NbtCompound) -> Self {
        let activation_range = nbt
            .get_numeric_double("activation_range")
            .unwrap_or(DEFAULT_ACTIVATION_RANGE);
        let deactivation_range = nbt
            .get_numeric_double("deactivation_range")
            .unwrap_or(DEFAULT_DEACTIVATION_RANGE);
        if activation_range > deactivation_range {
            return Self::default();
        }
        Self {
            loot_table: nbt
                .get_string("loot_table")
                .unwrap_or(DEFAULT_LOOT_TABLE)
                .to_owned(),
            activation_range,
            deactivation_range,
            // `ItemStack.lenientOptionalFieldOf("key_item")` reads an absent or bad key as empty.
            key_item: nbt
                .get_compound("key_item")
                .and_then(ItemStack::read_item_stack)
                .unwrap_or_else(|| ItemStack::EMPTY.clone()),
            override_loot_table_to_display: nbt
                .get_string("override_loot_table_to_display")
                .map(str::to_owned),
        }
    }

    /// `VaultConfig.CODEC` encoding: fields equal to their default are left out.
    fn to_nbt(&self) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        if self.loot_table != DEFAULT_LOOT_TABLE {
            nbt.put_string("loot_table", self.loot_table.clone());
        }
        if self.activation_range != DEFAULT_ACTIVATION_RANGE {
            nbt.put_double("activation_range", self.activation_range);
        }
        if self.deactivation_range != DEFAULT_DEACTIVATION_RANGE {
            nbt.put_double("deactivation_range", self.deactivation_range);
        }
        if let Some(key_item) = self.key_item.to_nbt() {
            nbt.put_compound("key_item", key_item);
        }
        if let Some(loot_table) = &self.override_loot_table_to_display {
            nbt.put_string("override_loot_table_to_display", loot_table.clone());
        }
        nbt
    }

    /// `VaultBlockEntity.Server.canEjectReward`
    const fn can_eject_reward(&self, state: VaultState) -> bool {
        !self.key_item.is_empty() && !matches!(state, VaultState::Inactive)
    }

    /// `VaultBlockEntity.Server.isValidToInsert`
    fn is_valid_to_insert(&self, stack: &ItemStack) -> bool {
        stack.are_items_and_components_equal(&self.key_item)
            && stack.item_count >= self.key_item.item_count
    }
}

/// `VaultServerData`
#[derive(Default)]
struct VaultServerData {
    rewarded_players: IndexSet<Uuid>,
    state_updating_resumes_at: i64,
    items_to_eject: Vec<ItemStack>,
    /// Not saved.
    last_insert_fail_timestamp: i64,
    total_ejections_needed: i32,
    is_dirty: bool,
}

impl VaultServerData {
    /// `VaultServerData.CODEC`
    fn from_nbt(nbt: &NbtCompound) -> Self {
        Self {
            rewarded_players: read_uuid_set(nbt, "rewarded_players"),
            state_updating_resumes_at: nbt.get_long("state_updating_resumes_at").unwrap_or(0),
            items_to_eject: nbt
                .get_list("items_to_eject")
                .and_then(|list| {
                    list.iter()
                        .map(|tag| tag.extract_compound().and_then(ItemStack::read_item_stack))
                        .collect()
                })
                .unwrap_or_default(),
            last_insert_fail_timestamp: 0,
            total_ejections_needed: nbt.get_numeric_int("total_ejections_needed").unwrap_or(0),
            is_dirty: false,
        }
    }

    fn to_nbt(&self) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        write_uuid_set(&mut nbt, "rewarded_players", &self.rewarded_players);
        if self.state_updating_resumes_at != 0 {
            nbt.put_long("state_updating_resumes_at", self.state_updating_resumes_at);
        }
        if !self.items_to_eject.is_empty() {
            let items = self
                .items_to_eject
                .iter()
                .filter_map(ItemStack::to_nbt)
                .map(NbtTag::Compound)
                .collect();
            nbt.put_list("items_to_eject", items);
        }
        if self.total_ejections_needed != 0 {
            nbt.put_int("total_ejections_needed", self.total_ejections_needed);
        }
        nbt
    }

    /// The buffer check of `VaultBlockEntity.Server.playInsertFailSound`: returns whether the
    /// sound plays, and then records `now` as `lastInsertFailTimestamp`.
    const fn try_record_insert_fail(&mut self, now: i64) -> bool {
        if now < self.last_insert_fail_timestamp + INSERT_FAIL_SOUND_BUFFER_TICKS {
            return false;
        }
        self.last_insert_fail_timestamp = now;
        true
    }

    /// `VaultServerData.addToRewardedPlayers`
    fn add_to_rewarded_players(&mut self, player_id: Uuid) {
        self.rewarded_players.insert(player_id);
        if self.rewarded_players.len() > MAX_REWARD_PLAYERS {
            self.rewarded_players.shift_remove_index(0);
        }
        self.is_dirty = true;
    }

    /// `VaultServerData.pauseStateUpdatingUntil`
    const fn pause_state_updating_until(&mut self, resumes_at: i64) {
        self.state_updating_resumes_at = resumes_at;
        self.is_dirty = true;
    }

    /// `VaultServerData.markEjectionFinished`
    const fn mark_ejection_finished(&mut self) {
        self.total_ejections_needed = 0;
        self.is_dirty = true;
    }

    /// `VaultServerData.setItemsToEject`
    fn set_items_to_eject(&mut self, items: Vec<ItemStack>) {
        self.items_to_eject = items;
        self.total_ejections_needed = self.items_to_eject.len() as i32;
        self.is_dirty = true;
    }

    /// `VaultServerData.getNextItemToEject`
    fn next_item_to_eject(&self) -> ItemStack {
        self.items_to_eject
            .last()
            .unwrap_or(ItemStack::EMPTY)
            .clone()
    }

    /// `VaultServerData.popNextItemToEject`
    fn pop_next_item_to_eject(&mut self) -> ItemStack {
        let Some(stack) = self.items_to_eject.pop() else {
            return ItemStack::EMPTY.clone();
        };
        self.is_dirty = true;
        stack
    }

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

/// `VaultSharedData`: what the client renders, sent as `shared_data`.
struct VaultSharedData {
    display_item: ItemStack,
    connected_players: IndexSet<Uuid>,
    connected_particles_range: f64,
    is_dirty: bool,
}

impl Default for VaultSharedData {
    fn default() -> Self {
        Self {
            display_item: ItemStack::EMPTY.clone(),
            connected_players: IndexSet::new(),
            connected_particles_range: DEFAULT_DEACTIVATION_RANGE,
            is_dirty: false,
        }
    }
}

impl VaultSharedData {
    /// `VaultSharedData.CODEC`
    fn from_nbt(nbt: &NbtCompound) -> Self {
        Self {
            display_item: nbt
                .get_compound("display_item")
                .and_then(ItemStack::read_item_stack)
                .unwrap_or_else(|| ItemStack::EMPTY.clone()),
            connected_players: read_uuid_set(nbt, "connected_players"),
            connected_particles_range: nbt
                .get_double("connected_particles_range")
                .unwrap_or(DEFAULT_DEACTIVATION_RANGE),
            is_dirty: false,
        }
    }

    fn to_nbt(&self) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        if let Some(item) = self.display_item.to_nbt() {
            nbt.put_compound("display_item", item);
        }
        write_uuid_set(&mut nbt, "connected_players", &self.connected_players);
        if self.connected_particles_range != DEFAULT_DEACTIVATION_RANGE {
            nbt.put_double("connected_particles_range", self.connected_particles_range);
        }
        nbt
    }

    const fn has_display_item(&self) -> bool {
        !self.display_item.is_empty()
    }

    /// `VaultSharedData.setDisplayItem`
    fn set_display_item(&mut self, stack: &ItemStack) {
        if !self.display_item.are_equal(stack) {
            self.display_item = stack.clone();
            self.is_dirty = true;
        }
    }

    /// `VaultSharedData.updateConnectedPlayersWithinRange`
    fn update_connected_players_within_range(
        &mut self,
        world: &World,
        pos: BlockPos,
        rewarded_players: &IndexSet<Uuid>,
        limit: f64,
    ) {
        let current: IndexSet<Uuid> = PLAYER_DETECTOR
            .detect(world, pos, limit)
            .into_iter()
            .filter(|id| !rewarded_players.contains(id))
            .collect();
        // Set equality, order ignored.
        if self.connected_players != current {
            self.connected_players = current;
            self.is_dirty = true;
        }
    }
}

#[derive(Default)]
struct VaultData {
    server: VaultServerData,
    shared: VaultSharedData,
}

pub struct VaultBlockEntity {
    pub position: BlockPos,
    config: VaultConfig,
    data: Mutex<VaultData>,
}

impl BlockEntity for VaultBlockEntity {
    fn resource_location(&self) -> &'static str {
        Self::ID
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `VaultBlockEntity.loadAdditional`
    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let mut server = nbt
            .get_compound("server_data")
            .map(VaultServerData::from_nbt)
            .unwrap_or_default();
        // `VaultServerData.set` does not copy `total_ejections_needed`.
        server.total_ejections_needed = 0;
        Self {
            position,
            config: nbt
                .get_compound("config")
                .map(VaultConfig::from_nbt)
                .unwrap_or_default(),
            data: Mutex::new(VaultData {
                server,
                shared: nbt
                    .get_compound("shared_data")
                    .map(VaultSharedData::from_nbt)
                    .unwrap_or_default(),
            }),
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_compound("config", self.config.to_nbt());
        let data = self.lock_data();
        nbt.put_compound("shared_data", data.shared.to_nbt());
        nbt.put_compound("server_data", data.server.to_nbt());
    }

    /// `VaultBlockEntity.Server.tick`
    fn tick(&self, world: &Arc<World>) {
        let (block, state_id) = world.get_block_and_state_id(&self.position);
        if block != &Block::VAULT {
            return;
        }
        let props = VaultLikeProperties::from_state_id(state_id);
        let current_state = props.vault_state;
        let now = world.get_world_age();
        let mut next_state = current_state;
        let mut ejected = None;
        {
            let mut data = self.lock_data();
            if now % DISPLAY_CYCLE_TICK_RATE == 0 && current_state == VaultState::Active {
                self.cycle_display_item_from_loot_table(world, current_state, &mut data.shared);
            }
            if now >= data.server.state_updating_resumes_at {
                (next_state, ejected) =
                    self.tick_and_get_next(world, current_state, now, &mut data);
            }
        }
        if let Some((stack, progress)) = ejected {
            Self::eject_result_item(world, self.position, stack, progress);
        }
        if next_state != current_state {
            self.set_vault_state(world, block, props, next_state);
        }

        let (server_dirty, shared_dirty) = {
            let mut data = self.lock_data();
            let dirty = (data.server.is_dirty, data.shared.is_dirty);
            data.server.is_dirty = false;
            data.shared.is_dirty = false;
            dirty
        };
        if shared_dirty {
            // `setChanged` plus `sendBlockUpdated`: saves and sends the update packet.
            if let Some(block_entity) = world.get_block_entity(&self.position) {
                world.update_block_entity(&block_entity);
            }
        } else if server_dirty {
            world
                .level
                .read_chunk_sync(&self.position.chunk_position(), |chunk| {
                    chunk.mark_dirty(true);
                });
        }
    }

    /// `VaultBlockEntity.getUpdateTag`
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        nbt.put_compound("shared_data", self.lock_data().shared.to_nbt());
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
            config: VaultConfig::default(),
            data: Mutex::new(VaultData::default()),
        }
    }

    fn lock_data(&self) -> MutexGuard<'_, VaultData> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `VaultState.tickAndGetNext`. Returns the next state and the item to eject with its
    /// ejection progress, so the item spawns after the lock is released.
    fn tick_and_get_next(
        &self,
        world: &World,
        state: VaultState,
        now: i64,
        data: &mut VaultData,
    ) -> (VaultState, Option<(ItemStack, f32)>) {
        match state {
            VaultState::Inactive => (
                self.update_state_for_connected_players(
                    world,
                    now,
                    data,
                    self.config.activation_range,
                ),
                None,
            ),
            VaultState::Active => (
                self.update_state_for_connected_players(
                    world,
                    now,
                    data,
                    self.config.deactivation_range,
                ),
                None,
            ),
            VaultState::Unlocking => {
                data.server
                    .pause_state_updating_until(now + EJECTION_DELAY_TICKS);
                (VaultState::Ejecting, None)
            }
            VaultState::Ejecting => {
                if data.server.items_to_eject.is_empty() {
                    data.server.mark_ejection_finished();
                    (
                        self.update_state_for_connected_players(
                            world,
                            now,
                            data,
                            self.config.deactivation_range,
                        ),
                        None,
                    )
                } else {
                    let progress = data.server.ejection_progress();
                    let stack = data.server.pop_next_item_to_eject();
                    let next = data.server.next_item_to_eject();
                    data.shared.set_display_item(&next);
                    data.server
                        .pause_state_updating_until(now + EJECTION_DELAY_TICKS);
                    (VaultState::Ejecting, Some((stack, progress)))
                }
            }
        }
    }

    /// `VaultState.updateStateForConnectedPlayers`
    fn update_state_for_connected_players(
        &self,
        world: &World,
        now: i64,
        data: &mut VaultData,
        range: f64,
    ) -> VaultState {
        let VaultData { server, shared } = data;
        shared.update_connected_players_within_range(
            world,
            self.position,
            &server.rewarded_players,
            range,
        );
        server.pause_state_updating_until(now + UPDATE_CONNECTED_PLAYERS_TICK_RATE);
        if shared.connected_players.is_empty() {
            VaultState::Inactive
        } else {
            VaultState::Active
        }
    }

    /// `VaultBlockEntity.Server.cycleDisplayItemFromLootTable`
    fn cycle_display_item_from_loot_table(
        &self,
        world: &World,
        state: VaultState,
        shared: &mut VaultSharedData,
    ) {
        if !self.config.can_eject_reward(state) {
            shared.set_display_item(ItemStack::EMPTY);
            return;
        }
        let loot_table = self
            .config
            .override_loot_table_to_display
            .as_deref()
            .unwrap_or(&self.config.loot_table);
        let display_item = self.random_display_item_from_loot_table(world, loot_table);
        shared.set_display_item(&display_item);
    }

    /// `VaultBlockEntity.Server.getRandomDisplayItemFromLootTable`
    fn random_display_item_from_loot_table(&self, world: &World, loot_table: &str) -> ItemStack {
        let Some(handle) = world.get_loot_table(loot_table) else {
            return ItemStack::EMPTY.clone();
        };
        let params = LootContextParameters {
            world: Some(world),
            position: Some(self.position.to_centered_f64()),
            ..Default::default()
        };
        let mut rng = rand::rng();
        let mut results = generate_loot_from_handle(&handle, rng.random(), &params);
        if results.is_empty() {
            return ItemStack::EMPTY.clone();
        }
        let index = rng.random_range(0..results.len());
        results.swap_remove(index)
    }

    /// `VaultBlockEntity.Server.tryInsertKey`
    pub fn try_insert_key(
        &self,
        world: &Arc<World>,
        block: &Block,
        props: VaultLikeProperties,
        player: &Arc<Player>,
        stack: &mut ItemStack,
    ) {
        if !self.config.can_eject_reward(props.vault_state) {
            return;
        }
        if !self.config.is_valid_to_insert(stack) {
            self.play_insert_fail_sound(world, Sound::BlockVaultInsertItemFail);
            return;
        }
        let player_id = player.gameprofile.id;
        if self
            .lock_data()
            .server
            .rewarded_players
            .contains(&player_id)
        {
            self.play_insert_fail_sound(world, Sound::BlockVaultRejectRewardedPlayer);
            return;
        }
        let items_to_eject = self.resolve_items_to_eject(world, player, stack);
        if items_to_eject.is_empty() {
            return;
        }
        player.increment_stat(StatisticCategory::Used, i32::from(stack.item.id), 1);
        // `ItemStack.consume`: kept with infinite materials.
        if !player.has_infinite_materials() {
            stack.decrement(self.config.key_item.item_count);
        }
        self.unlock(world, block, props, items_to_eject);
        let mut data = self.lock_data();
        let VaultData { server, shared } = &mut *data;
        server.add_to_rewarded_players(player_id);
        shared.update_connected_players_within_range(
            world,
            self.position,
            &server.rewarded_players,
            self.config.deactivation_range,
        );
    }

    /// `VaultBlockEntity.Server.playInsertFailSound`
    fn play_insert_fail_sound(&self, world: &World, sound: Sound) {
        let now = world.get_world_age();
        let play = self.lock_data().server.try_record_insert_fail(now);
        if play {
            world.play_block_sound(sound, SoundCategory::Blocks, self.position);
        }
    }

    /// `VaultBlockEntity.Server.resolveItemsToEject`
    fn resolve_items_to_eject(
        &self,
        world: &World,
        player: &Arc<Player>,
        inserted: &ItemStack,
    ) -> Vec<ItemStack> {
        let Some(handle) = world.get_loot_table(&self.config.loot_table) else {
            return Vec::new();
        };
        let params = LootContextParameters {
            world: Some(world),
            position: Some(self.position.to_centered_f64()),
            luck: player.living_entity.get_attribute_value(&Attributes::LUCK) as f32,
            this_entity: Some(player.as_ref() as &dyn EntityBase),
            tool: Some(inserted.clone()),
            ..Default::default()
        };
        generate_loot_from_handle(&handle, rand::random(), &params)
    }

    /// `VaultBlockEntity.Server.unlock`
    fn unlock(
        &self,
        world: &Arc<World>,
        block: &Block,
        props: VaultLikeProperties,
        items_to_eject: Vec<ItemStack>,
    ) {
        let mut data = self.lock_data();
        data.server.set_items_to_eject(items_to_eject);
        let next = data.server.next_item_to_eject();
        data.shared.set_display_item(&next);
        data.server
            .pause_state_updating_until(world.get_world_age() + UNLOCKING_DELAY_TICKS);
        drop(data);
        self.set_vault_state(world, block, props, VaultState::Unlocking);
    }

    /// `VaultBlockEntity.Server.setVaultState`, then `VaultState.onTransition`
    /// (`onExit` of the old state, `onEnter` of the new one).
    fn set_vault_state(
        &self,
        world: &Arc<World>,
        block: &Block,
        mut props: VaultLikeProperties,
        new_state: VaultState,
    ) {
        let pos = self.position;
        let old_state = props.vault_state;
        props.vault_state = new_state;
        world.set_block_state(&pos, props.to_state_id(block), BlockFlags::NOTIFY_ALL);

        if old_state == VaultState::Ejecting {
            world.play_block_sound(Sound::BlockVaultCloseShutter, SoundCategory::Blocks, pos);
        }
        let ominous = i32::from(props.ominous);
        match new_state {
            VaultState::Inactive => {
                self.lock_data().shared.set_display_item(ItemStack::EMPTY);
                world.sync_world_event(WorldEvent::AnimationVaultDeactivate, pos, ominous);
            }
            VaultState::Active => {
                {
                    let mut data = self.lock_data();
                    if !data.shared.has_display_item() {
                        self.cycle_display_item_from_loot_table(world, new_state, &mut data.shared);
                    }
                }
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
}

#[cfg(test)]
mod tests {
    use super::*;

    /// UUID `00000001-0000-0002-0000-000300000004`, stored by vanilla as `[I; 1, 2, 3, 4]`.
    fn uuid_tag() -> NbtTag {
        NbtTag::IntArray(vec![1, 2, 3, 4])
    }

    fn item_tag(item: &'static Item, count: u8) -> NbtTag {
        NbtTag::Compound(ItemStack::new(count, item).to_nbt().unwrap_or_default())
    }

    #[test]
    fn server_data_nbt_round_trip() {
        let mut nbt = NbtCompound::new();
        nbt.put_list("rewarded_players", vec![uuid_tag()]);
        nbt.put_long("state_updating_resumes_at", 1234);
        nbt.put_list(
            "items_to_eject",
            vec![item_tag(&Item::DIAMOND, 2), item_tag(&Item::EMERALD, 1)],
        );
        nbt.put_int("total_ejections_needed", 3);

        let data = VaultServerData::from_nbt(&nbt);
        assert_eq!(
            data.rewarded_players.first(),
            Some(&Uuid::from_u128(0x0000_0001_0000_0002_0000_0003_0000_0004))
        );
        assert_eq!(data.state_updating_resumes_at, 1234);
        assert_eq!(data.items_to_eject.len(), 2);
        assert_eq!(data.next_item_to_eject().item.id, Item::EMERALD.id);
        assert_eq!(data.total_ejections_needed, 3);
        assert_eq!(data.to_nbt(), nbt);

        // Defaults are left out, like `lenientOptionalFieldOf` with a default.
        assert_eq!(VaultServerData::default().to_nbt(), NbtCompound::new());
    }

    #[test]
    fn shared_data_nbt_round_trip() {
        let mut nbt = NbtCompound::new();
        nbt.put("display_item", item_tag(&Item::DIAMOND, 1));
        nbt.put_list("connected_players", vec![uuid_tag()]);
        nbt.put_double("connected_particles_range", 6.0);

        let data = VaultSharedData::from_nbt(&nbt);
        assert_eq!(data.display_item.item.id, Item::DIAMOND.id);
        assert_eq!(data.connected_players.len(), 1);
        assert_eq!(data.connected_particles_range, 6.0);
        assert_eq!(data.to_nbt(), nbt);

        assert_eq!(VaultSharedData::default().to_nbt(), NbtCompound::new());
    }

    #[test]
    fn total_ejections_needed_is_not_loaded_into_the_block_entity() {
        let mut server = NbtCompound::new();
        server.put_list("items_to_eject", vec![item_tag(&Item::DIAMOND, 1)]);
        server.put_int("total_ejections_needed", 3);
        let mut nbt = NbtCompound::new();
        nbt.put_compound("server_data", server);

        let vault = VaultBlockEntity::from_nbt(&nbt, BlockPos::new(0, 0, 0));
        let data = vault.lock_data();
        assert_eq!(data.server.items_to_eject.len(), 1);
        assert_eq!(data.server.total_ejections_needed, 0);
    }

    #[test]
    fn default_config_is_written_and_read_back() {
        let saved = VaultConfig::default().to_nbt();
        // `VaultConfig.DEFAULT` encodes to its key item alone.
        assert_eq!(saved.child_tags.len(), 1);
        let key = saved.get_compound("key_item").expect("key_item");
        assert_eq!(key.get_string("id"), Some("minecraft:trial_key"));
        assert_eq!(key.get_numeric_int("count"), Some(1));

        let mut nbt = NbtCompound::new();
        VaultBlockEntity::new(BlockPos::new(0, 0, 0)).write_nbt(&mut nbt);
        assert_eq!(nbt.get_compound("config"), Some(&saved));
        let loaded = VaultBlockEntity::from_nbt(&nbt, BlockPos::new(0, 0, 0));
        assert!(
            loaded
                .config
                .key_item
                .are_equal(&ItemStack::new(1, &Item::TRIAL_KEY))
        );

        // An explicit config without `key_item` loads as keyless, so nothing can be inserted.
        let mut keyless = NbtCompound::new();
        keyless.put_compound("config", NbtCompound::new());
        let loaded = VaultBlockEntity::from_nbt(&keyless, BlockPos::new(0, 0, 0));
        assert!(!loaded.config.can_eject_reward(VaultState::Active));
        assert_eq!(loaded.config.to_nbt(), NbtCompound::new());
    }

    #[test]
    fn key_must_match_item_components_and_count() {
        let mut key = ItemStack::new(2, &Item::OMINOUS_TRIAL_KEY);
        key.set_custom_name("Vault key".to_owned());
        let mut config = NbtCompound::new();
        config.put_compound("key_item", key.to_nbt().expect("key"));
        let config = VaultConfig::from_nbt(&config);

        assert!(config.is_valid_to_insert(&key));
        assert!(config.is_valid_to_insert(&key.copy_with_count(5)));
        assert!(!config.is_valid_to_insert(&key.copy_with_count(1)));
        assert!(!config.is_valid_to_insert(&ItemStack::new(2, &Item::OMINOUS_TRIAL_KEY)));
        assert!(!config.is_valid_to_insert(&ItemStack::new(2, &Item::TRIAL_KEY)));
    }

    #[test]
    fn insert_fail_sound_waits_fifteen_ticks() {
        let mut data = VaultServerData::default();
        assert!(data.try_record_insert_fail(100));
        assert!(!data.try_record_insert_fail(114));
        assert!(data.try_record_insert_fail(115));
        // Not saved.
        assert_eq!(data.to_nbt(), NbtCompound::new());
    }
}
