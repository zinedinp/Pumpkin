//! Tags added at run time (by zip mods): new tags, and members added to the
//! generated ones, by registry. The generated lookups (`Taggable`,
//! `get_tag_ids`) fall back to these. Without any, a lookup costs one atomic
//! load.

use crate::tag::RegistryKey;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{PoisonError, RwLock, RwLockReadGuard};

type Tags = HashMap<RegistryKey, HashMap<String, Vec<u16>>>;

static ANY: AtomicBool = AtomicBool::new(false);
static TAGS: RwLock<Option<Tags>> = RwLock::new(None);

fn read() -> RwLockReadGuard<'static, Option<Tags>> {
    TAGS.read().unwrap_or_else(PoisonError::into_inner)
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

/// Adds `ids` to `tag` of `registry`, making the tag if needed. Adding an id
/// twice keeps one.
pub fn add(registry: RegistryKey, tag: &str, ids: &[u16]) {
    let mut guard = TAGS.write().unwrap_or_else(PoisonError::into_inner);
    let members = guard
        .get_or_insert_default()
        .entry(registry)
        .or_default()
        .entry(full(tag))
        .or_default();
    for id in ids {
        if !members.contains(id) {
            members.push(*id);
        }
    }
    ANY.store(true, Ordering::Release);
}

/// Whether `id` was added to `tag` of `registry` (not whether the generated
/// tag has it).
#[must_use]
pub fn contains(registry: RegistryKey, tag: &str, id: u16) -> bool {
    if !ANY.load(Ordering::Acquire) {
        return false;
    }
    let tag = tag.strip_prefix('#').unwrap_or(tag);
    let guard = read();
    let Some(tags) = guard.as_ref().and_then(|tags| tags.get(&registry)) else {
        return false;
    };
    tags.get(tag)
        .or_else(|| (!tag.contains(':')).then(|| tags.get(&full(tag))).flatten())
        .is_some_and(|members| members.contains(&id))
}

/// The ids added to `tag` of `registry`; none when nothing was added.
#[must_use]
pub fn members(registry: RegistryKey, tag: &str) -> Option<Vec<u16>> {
    if !ANY.load(Ordering::Acquire) {
        return None;
    }
    read().as_ref()?.get(&registry)?.get(&full(tag)).cloned()
}

/// Every added tag of `registry` with its added ids, sorted by name.
#[must_use]
pub fn all(registry: RegistryKey) -> Vec<(String, Vec<u16>)> {
    if !ANY.load(Ordering::Acquire) {
        return Vec::new();
    }
    let mut tags: Vec<(String, Vec<u16>)> = read()
        .as_ref()
        .and_then(|tags| tags.get(&registry))
        .map(|tags| {
            tags.iter()
                .map(|(name, ids)| (name.clone(), ids.clone()))
                .collect()
        })
        .unwrap_or_default();
    tags.sort_by(|a, b| a.0.cmp(&b.0));
    tags
}

/// The added tags of `registry` that hold `id`, sorted.
#[must_use]
pub fn of(registry: RegistryKey, id: u16) -> Vec<String> {
    if !ANY.load(Ordering::Acquire) {
        return Vec::new();
    }
    let mut names: Vec<String> = read()
        .as_ref()
        .and_then(|tags| tags.get(&registry))
        .map(|tags| {
            tags.iter()
                .filter(|(_, ids)| ids.contains(&id))
                .map(|(name, _)| name.clone())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn added_members_are_found_by_either_name() {
        add(
            RegistryKey::Item,
            "extra_test:ingots/steel",
            &[17_001, 17_001],
        );
        add(RegistryKey::Item, "#extra_test:ingots/steel", &[17_002]);
        assert!(contains(
            RegistryKey::Item,
            "extra_test:ingots/steel",
            17_001
        ));
        assert!(contains(
            RegistryKey::Item,
            "#extra_test:ingots/steel",
            17_002
        ));
        assert!(!contains(
            RegistryKey::Block,
            "extra_test:ingots/steel",
            17_001
        ));
        assert_eq!(
            members(RegistryKey::Item, "extra_test:ingots/steel"),
            Some(vec![17_001, 17_002])
        );
        add(RegistryKey::Block, "mineable/pickaxe", &[2_000]);
        assert!(contains(
            RegistryKey::Block,
            "minecraft:mineable/pickaxe",
            2_000
        ));
        assert!(contains(RegistryKey::Block, "mineable/pickaxe", 2_000));
        assert!(of(RegistryKey::Item, 17_002).contains(&"extra_test:ingots/steel".to_owned()));
        assert!(
            all(RegistryKey::Item)
                .iter()
                .any(|(name, _)| name == "extra_test:ingots/steel")
        );
    }
}
