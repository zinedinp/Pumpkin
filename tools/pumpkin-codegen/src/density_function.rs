use std::{collections::BTreeMap, fs, path::Path};

use proc_macro2::TokenStream;
use quote::quote;

fn collect(base: &Path, dir: &Path, functions: &mut BTreeMap<String, String>) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .expect("Failed to read density_function directory")
        .flatten()
        .collect();
    entries.sort_by_key(std::fs::DirEntry::path);
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect(base, &path, functions);
        } else if path.extension().is_some_and(|ext| ext == "json") {
            let id = path
                .strip_prefix(base)
                .unwrap()
                .with_extension("")
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/");
            let content = fs::read_to_string(&path).expect("Failed to read density function JSON");
            let json: serde_json::Value =
                serde_json::from_str(&content).expect("Failed to parse density function JSON");
            functions.insert(id, json.to_string());
        }
    }
}

/// The vanilla `worldgen/density_function` registry as compact JSON, so density functions a
/// datapack defines at runtime can reference the vanilla ones by id.
pub fn build() -> TokenStream {
    let dir = Path::new("../../assets/datapack/data/minecraft/worldgen/density_function");
    let mut functions = BTreeMap::new();
    collect(dir, dir, &mut functions);

    let arms = functions
        .iter()
        .map(|(id, json)| quote!(#id => Some(#json),));

    quote!(
        /// The JSON of the vanilla density function `id` (`minecraft:` is optional).
        #[must_use]
        pub fn vanilla_density_function(id: &str) -> Option<&'static str> {
            match id.strip_prefix("minecraft:").unwrap_or(id) {
                #(#arms)*
                _ => None,
            }
        }
    )
}
