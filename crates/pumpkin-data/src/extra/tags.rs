//! Tags as mods change them, bound the way vanilla binds tags on (re)load.
//!
//! Mods add members, remove members and replace tags, or make new tags
//! ([`add`], [`remove`], [`replace`]). The changes collect until the next
//! lookup, which binds them once: every changed tag gets its whole member
//! list, kept in a snapshot that lookups read without a lock. Without any
//! change a lookup costs one atomic load more than vanilla's.
//!
//! A tag's members are `(vanilla's, unless replaced, + added) - removed`.
//! Removals win over additions in any order, as in NeoForge; a replace drops
//! what was there before it. Tags naming other tags were flattened when
//! generated or added, so a change does not reach the tags that include it.

use crate::tag::{GENERATED_TAG_COUNT, RegistryKey, Tag, get_latest_map};
use arc_swap::ArcSwapOption;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// One tag's changes since the start.
#[derive(Default)]
struct Change {
    /// Vanilla's members are dropped.
    replace: bool,
    add: Vec<u16>,
    remove: Vec<u16>,
}

#[derive(Default)]
struct Pending {
    changes: HashMap<(RegistryKey, String), Change>,
    /// The member lists handed out as `'static`, each once: a bound list
    /// outlives the snapshot it came from.
    interned: HashSet<&'static [u16]>,
}

/// A bound tag's members.
struct Members {
    /// In order: vanilla's first, then the added ones.
    ids: &'static [u16],
    /// The same, sorted, for lookups.
    sorted: Box<[u16]>,
}

impl Members {
    fn holds(&self, id: u16) -> bool {
        self.sorted.binary_search(&id).is_ok()
    }
}

/// What the lookups read.
struct Bound {
    /// Per generated tag index: 1 + its place in `members`, 0 when unchanged.
    slots: Box<[u16]>,
    members: Vec<Members>,
    /// Tags only mods make.
    made: HashMap<(RegistryKey, String), Members>,
}

/// Any change at all: lookups of a server without mods stop here.
static ANY: AtomicBool = AtomicBool::new(false);
/// Changes that are not bound yet.
static DIRTY: AtomicBool = AtomicBool::new(false);
static PENDING: Mutex<Option<Pending>> = Mutex::new(None);
static BOUND: ArcSwapOption<Bound> = ArcSwapOption::const_empty();

fn pending() -> MutexGuard<'static, Option<Pending>> {
    PENDING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `tag` without `#`, with `minecraft:` when it names no namespace.
fn full(tag: &str) -> String {
    let tag = tag.strip_prefix('#').unwrap_or(tag);
    if tag.contains(':') {
        tag.to_owned()
    } else {
        format!("minecraft:{tag}")
    }
}

/// The generated tag named `tag` (full name).
fn generated(registry: RegistryKey, tag: &str) -> Option<&'static Tag> {
    get_latest_map(registry).get(tag).copied()
}

fn change(registry: RegistryKey, tag: &str, apply: impl FnOnce(&mut Change)) {
    let mut guard = pending();
    let change = guard
        .get_or_insert_default()
        .changes
        .entry((registry, full(tag)))
        .or_default();
    apply(change);
    DIRTY.store(true, Ordering::Release);
    ANY.store(true, Ordering::Release);
}

/// Adds `ids` to `tag` of `registry`, making the tag if needed. An id added
/// twice is there once.
pub fn add(registry: RegistryKey, tag: &str, ids: &[u16]) {
    change(registry, tag, |change| {
        for &id in ids {
            if !change.add.contains(&id) {
                change.add.push(id);
            }
        }
    });
}

/// Takes `ids` out of `tag` of `registry`, whoever adds them.
pub fn remove(registry: RegistryKey, tag: &str, ids: &[u16]) {
    change(registry, tag, |change| {
        for &id in ids {
            if !change.remove.contains(&id) {
                change.remove.push(id);
            }
        }
    });
}

/// Drops the members `tag` of `registry` has so far, vanilla's and those
/// added before (a tag file's `"replace": true`).
pub fn replace(registry: RegistryKey, tag: &str) {
    change(registry, tag, |change| {
        change.replace = true;
        change.add.clear();
    });
}

/// `change` applied to `base`, in order.
fn apply(base: &[u16], change: &Change) -> Vec<u16> {
    let base = if change.replace { &[][..] } else { base };
    let mut ids: Vec<u16> = Vec::with_capacity(base.len() + change.add.len());
    for &id in base.iter().chain(&change.add) {
        if !change.remove.contains(&id) && !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

fn members(interned: &mut HashSet<&'static [u16]>, ids: Vec<u16>) -> Members {
    let mut sorted = ids.clone().into_boxed_slice();
    sorted.sort_unstable();
    let ids = match interned.get(ids.as_slice()) {
        Some(&ids) => ids,
        None => {
            let ids: &'static [u16] = Box::leak(ids.into_boxed_slice());
            interned.insert(ids);
            ids
        }
    };
    Members { ids, sorted }
}

/// Binds the pending changes, unless another thread just did.
fn bind() {
    let mut guard = pending();
    if !DIRTY.load(Ordering::Acquire) {
        return;
    }
    let Some(pending) = guard.as_mut() else {
        DIRTY.store(false, Ordering::Release);
        return;
    };
    let mut bound = Bound {
        slots: vec![0; usize::from(GENERATED_TAG_COUNT)].into_boxed_slice(),
        members: Vec::new(),
        made: HashMap::new(),
    };
    for ((registry, name), change) in &pending.changes {
        match generated(*registry, name) {
            Some(tag) => {
                let ids = apply(tag.1, change);
                bound.members.push(members(&mut pending.interned, ids));
                if let Some(slot) = bound.slots.get_mut(usize::from(tag.3)) {
                    *slot = u16::try_from(bound.members.len()).unwrap_or(0);
                }
            }
            None => {
                let ids = apply(&[], change);
                let members = members(&mut pending.interned, ids);
                bound.made.insert((*registry, name.clone()), members);
            }
        }
    }
    BOUND.store(Some(Arc::new(bound)));
    // Cleared only once the snapshot is out: a reader that sees it clear reads this one.
    DIRTY.store(false, Ordering::Release);
}

/// Runs `read` on the bound snapshot, binding first when changes wait.
fn with_bound<R>(read: impl FnOnce(Option<&Bound>) -> R) -> R {
    if DIRTY.load(Ordering::Acquire) {
        bind();
    }
    let bound = BOUND.load();
    read(bound.as_deref())
}

impl Bound {
    fn of(&self, tag: &Tag) -> Option<&Members> {
        let slot = *self.slots.get(usize::from(tag.3))?;
        self.members.get(usize::from(slot.checked_sub(1)?))
    }
}

/// A generated tag's members as bound.
pub trait TagMembers {
    /// Its members: vanilla's with what mods added and removed.
    fn members(&self) -> &'static [u16];
    /// Whether `id` is a member.
    fn holds(&self, id: u16) -> bool;
}

impl TagMembers for Tag {
    #[inline]
    fn members(&self) -> &'static [u16] {
        if !ANY.load(Ordering::Acquire) {
            return self.1;
        }
        with_bound(|bound| bound.and_then(|b| b.of(self)).map_or(self.1, |m| m.ids))
    }

    #[inline]
    fn holds(&self, id: u16) -> bool {
        if !ANY.load(Ordering::Acquire) {
            return self.1.contains(&id);
        }
        with_bound(|bound| match bound.and_then(|b| b.of(self)) {
            Some(members) => members.holds(id),
            None => self.1.contains(&id),
        })
    }
}

/// The generated tag `tag` names, by its name as given or in full.
fn find_generated(registry: RegistryKey, tag: &str) -> Option<&'static Tag> {
    let tag = tag.strip_prefix('#').unwrap_or(tag);
    generated(registry, tag).or_else(|| {
        if tag.contains(':') {
            generated(registry, tag.strip_prefix("minecraft:")?)
        } else {
            generated(registry, &full(tag))
        }
    })
}

/// The members of `tag` of `registry` as bound; none when there is no such
/// tag.
#[must_use]
pub fn ids(registry: RegistryKey, tag: &str) -> Option<&'static [u16]> {
    if let Some(tag) = find_generated(registry, tag) {
        return Some(tag.members());
    }
    if !ANY.load(Ordering::Acquire) {
        return None;
    }
    let name = full(tag);
    with_bound(|bound| bound?.made.get(&(registry, name)).map(|m| m.ids))
}

/// Whether `id` is in `tag` of `registry` as bound; none when there is no
/// such tag.
#[must_use]
pub fn holds(registry: RegistryKey, tag: &str, id: u16) -> Option<bool> {
    if let Some(tag) = find_generated(registry, tag) {
        return Some(tag.holds(id));
    }
    if !ANY.load(Ordering::Acquire) {
        return None;
    }
    let name = full(tag);
    with_bound(|bound| bound?.made.get(&(registry, name)).map(|m| m.holds(id)))
}

/// The members of `tag` of `registry` with the changes so far, bound or not:
/// for mods resolving tags while they load. None when there is no such tag.
#[must_use]
pub fn current(registry: RegistryKey, tag: &str) -> Option<Vec<u16>> {
    let name = full(tag);
    let base = find_generated(registry, &name).map(|t| t.1);
    let guard = pending();
    match guard
        .as_ref()
        .and_then(|p| p.changes.get(&(registry, name)))
    {
        Some(change) => Some(apply(base.unwrap_or(&[]), change)),
        None => base.map(<[u16]>::to_vec),
    }
}

/// Every tag of `registry` as bound, vanilla's and those mods make, sorted
/// by name.
#[must_use]
pub fn all(registry: RegistryKey) -> Vec<(Cow<'static, str>, &'static [u16])> {
    let mut tags: Vec<(Cow<'static, str>, &'static [u16])> = get_latest_map(registry)
        .entries()
        .map(|(name, tag)| (Cow::Borrowed(*name), tag.members()))
        .collect();
    if ANY.load(Ordering::Acquire) {
        with_bound(|bound| {
            let made = bound.iter().flat_map(|b| &b.made);
            tags.extend(
                made.filter(|((r, _), _)| *r == registry)
                    .map(|((_, name), m)| (Cow::Owned(name.clone()), m.ids)),
            );
        });
    }
    tags.sort_by(|a, b| a.0.cmp(&b.0));
    tags
}

/// The tags of `registry` that hold `id` as bound, sorted.
#[must_use]
pub fn of(registry: RegistryKey, id: u16) -> Vec<String> {
    all(registry)
        .into_iter()
        .filter(|(_, ids)| ids.contains(&id))
        .map(|(name, _)| name.into_owned())
        .collect()
}

/// Whether mods have made or changed tags of `registry`.
#[must_use]
pub fn changed(registry: RegistryKey) -> bool {
    ANY.load(Ordering::Acquire)
        && pending()
            .as_ref()
            .is_some_and(|p| p.changes.keys().any(|(r, _)| *r == registry))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tag::{self, Taggable};

    // The store is global: each test uses tags no other test touches.

    #[test]
    fn a_made_tag_is_found_by_either_name() {
        add(
            RegistryKey::Item,
            "extra_test:ingots/steel",
            &[17_001, 17_001],
        );
        add(RegistryKey::Item, "#extra_test:ingots/steel", &[17_002]);
        assert_eq!(
            holds(RegistryKey::Item, "extra_test:ingots/steel", 17_001),
            Some(true)
        );
        assert_eq!(
            holds(RegistryKey::Item, "#extra_test:ingots/steel", 17_002),
            Some(true)
        );
        assert_eq!(
            holds(RegistryKey::Block, "extra_test:ingots/steel", 17_001),
            None
        );
        assert_eq!(
            ids(RegistryKey::Item, "extra_test:ingots/steel"),
            Some(&[17_001, 17_002][..])
        );
        assert!(of(RegistryKey::Item, 17_002).contains(&"extra_test:ingots/steel".to_owned()));
    }

    #[test]
    fn a_vanilla_tag_binds_added_and_removed_members() {
        let tag = &tag::Block::MINECRAFT_MINEABLE_HOE;
        let first = tag.1[0];
        let second = tag.1[1];
        let stone = crate::Block::STONE.id.as_u16();
        assert!(!tag.1.contains(&stone));
        add(RegistryKey::Block, "mineable/hoe", &[2_000, stone]);
        remove(RegistryKey::Block, "minecraft:mineable/hoe", &[first]);
        // A removal wins over an addition in any order.
        add(RegistryKey::Block, "minecraft:mineable/hoe", &[first]);
        assert!(tag.holds(2_000) && !tag.holds(first) && tag.holds(second));
        assert!(tag.members().contains(&2_000) && !tag.members().contains(&first));
        assert_eq!(
            tag::get_tag_ids(RegistryKey::Block, "minecraft:mineable/hoe"),
            Some(tag.members())
        );
        assert_eq!(
            current(RegistryKey::Block, "mineable/hoe").as_deref(),
            Some(tag.members())
        );
        assert!(crate::Block::STONE.id.has_tag(*tag));
        assert!(crate::Block::STONE.has_tag(tag));
        assert!(of(RegistryKey::Block, 2_000).contains(&"minecraft:mineable/hoe".to_owned()));
        assert!(changed(RegistryKey::Block));
    }

    #[test]
    fn a_replaced_tag_keeps_only_what_comes_after() {
        let tag = &tag::Item::MINECRAFT_BUNDLES;
        add(RegistryKey::Item, "minecraft:bundles", &[17_100]);
        replace(RegistryKey::Item, "minecraft:bundles");
        add(RegistryKey::Item, "minecraft:bundles", &[17_101]);
        assert_eq!(tag.members(), [17_101]);
        assert!(!tag.holds(tag.1[0]));
        let bundle = crate::item::Item::from_id(tag.1[0]).expect("a bundle");
        assert!(!bundle.has_tag(tag));
        assert_eq!(bundle.is_tagged_with("#bundles"), Some(false));
    }

    #[test]
    fn a_bound_list_is_handed_out_once() {
        add(
            RegistryKey::Item,
            "extra_test:interned/a",
            &[17_200, 17_201],
        );
        let a = ids(RegistryKey::Item, "extra_test:interned/a").expect("bound");
        add(RegistryKey::Item, "extra_test:interned/b", &[17_300]);
        let again = ids(RegistryKey::Item, "extra_test:interned/a").expect("bound");
        assert!(std::ptr::eq(a, again), "rebinding reuses the same list");
    }
}
