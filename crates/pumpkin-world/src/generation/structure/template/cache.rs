//! Template caching for embedded structure templates.
//!
//! This module provides a lazy-loading cache for structure templates that are
//! embedded in the binary at compile time using `include_bytes!`.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use dashmap::DashMap;

use super::{StructureTemplate, structure_template::TemplateError};

/// How much memory the parsed templates may hold before the least recently
/// used ones are dropped. All of vanilla's templates parsed take ~290 MiB
/// (a bastion piece up to 6 MiB), and a world explored long enough would
/// load them all; parsing one again from the embedded data takes ~0.1 ms
/// on average. A dropped template stays alive while placement holds it.
const BUDGET_BYTES: usize = 64 << 20;

/// Vanilla's implicit namespace.
const DEFAULT_NAMESPACE: &str = "minecraft";

/// Canonicalizes a resource id to fully-qualified `namespace:path` form.
///
/// A bare `foo` becomes `minecraft:foo`, matching vanilla resolution.
fn canonicalize(name: &str) -> String {
    if name.contains(':') {
        name.to_owned()
    } else {
        format!("{DEFAULT_NAMESPACE}:{name}")
    }
}

/// A cache for loaded structure templates.
///
/// Templates are loaded lazily on first access and stored for reuse.
/// Keys are fully-qualified resource ids, so `foo` and `minecraft:foo`
/// share a single entry.
/// The cache is thread-safe and can be accessed from multiple threads.
pub struct TemplateCache {
    cache: DashMap<String, Cached>,
    dynamic_templates: DashMap<String, Arc<[u8]>>,
    /// The sum of the cached templates' [`StructureTemplate::heap_bytes`].
    bytes: AtomicUsize,
    /// Counts uses; a template's `used` is the count at its last use.
    clock: AtomicU64,
    budget: usize,
}

struct Cached {
    template: Arc<StructureTemplate>,
    bytes: usize,
    used: AtomicU64,
}

impl Default for TemplateCache {
    fn default() -> Self {
        Self::new()
    }
}

impl TemplateCache {
    /// Creates a new empty template cache.
    #[must_use]
    pub fn new() -> Self {
        Self::with_budget(BUDGET_BYTES)
    }

    /// A cache that holds at most about `budget` bytes of parsed templates
    /// (always the last one loaded, however large).
    #[must_use]
    pub fn with_budget(budget: usize) -> Self {
        Self {
            cache: DashMap::new(),
            dynamic_templates: DashMap::new(),
            bytes: AtomicUsize::new(0),
            clock: AtomicU64::new(0),
            budget,
        }
    }

    /// Drops the cached template `key`, if any.
    fn forget(&self, key: &str) {
        if let Some((_, cached)) = self.cache.remove(key) {
            self.bytes.fetch_sub(cached.bytes, Ordering::Relaxed);
        }
    }

    /// Drops the least recently used templates while over the budget,
    /// keeping `keep` (the one just loaded).
    fn evict(&self, keep: &str) {
        while self.bytes.load(Ordering::Relaxed) > self.budget {
            let oldest = self
                .cache
                .iter()
                .filter(|entry| entry.key() != keep)
                .min_by_key(|entry| entry.value().used.load(Ordering::Relaxed))
                .map(|entry| entry.key().clone());
            match oldest {
                Some(key) => self.forget(&key),
                None => break,
            }
        }
    }

    /// Registers raw template NBT bytes from a dynamic datapack.
    pub fn register_template(&self, name: &str, bytes: Arc<[u8]>) {
        let key = canonicalize(name);
        self.dynamic_templates.insert(key.clone(), bytes);
        self.forget(&key);
    }

    /// Removes a dynamically registered or cached template by name.
    pub fn remove_dynamic(&self, name: &str) {
        let key = canonicalize(name);
        self.dynamic_templates.remove(&key);
        self.forget(&key);
    }

    /// Returns whether a dynamic template is currently registered for `name`.
    #[must_use]
    pub fn has_dynamic(&self, name: &str) -> bool {
        let key = canonicalize(name);
        self.dynamic_templates.contains_key(&key)
    }

    /// Clears all dynamically registered templates (e.g. during datapack reload).
    pub fn clear_dynamic(&self) {
        self.dynamic_templates.clear();
        self.clear();
    }

    /// Gets a template by `name`, loading it from embedded resources if not cached.
    ///
    /// `name` may be bare (`foo`) or namespaced (`minecraft:foo`, `pumpkin:foo`).
    ///
    /// Returns the loaded template wrapped in an `Arc`, or `None` if the template
    /// doesn't exist or failed to load.
    pub fn get(&self, name: &str) -> Option<Arc<StructureTemplate>> {
        match self.get_or_error(name) {
            Ok(template) => Some(template),
            Err(TemplateError::MissingField("template file not found")) => None,
            Err(e) => {
                tracing::error!("Failed to load template '{}': {}", name, e);
                None
            }
        }
    }

    /// Gets a template by name, returning an error if loading fails.
    ///
    /// # Errors
    ///
    /// Returns an error if the template doesn't exist or fails to parse.
    pub fn get_or_error(&self, name: &str) -> Result<Arc<StructureTemplate>, TemplateError> {
        let key = canonicalize(name);

        let now = self.clock.fetch_add(1, Ordering::Relaxed);
        if let Some(cached) = self.cache.get(&key) {
            cached.used.store(now, Ordering::Relaxed);
            return Ok(Arc::clone(&cached.template));
        }

        let mut template = if let Some(bytes) = self.dynamic_templates.get(&key) {
            StructureTemplate::from_nbt_bytes(&bytes)?
        } else if let Some(static_template) =
            pumpkin_data::structure_template::get_structure_template(&key)
        {
            StructureTemplate::from_static(static_template)?
        } else {
            return Err(TemplateError::MissingField("template file not found"));
        };
        template.name = Some(key.clone());

        let arc = Arc::new(template);
        let bytes = arc.heap_bytes();
        let cached = Cached {
            template: Arc::clone(&arc),
            bytes,
            used: AtomicU64::new(now),
        };
        // Another thread may have loaded it meanwhile: count only one.
        if let Some(old) = self.cache.insert(key.clone(), cached) {
            self.bytes.fetch_sub(old.bytes, Ordering::Relaxed);
        }
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
        self.evict(&key);
        Ok(arc)
    }

    /// Preloads a list of templates into the cache.
    ///
    /// This can be useful during server startup to avoid loading delays
    /// during gameplay.
    pub fn preload(&self, names: &[&str]) {
        for name in names {
            if let Err(e) = self.get_or_error(name) {
                tracing::warn!("Failed to preload template '{}': {}", name, e);
            }
        }
    }

    /// Returns the number of cached templates.
    #[must_use]
    pub fn len(&self) -> usize {
        self.cache.len()
    }

    /// Returns whether the cache is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cache.is_empty()
    }

    /// The parsed templates' memory, as [`StructureTemplate::heap_bytes`] counts it.
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.bytes.load(Ordering::Relaxed)
    }

    /// Clears all cached templates.
    pub fn clear(&self) {
        let keys: Vec<String> = self.cache.iter().map(|entry| entry.key().clone()).collect();
        for key in keys {
            self.forget(&key);
        }
    }
}

/// Global template cache instance.
///
/// This provides a singleton cache that can be used throughout the codebase
/// without needing to pass around a cache reference.
static GLOBAL_CACHE: std::sync::LazyLock<TemplateCache> =
    std::sync::LazyLock::new(TemplateCache::new);

/// Gets the global template cache.
#[must_use]
pub fn global_cache() -> &'static TemplateCache {
    &GLOBAL_CACHE
}

/// Gets a template by `name` from the global cache.
///
/// Returns the loaded template wrapped in an `Arc`, or `None` if not found.
#[must_use]
pub fn get_template(name: &str) -> Option<Arc<StructureTemplate>> {
    global_cache().get(name)
}

/// Returns a list of all available template names that can be loaded.
///
/// These are derived from the embedded structure files at compile time.
/// Names are fully qualified (e.g. `minecraft:village/plains/houses/...`).
/// Useful for tab-completion in commands.
#[must_use]
pub const fn all_template_names() -> &'static [&'static str] {
    pumpkin_data::structure_template::all_template_names()
}

/// Returns a list of all available structure names for `/place structure` tab-completion.
#[must_use]
pub const fn all_structure_names() -> &'static [&'static str] {
    pumpkin_data::structures::StructureKeys::all_names()
}

/// Returns a list of all available pool names for `/place jigsaw` tab-completion.
#[must_use]
pub const fn all_pool_names() -> &'static [&'static str] {
    pumpkin_data::template_pool::StaticTemplatePool::all_names()
}

#[must_use]
pub const fn all_embedded_datapack_names() -> &'static [&'static str] {
    pumpkin_data::structure_template::all_embedded_datapack_names()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMES: [&str; 3] = [
        "minecraft:bastion/units/air_base",
        "minecraft:bastion/treasure/big_air_full",
        "minecraft:bastion/hoglin_stable/air_base",
    ];

    #[test]
    fn the_least_recently_used_templates_go_past_the_budget() {
        let cache = TemplateCache::with_budget(usize::MAX);
        let sizes: Vec<usize> = NAMES
            .iter()
            .map(|name| cache.get(name).expect("embedded").heap_bytes())
            .collect();
        assert_eq!(cache.bytes(), sizes.iter().sum::<usize>());
        // Room for two of them: the first, unused since, goes.
        let cache = TemplateCache::with_budget(sizes[1] + sizes[2]);
        let first = cache.get(NAMES[0]).expect("embedded");
        cache.get(NAMES[1]).expect("embedded");
        cache.get(NAMES[0]).expect("embedded");
        cache.get(NAMES[2]).expect("embedded");
        assert_eq!(cache.len(), 2);
        assert!(cache.bytes() <= sizes[1] + sizes[2]);
        assert!(cache.cache.contains_key(NAMES[0]), "used more recently");
        assert!(!cache.cache.contains_key(NAMES[1]));
        // What placement still holds stays whole; asked again, it comes back.
        assert_eq!(first.size, cache.get(NAMES[0]).expect("embedded").size);
        assert!(cache.get(NAMES[1]).is_some());
    }

    #[test]
    fn a_template_over_the_budget_is_still_kept_alone() {
        let cache = TemplateCache::with_budget(1);
        cache.get(NAMES[0]).expect("embedded");
        assert_eq!(cache.len(), 1);
        cache.get(NAMES[1]).expect("embedded");
        assert_eq!(cache.len(), 1);
        assert!(cache.cache.contains_key(NAMES[1]));
        cache.clear();
        assert_eq!((cache.len(), cache.bytes()), (0, 0));
    }
}
