//! Blocks and items added at run time (by zip mods), after the vanilla ids:
//! blocks in `[BlockId::COUNT, BlockId::COUNT + BLOCK_CAP)`, states in
//! `[BlockStateId::COUNT, BlockStateId::COUNT + STATE_CAP)`, items in
//! `[ITEM_BASE, ITEM_BASE + ITEM_CAP)`.
//!
//! Tags added at run time are in [`tags`].
//!
//! Only storage: whoever adds a block builds it; this module hands out the
//! ids and finds it again. The generated lookups (`Block::from_id`,
//! `BlockState::from_id`, `Item::from_id`, ...) fall back to it. Id lookups
//! read lock-free slots; name lookups take a lock and are meant for
//! commands and loading, not hot paths.

pub mod tags;

use crate::item::Item;
use crate::{Block, BlockId, BlockState, BlockStateId};
use std::cell::UnsafeCell;
use std::ops::Range;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// How many extra blocks fit.
pub const BLOCK_CAP: u16 = 4096;
/// How many extra block states fit. With the vanilla states they must fit the 16 bits of a
/// chunk section's direct palette.
pub const STATE_CAP: u16 = 4096;
/// First extra item id (vanilla tops out near 1700).
pub const ITEM_BASE: u16 = 17_000;
/// How many extra items fit, block items included.
pub const ITEM_CAP: u16 = 4352;

/// There is no id left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Full;

impl std::fmt::Display for Full {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no extra id left")
    }
}

impl std::error::Error for Full {}

/// The ids [`add_block`] gives a new block: its own, its states' (from
/// `first_state` on, one per state) and its item's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockIds {
    pub block: BlockId,
    pub first_state: BlockStateId,
    pub item: u16,
}

/// What the server does with an extra item beyond its data components.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ItemTraits {
    /// Held in the main hand, it takes both hands: the off hand can not be
    /// used (no blocking, eating or placing with it).
    pub two_handed: bool,
}

/// One slot per extra id, written once while adding (under [`TABLE`]'s
/// lock) and read without one, from `const fn`s too, so that
/// `BlockState::from_id` and `Block::from_id` stay `const` for vanilla ids.
struct Slots<T: 'static, const N: usize>(UnsafeCell<[Option<&'static T>; N]>);

// SAFETY: a slot goes from `None` to `Some` once, before its id is handed
// out (adding returns it), and never changes again. Readers of an id they
// were given therefore only see the finished pointer.
unsafe impl<T: Sync, const N: usize> Sync for Slots<T, N> {}

impl<T: 'static, const N: usize> Slots<T, N> {
    const fn new() -> Self {
        Self(UnsafeCell::new([None; N]))
    }

    const fn get(&self, index: usize) -> Option<&'static T> {
        if index >= N {
            return None;
        }
        // SAFETY: see `impl Sync`.
        unsafe { (*self.0.get())[index] }
    }

    /// # Safety
    /// Only while holding [`TABLE`]'s lock, once per slot.
    unsafe fn set(&self, index: usize, value: &'static T) {
        unsafe { (*self.0.get())[index] = Some(value) };
    }
}

/// An extra item, the block it places, and its traits.
struct ItemEntry {
    item: &'static Item,
    block: Option<&'static Block>,
    traits: ItemTraits,
}

static STATES: Slots<BlockState, { STATE_CAP as usize }> = Slots::new();
/// The block of each extra state.
static STATE_BLOCKS: Slots<Block, { STATE_CAP as usize }> = Slots::new();
static BLOCKS: Slots<Block, { BLOCK_CAP as usize }> = Slots::new();
static ITEMS: Slots<ItemEntry, { ITEM_CAP as usize }> = Slots::new();
/// How many extra states are taken; they are taken in order.
static STATE_COUNT: AtomicU16 = AtomicU16::new(0);

#[derive(Default)]
struct Table {
    blocks: Vec<&'static Block>,
    items: Vec<&'static Item>,
}

static TABLE: Mutex<Table> = Mutex::new(Table {
    blocks: Vec::new(),
    items: Vec::new(),
});

fn table() -> MutexGuard<'static, Table> {
    TABLE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn same_name(key: &str, name: &str) -> bool {
    key.strip_prefix("minecraft:").unwrap_or(key) == name.strip_prefix("minecraft:").unwrap_or(name)
}

/// Adds a block with `states` states and its item, as `build` makes them
/// from the ids they get. `build` must give them exactly those ids. A block
/// already added under `name` is returned instead, without calling `build`.
///
/// # Errors
/// [`Full`] when the block, its states or its item do not fit.
///
/// # Panics
/// When `build` does not use the ids it was given.
pub fn add_block(
    name: &str,
    states: u16,
    build: impl FnOnce(BlockIds) -> (&'static Block, &'static Item),
) -> Result<&'static Block, Full> {
    let mut table = table();
    if let Some(block) = table.blocks.iter().find(|b| same_name(b.name, name)) {
        return Ok(block);
    }
    let block_index = u16::try_from(table.blocks.len()).map_err(|_| Full)?;
    let item_index = u16::try_from(table.items.len()).map_err(|_| Full)?;
    let state_index = STATE_COUNT.load(Ordering::Relaxed);
    if states == 0
        || block_index >= BLOCK_CAP
        || item_index >= ITEM_CAP
        || state_index.saturating_add(states) > STATE_CAP
    {
        return Err(Full);
    }
    let ids = BlockIds {
        block: BlockId::new(BlockId::COUNT + block_index).ok_or(Full)?,
        first_state: BlockStateId::new(BlockStateId::COUNT + state_index).ok_or(Full)?,
        item: ITEM_BASE + item_index,
    };
    let (block, item) = build(ids);
    assert!(
        block.id == ids.block
            && item.id == ids.item
            && block.item_id == ids.item
            && block.states.len() == usize::from(states)
            && block
                .states
                .iter()
                .zip(state_index..)
                .all(|(s, i)| s.id.as_u16() == BlockStateId::COUNT + i),
        "extra block {name} does not use the ids it was given"
    );
    let entry: &'static ItemEntry = Box::leak(Box::new(ItemEntry {
        item,
        block: Some(block),
        traits: ItemTraits::default(),
    }));
    // SAFETY: under the table's lock, and every index is new.
    unsafe {
        for (state, i) in block.states.iter().zip(state_index..) {
            STATES.set(usize::from(i), state);
            STATE_BLOCKS.set(usize::from(i), block);
        }
        BLOCKS.set(usize::from(block_index), block);
        ITEMS.set(usize::from(item_index), entry)
    };
    STATE_COUNT.store(state_index + states, Ordering::Release);
    table.blocks.push(block);
    table.items.push(item);
    Ok(block)
}

/// Adds an item that places no block, as `build` makes it from its id.
/// `build` must give it exactly that id. An item already added under `name`
/// is returned instead, without calling `build`.
///
/// # Errors
/// [`Full`] when it does not fit.
///
/// # Panics
/// When `build` does not use the id it was given.
pub fn add_item(
    name: &str,
    traits: ItemTraits,
    build: impl FnOnce(u16) -> &'static Item,
) -> Result<&'static Item, Full> {
    let mut table = table();
    if let Some(item) = table.items.iter().find(|i| same_name(i.registry_key, name)) {
        return Ok(item);
    }
    let index = u16::try_from(table.items.len()).map_err(|_| Full)?;
    if index >= ITEM_CAP {
        return Err(Full);
    }
    let item = build(ITEM_BASE + index);
    assert!(
        item.id == ITEM_BASE + index,
        "extra item {name} does not use the id it was given"
    );
    let entry: &'static ItemEntry = Box::leak(Box::new(ItemEntry {
        item,
        block: None,
        traits,
    }));
    // SAFETY: under the table's lock, and `index` is new.
    unsafe { ITEMS.set(usize::from(index), entry) };
    table.items.push(item);
    Ok(item)
}

/// The extra state `id`, if added.
#[must_use]
pub const fn state(id: u16) -> Option<&'static BlockState> {
    match id.checked_sub(BlockStateId::COUNT) {
        Some(index) => STATES.get(index as usize),
        None => None,
    }
}

/// The extra block `id`, if added.
#[must_use]
pub const fn block(id: u16) -> Option<&'static Block> {
    match id.checked_sub(BlockId::COUNT) {
        Some(index) => BLOCKS.get(index as usize),
        None => None,
    }
}

/// The block of the extra state `state_id`, if added.
#[must_use]
pub const fn block_of_state(state_id: u16) -> Option<&'static Block> {
    match state_id.checked_sub(BlockStateId::COUNT) {
        Some(index) => STATE_BLOCKS.get(index as usize),
        None => None,
    }
}

fn item_entry(id: u16) -> Option<&'static ItemEntry> {
    ITEMS.get(usize::from(id.checked_sub(ITEM_BASE)?))
}

/// The extra item `id`, if added.
#[must_use]
pub fn item(id: u16) -> Option<&'static Item> {
    item_entry(id).map(|e| e.item)
}

/// The extra block placed by item `item_id`, if added.
#[must_use]
pub fn block_of_item(item_id: u16) -> Option<&'static Block> {
    item_entry(item_id).and_then(|e| e.block)
}

/// The [`ItemTraits`] of `item`; vanilla items and block items have none.
#[must_use]
pub fn item_traits(item: &Item) -> ItemTraits {
    item_entry(item.id).map(|e| e.traits).unwrap_or_default()
}

/// The extra block named `name` (`minecraft:` may be left out), if added.
#[must_use]
pub fn block_by_name(name: &str) -> Option<&'static Block> {
    table()
        .blocks
        .iter()
        .copied()
        .find(|b| same_name(b.name, name))
}

/// The extra item named `name` (`minecraft:` may be left out), if added.
#[must_use]
pub fn item_by_name(name: &str) -> Option<&'static Item> {
    table()
        .items
        .iter()
        .copied()
        .find(|i| same_name(i.registry_key, name))
}

/// Every extra state id added so far, in order.
#[must_use]
pub fn state_ids() -> Range<u16> {
    BlockStateId::COUNT..BlockStateId::COUNT + STATE_COUNT.load(Ordering::Acquire)
}

/// Adds a block named `name` that is a copy of `template` (its states and
/// its item), for tests and simple blocks.
///
/// # Errors
/// [`Full`] when it does not fit.
pub fn add_copy(name: &str, template: &'static Block) -> Result<&'static Block, Full> {
    let count = u16::try_from(template.states.len()).map_err(|_| Full)?;
    add_block(name, count, |ids| {
        let name: &'static str = Box::leak(name.to_owned().into_boxed_str());
        let states: &'static [BlockState] = template
            .states
            .iter()
            .zip(ids.first_state.as_u16()..)
            .map(|(s, id)| BlockState {
                id: BlockStateId::new(id).unwrap_or(ids.first_state),
                state_flags: s.state_flags,
                side_flags: s.side_flags,
                instrument: s.instrument,
                luminance: s.luminance,
                piston_behavior: s.piston_behavior.clone(),
                hardness: s.hardness,
                collision_shapes: s.collision_shapes,
                outline_shapes: s.outline_shapes,
                opacity: s.opacity,
                sound_type: s.sound_type,
                block_entity_type: s.block_entity_type,
            })
            .collect::<Vec<_>>()
            .leak();
        let default = template
            .states
            .iter()
            .position(|s| s.id == template.default_state.id)
            .unwrap_or(0);
        let block = Box::leak(Box::new(Block {
            id: ids.block,
            name,
            item_id: ids.item,
            default_state: &states[default],
            states,
            ..template.clone()
        }));
        let item = Item::from_id(template.item_id).unwrap_or(&Item::AIR);
        let item = Box::leak(Box::new(Item {
            id: ids.item,
            registry_key: name,
            ..item.clone()
        }));
        (&*block, &*item)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_extra_block_is_found_by_every_lookup() {
        let block = add_copy("extra_test:frame", &Block::IRON_BLOCK).unwrap();
        let state = block.default_state;
        assert!(block.id.as_u16() >= BlockId::COUNT);
        assert!(state.id.as_u16() >= BlockStateId::COUNT);
        assert_eq!(Block::from_id(block.id).name, "extra_test:frame");
        assert_eq!(BlockState::from_id(state.id).id, state.id);
        assert_eq!(Block::from_state_id(state.id).name, "extra_test:frame");
        assert_eq!(
            Block::from_registry_key("extra_test:frame").map(|b| b.id),
            Some(block.id)
        );
        let item = Item::from_registry_key("extra_test:frame").unwrap();
        assert_eq!(item.id, block.item_id);
        assert_eq!(
            Item::from_id(item.id).map(|i| i.registry_key),
            Some(item.registry_key)
        );
        assert_eq!(Block::from_item_id(item.id).map(|b| b.id), Some(block.id));
        assert!(state_ids().contains(&state.id.as_u16()));
        assert!(state.is_solid_render() && !state.is_air());
        assert_eq!(item_traits(item), ItemTraits::default());
    }

    #[test]
    fn the_same_name_twice_is_one_block() {
        let a = add_copy("extra_test:twice", &Block::STONE).unwrap();
        let b = add_copy("minecraft:extra_test:twice", &Block::DIRT).unwrap();
        assert_eq!(a.id, b.id);
    }

    #[test]
    fn a_multi_state_template_keeps_its_properties() {
        let block = add_copy("extra_test:stairs", &Block::OAK_STAIRS).unwrap();
        assert_eq!(block.states.len(), Block::OAK_STAIRS.states.len());
        let offset =
            Block::OAK_STAIRS.default_state.id.as_u16() - Block::OAK_STAIRS.states[0].id.as_u16();
        assert_eq!(
            block.default_state.id.as_u16() - block.states[0].id.as_u16(),
            offset
        );
        for state in block.states {
            assert_eq!(Block::from_state_id(state.id).id, block.id);
        }
    }

    #[test]
    fn an_item_keeps_its_traits() {
        let item = add_item(
            "extra_test:greatsword",
            ItemTraits { two_handed: true },
            |id| {
                Box::leak(Box::new(Item {
                    id,
                    registry_key: "extra_test:greatsword",
                    ..Item::IRON_SWORD.clone()
                }))
            },
        )
        .unwrap();
        assert!(item_traits(item).two_handed);
        assert_eq!(
            Item::from_registry_key("extra_test:greatsword").map(|i| i.id),
            Some(item.id)
        );
        assert!(Block::from_item_id(item.id).is_none());
    }

    #[test]
    fn an_unused_extra_id_reads_as_air() {
        let id = BlockStateId::new(BlockStateId::COUNT + STATE_CAP - 1).unwrap();
        assert!(BlockState::from_id(id).is_air());
        assert_eq!(Block::from_state_id(id).id, BlockId::AIR);
        let block = BlockId::new(BlockId::COUNT + BLOCK_CAP - 1).unwrap();
        assert_eq!(Block::from_id(block).id, BlockId::AIR);
        assert!(item(ITEM_BASE + ITEM_CAP - 1).is_none());
    }
}
