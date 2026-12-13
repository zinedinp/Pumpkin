use std::fs;

use super::is_real_dir;
use std::path::Path;
use std::sync::Arc;
use tracing::error;

/// Recursively scans `<namespace_dir>/structure/` for `.nbt` structure templates
/// and registers them into [`pumpkin_world::generation::structure::template::global_cache()`].
#[must_use]
pub fn load_structures_from_dir(namespace: &str, structure_dir: &Path) -> usize {
    let mut count = 0;
    visit_structure_dir(structure_dir, namespace, "", &mut count);
    count
}

fn visit_structure_dir(dir: &Path, namespace: &str, prefix: &str, count: &mut usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_name) = entry.file_name().into_string() else {
            continue;
        };

        if is_real_dir(&entry) {
            let next_prefix = if prefix.is_empty() {
                file_name
            } else {
                format!("{prefix}/{file_name}")
            };
            visit_structure_dir(&path, namespace, &next_prefix, count);
            continue;
        }

        if !path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("nbt"))
        {
            continue;
        }

        let Some(stem) = path.file_stem() else {
            continue;
        };
        let stem = stem.to_string_lossy();
        let template_name = if prefix.is_empty() {
            stem.to_string()
        } else {
            format!("{prefix}/{stem}")
        };

        let resource_id = format!("{namespace}:{template_name}");
        match fs::read(&path) {
            Ok(bytes) => {
                pumpkin_world::generation::structure::template::global_cache()
                    .register_template(&resource_id, Arc::from(bytes.into_boxed_slice()));
                *count += 1;
            }
            Err(e) => {
                error!("Failed to read structure template '{resource_id}' from {path:?}: {e}");
            }
        }
    }
}

/// Recursively scans `<namespace_dir>/worldgen/template_pool/` for `.json` template pool definitions.
///
/// Registers them into [`pumpkin_world::generation::structure::structures::jigsaw::register_dynamic_template_pool_json`].
#[must_use]
pub fn load_template_pools_from_dir(namespace: &str, template_pool_dir: &Path) -> usize {
    load_json_dir(template_pool_dir, namespace, "template pool", |id, json| {
        pumpkin_world::generation::structure::structures::jigsaw::register_dynamic_template_pool_json(id, json)
            .map(drop)
            .map_err(|e| e.to_string())
    })
}

/// Recursively scans `<namespace_dir>/worldgen/processor_list/` for `.json` processor lists.
///
/// Registers them into [`pumpkin_world::generation::structure::template::processor::register_dynamic_processor_list`].
#[must_use]
pub fn load_processor_lists_from_dir(namespace: &str, processor_list_dir: &Path) -> usize {
    load_json_dir(
        processor_list_dir,
        namespace,
        "processor list",
        |id, json| {
            pumpkin_world::generation::structure::template::processor::register_dynamic_processor_list(id, json)
            .map(drop)
            .map_err(|e| e.to_string())
        },
    )
}

/// Recursively scans `<namespace_dir>/worldgen/density_function/` for `.json` density functions,
/// which structure pool `corner_constraint`s can reference by id.
#[must_use]
pub fn load_density_functions_from_dir(namespace: &str, density_function_dir: &Path) -> usize {
    load_json_dir(
        density_function_dir,
        namespace,
        "density function",
        |id, json| {
            let value = serde_json::from_str(json).map_err(|e| e.to_string())?;
            pumpkin_world::generation::noise::datapack_density::register_datapack_density_function(
                id, value,
            );
            Ok(())
        },
    )
}

fn load_json_dir(
    dir: &Path,
    namespace: &str,
    kind: &str,
    mut register: impl FnMut(&str, &str) -> Result<(), String>,
) -> usize {
    let mut count = 0;
    visit_json_dir(dir, namespace, "", kind, &mut register, &mut count);
    count
}

fn visit_json_dir(
    dir: &Path,
    namespace: &str,
    prefix: &str,
    kind: &str,
    register: &mut impl FnMut(&str, &str) -> Result<(), String>,
    count: &mut usize,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_name) = entry.file_name().into_string() else {
            continue;
        };

        if is_real_dir(&entry) {
            let next_prefix = if prefix.is_empty() {
                file_name
            } else {
                format!("{prefix}/{file_name}")
            };
            visit_json_dir(&path, namespace, &next_prefix, kind, register, count);
            continue;
        }

        if !path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            continue;
        }

        let Some(stem) = path.file_stem() else {
            continue;
        };
        let stem = stem.to_string_lossy();
        let name = if prefix.is_empty() {
            stem.to_string()
        } else {
            format!("{prefix}/{stem}")
        };

        let resource_id = format!("{namespace}:{name}");
        match super::read_json_file(&path) {
            Ok(json_content) => match register(&resource_id, &json_content) {
                Ok(()) => *count += 1,
                Err(e) => error!("Failed to parse {kind} '{resource_id}' from {path:?}: {e}"),
            },
            Err(e) => error!("Failed to read {kind} JSON '{resource_id}' from {path:?}: {e}"),
        }
    }
}

/// Clears all dynamically registered worldgen structures, template pools, processor lists and
/// density functions.
pub fn clear_dynamic_worldgen_data() {
    pumpkin_world::generation::structure::template::global_cache().clear_dynamic();
    pumpkin_world::generation::noise::datapack_density::clear_datapack_density_functions();
    pumpkin_world::generation::structure::structures::jigsaw::clear_dynamic_template_pools();
    pumpkin_world::generation::structure::template::processor::clear_dynamic_processors();
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn load_structure_template_and_template_pool() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data").join("test_ns");
        let structure_dir = data_dir.join("structure");
        let template_pool_dir = data_dir.join("worldgen").join("template_pool");
        fs::create_dir_all(&structure_dir).unwrap();
        fs::create_dir_all(&template_pool_dir).unwrap();

        // Write a test template pool JSON
        let pool_json = r#"{
            "fallback": "minecraft:empty",
            "elements": [
                {
                    "weight": 10,
                    "element": {
                        "element_type": "minecraft:empty_pool_element"
                    }
                }
            ]
        }"#;
        fs::write(template_pool_dir.join("test_pool.json"), pool_json).unwrap();
        fs::write(
            template_pool_dir.join("bom_pool.json"),
            format!("\u{feff}{pool_json}"),
        )
        .unwrap();

        let pools_loaded = load_template_pools_from_dir("test_ns", &template_pool_dir);
        assert_eq!(pools_loaded, 2);

        let discovered =
            pumpkin_world::generation::structure::structures::jigsaw::TemplatePool::discover(
                "test_ns:test_pool",
            );
        assert!(discovered.is_some());
        let pool = discovered.unwrap();
        assert_eq!(pool.elements().len(), 1);
        assert_eq!(pool.elements()[0].weight, 10);

        clear_dynamic_worldgen_data();
    }

    #[cfg(unix)]
    #[test]
    fn structure_walk_does_not_follow_a_link_back_up() {
        let dir = tempdir().unwrap();
        let structure_dir = dir.path().join("structure");
        let nested = structure_dir.join("nested");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("piece.nbt"), [0u8]).unwrap();
        std::os::unix::fs::symlink(&structure_dir, nested.join("loop")).unwrap();

        assert_eq!(load_structures_from_dir("link_test", &structure_dir), 1);

        clear_dynamic_worldgen_data();
    }
}
