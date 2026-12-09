use serde::{Deserialize, Serialize};

/// Zip-mod folder: content, WASM, and native cdylibs. Separate from `plugins`.
#[derive(Deserialize, Serialize, Clone, Debug, toml_spanner::Toml)]
#[serde(default)]
#[toml(ignore_unknown_fields, recoverable)]
pub struct ModsConfig {
    /// Scan `dir` for `.zip` mods at start.
    #[toml(default = Self::default().enabled)]
    pub enabled: bool,
    /// Folder of `.zip` files, relative to the working directory.
    #[toml(default = Self::default().dir)]
    pub dir: String,
    /// Build a native module from the source in its zip when no prebuilt library for this
    /// OS/Arch exists.
    #[toml(default = Self::default().compile_source)]
    pub compile_source: bool,
}

impl Default for ModsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            dir: "./mods".to_owned(),
            compile_source: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_enables_the_mods_folder() {
        let config = ModsConfig::default();
        assert!(config.enabled);
        assert_eq!(config.dir, "./mods");
        assert!(config.compile_source);
    }
}
