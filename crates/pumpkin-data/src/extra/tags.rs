//! What mods change in tags. [`crate::loaded_tags`] puts it on top of what the data packs
//! resolved to, at the next lookup.
//!
//! A tag's members are `(loaded, unless replaced, + added) - removed`. Removals win over
//! additions in any order, as in NeoForge.
// TODO: hand mods' tag files to the server's `PackTags` as a pack instead; then a change also
// reaches the tags that name the changed one, and this module goes.

use crate::item::Item;
use crate::loaded_tags::{self, ResolvedTag};
use crate::tag::{RegistryKey, get_latest_map};
use crate::{Block, BlockId};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The tags of a load, per registry.
type Tags = HashMap<RegistryKey, BTreeMap<String, ResolvedTag>>;

/// One tag's changes since the start.
#[derive(Default)]
struct Change {
    /// The loaded members are dropped.
    replace: bool,
    add: Vec<u16>,
    remove: Vec<u16>,
}

#[derive(Default)]
struct State {
    changes: HashMap<RegistryKey, BTreeMap<String, Change>>,
    /// The last data pack load, without the changes.
    loaded: Tags,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// There are changes no load has yet.
static DIRTY: AtomicBool = AtomicBool::new(false);

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn change(registry: RegistryKey, tag: &str, apply: impl FnOnce(&mut Change)) {
    let mut guard = state();
    let changes = &mut guard.get_or_insert_default().changes;
    let name = loaded_tags::full_id(tag).into_owned();
    apply(
        changes
            .entry(registry)
            .or_default()
            .entry(name)
            .or_default(),
    );
    DIRTY.store(true, Ordering::Release);
    loaded_tags::mark_changed();
}

/// Adds `ids` to `tag` of `registry`, making the tag if needed. An id added twice is there once.
pub fn add(registry: RegistryKey, tag: &str, ids: &[u16]) {
    change(registry, tag, |change| push_new(&mut change.add, ids));
}

/// Takes `ids` out of `tag` of `registry`, whoever adds them.
pub fn remove(registry: RegistryKey, tag: &str, ids: &[u16]) {
    change(registry, tag, |change| push_new(&mut change.remove, ids));
}

/// Drops the members `tag` of `registry` has so far, loaded ones and those added before (a tag
/// file's `"replace": true`).
pub fn replace(registry: RegistryKey, tag: &str) {
    change(registry, tag, |change| {
        change.replace = true;
        change.add.clear();
    });
}

fn push_new(to: &mut Vec<u16>, ids: &[u16]) {
    for &id in ids {
        if !to.contains(&id) {
            to.push(id);
        }
    }
}

/// The members of `tag` of `registry` with the changes so far, for mods resolving tags while
/// they load. None when there is no such tag.
#[must_use]
pub fn current(registry: RegistryKey, tag: &str) -> Option<Vec<u16>> {
    let name = loaded_tags::full_id(tag);
    let guard = state();
    let state = guard.as_ref();
    let mut resolved = match state.and_then(|state| state.loaded.get(&registry)) {
        Some(loaded) => loaded.get(&*name).cloned(),
        None => get_latest_map(registry)
            .get(&*name)
            .map(|tag| tag.built_in()),
    };
    if let Some(change) = state.and_then(|state| state.changes.get(&registry)?.get(&*name)) {
        apply(registry, resolved.get_or_insert_default(), change);
    }
    resolved.map(|tag| tag.ids)
}

/// A data pack load gave `tags`: hands them to `store` with the changes on top.
pub(crate) fn load(tags: Tags, store: impl FnOnce(Tags)) {
    let mut guard = state();
    DIRTY.store(false, Ordering::Release);
    match guard.as_mut() {
        Some(state) => {
            store(changed(&tags, &state.changes));
            state.loaded = tags;
        }
        None => {
            store(tags.clone());
            guard.insert(State::default()).loaded = tags;
        }
    }
}

/// Hands the tags to `store` again if they changed since the last time.
pub(crate) fn update(store: impl FnOnce(Tags)) {
    if !DIRTY.load(Ordering::Acquire) {
        return;
    }
    let guard = state();
    // Another thread may have been first.
    if let Some(state) = guard.as_ref()
        && DIRTY.load(Ordering::Acquire)
    {
        store(changed(&state.loaded, &state.changes));
        // Cleared last: a reader that sees it clear reads the new tags.
        DIRTY.store(false, Ordering::Release);
    }
}

/// `loaded` with `changes`; a changed registry the load left out starts from its built-in tags.
fn changed(loaded: &Tags, changes: &HashMap<RegistryKey, BTreeMap<String, Change>>) -> Tags {
    let mut tags = loaded.clone();
    for (&registry, changes) in changes {
        let tags = tags.entry(registry).or_insert_with(|| {
            get_latest_map(registry)
                .values()
                .map(|tag| (tag.name().to_owned(), tag.built_in()))
                .collect()
        });
        for (name, change) in changes {
            apply(registry, tags.entry(name.clone()).or_default(), change);
        }
    }
    tags
}

fn apply(registry: RegistryKey, tag: &mut ResolvedTag, change: &Change) {
    if change.replace {
        *tag = ResolvedTag::default();
    }
    for &id in &change.add {
        if !tag.ids.contains(&id) {
            tag.ids.push(id);
            tag.values.extend(name_of(registry, id));
        }
    }
    if !change.remove.is_empty() {
        tag.ids.retain(|id| !change.remove.contains(id));
        let gone: Vec<String> = change
            .remove
            .iter()
            .filter_map(|&id| name_of(registry, id))
            .collect();
        tag.values.retain(|name| !gone.contains(name));
    }
}

/// The name a tag lists `id` by: vanilla's without `minecraft:`. Mods tag blocks and items.
fn name_of(registry: RegistryKey, id: u16) -> Option<String> {
    let name = match registry {
        RegistryKey::Block => Block::from_id(BlockId::new(id)?).name,
        RegistryKey::Item => Item::from_id(id)?.registry_key,
        _ => return None,
    };
    Some(name.strip_prefix("minecraft:").unwrap_or(name).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tag::{self, Taggable};

    // The store is global: each test uses tags no other test touches.

    #[test]
    fn a_made_tag_is_found_by_either_name() {
        let [a, b] = [Item::STICK.id, Item::BOWL.id];
        add(RegistryKey::Item, "extra_test:ingots/steel", &[a, a]);
        add(RegistryKey::Item, "#extra_test:ingots/steel", &[b]);
        for tag in ["extra_test:ingots/steel", "#extra_test:ingots/steel"] {
            assert_eq!(
                loaded_tags::ids(RegistryKey::Item, tag).as_deref(),
                Some(&[a, b][..])
            );
        }
        assert!(
            loaded_tags::values(RegistryKey::Item, "extra_test:ingots/steel")
                .is_some_and(|names| names.iter().eq(["stick", "bowl"]))
        );
        assert!(loaded_tags::ids(RegistryKey::Block, "extra_test:ingots/steel").is_none());
    }

    #[test]
    fn a_vanilla_tag_takes_added_and_removed_members() {
        let tag = &tag::Block::MINECRAFT_MINEABLE_HOE;
        let [first, second] = [tag.built_in_ids()[0], tag.built_in_ids()[1]];
        let stone = Block::STONE.id.as_u16();
        assert!(!tag.built_in_ids().contains(&stone));
        add(RegistryKey::Block, "mineable/hoe", &[stone]);
        remove(RegistryKey::Block, "minecraft:mineable/hoe", &[first]);
        // A removal wins over an addition in any order.
        add(RegistryKey::Block, "minecraft:mineable/hoe", &[first]);
        assert!(tag.contains(stone) && !tag.contains(first) && tag.contains(second));
        assert!(tag.values().contains("stone"));
        assert_eq!(tag.ids().len(), tag.values().len());
        assert_eq!(
            current(RegistryKey::Block, "mineable/hoe").as_deref(),
            Some(&*tag.ids())
        );
        assert!(Block::STONE.has_tag(tag));
    }

    #[test]
    fn a_replaced_tag_keeps_only_what_comes_after() {
        let tag = &tag::Item::MINECRAFT_BUNDLES;
        add(RegistryKey::Item, "minecraft:bundles", &[Item::STICK.id]);
        replace(RegistryKey::Item, "minecraft:bundles");
        add(RegistryKey::Item, "minecraft:bundles", &[Item::BOWL.id]);
        assert_eq!(*tag.ids(), [Item::BOWL.id]);
        assert_eq!(Item::BUNDLE.is_tagged_with("#bundles"), Some(false));
    }

    #[test]
    fn a_data_pack_load_keeps_the_changes() {
        let tag = "extra_test:kept";
        let [added, loaded] = [Item::STICK.id, Item::BOWL.id];
        add(RegistryKey::Item, tag, &[added]);
        let changes = HashMap::from([(
            RegistryKey::Item,
            BTreeMap::from([(
                tag.to_owned(),
                Change {
                    add: vec![added],
                    ..Change::default()
                },
            )]),
        )]);
        let load = Tags::from([(
            RegistryKey::Item,
            BTreeMap::from([(
                tag.to_owned(),
                ResolvedTag {
                    values: vec!["bowl".to_owned()],
                    ids: vec![loaded],
                },
            )]),
        )]);
        let tags = changed(&load, &changes);
        let merged = &tags[&RegistryKey::Item][tag];
        assert_eq!(merged.ids, [loaded, added]);
        assert_eq!(merged.values, ["bowl", "stick"]);
    }
}
