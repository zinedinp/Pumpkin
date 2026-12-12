use std::collections::BTreeMap;

use pumpkin_protocol::java::server::config::{ModListPayload, ModProperties};
use pumpkin_util::identifier::Identifier;

/// The custom payload channel of the client's brand (`BrandPayload`).
pub const BRAND_CHANNEL: &str = "minecraft:brand";

/// `BrandPayload` read and `ClientDebugInfo.setBrand`: a client names its brand once.
///
/// # Errors
/// When `data` is no string of at most 32767 characters or the brand came before; vanilla
/// disconnects the client then.
pub fn read_brand(mut data: &[u8], before: Option<&str>) -> Result<String, String> {
    use pumpkin_protocol::ser::NetworkReadExt;
    if let Some(before) = before {
        return Err(format!("Brand already set to {before}"));
    }
    data.get_str().map(String::from).map_err(|e| e.to_string())
}

/// `ClientDebugInfo`: what a client reported about its mods in `minecraft:mod_list`, for
/// reports. The brand stays in [`super::JavaClient::brand`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientDebugInfo {
    /// `modProperties`: none until a non-empty list came.
    mods: Option<BTreeMap<Identifier, ModProperties>>,
    properties: usize,
}

impl ClientDebugInfo {
    /// `MAX_ALLOWED_PROPERTIES`, over every list a client sends.
    pub const MAX_PROPERTIES: usize = 262_144;

    /// `appendModInfo`: adds a list to what came before. A client may send several, but never
    /// the same property of a mod twice.
    ///
    /// # Errors
    /// When a property came before or there are more than [`Self::MAX_PROPERTIES`]; vanilla
    /// disconnects the client then. What came before the error stays.
    pub fn append_mod_info(&mut self, payload: ModListPayload) -> Result<(), String> {
        if payload.entries.is_empty() {
            return Ok(());
        }
        let mods = self.mods.get_or_insert_with(BTreeMap::new);
        for (mod_id, properties) in payload.entries {
            let known = mods.entry(mod_id.clone()).or_default();
            for (property, value) in properties {
                if self.properties >= Self::MAX_PROPERTIES {
                    return Err("Max number of mod properties reached".to_owned());
                }
                if let Some(old) = known.get(&property) {
                    return Err(format!(
                        "Duplicate mod property: {mod_id}/{property}, old: {old}, new: {value}"
                    ));
                }
                known.insert(property, value);
                self.properties += 1;
            }
        }
        mods.retain(|_, properties| !properties.is_empty());
        Ok(())
    }

    /// The reported mods with their properties; empty when none were.
    pub fn mods(&self) -> impl Iterator<Item = (&Identifier, &ModProperties)> {
        self.mods.iter().flatten()
    }

    /// `print`: `brand(N mods)`, or `none` when the client reported neither.
    #[must_use]
    pub fn print(&self, brand: Option<&str>) -> String {
        if brand.is_none() && self.mods.is_none() {
            return "none".to_owned();
        }
        let count = self.mods.as_ref().map_or(0, BTreeMap::len);
        format!("{}({count} mods)", brand.unwrap_or("<unknown>"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(entries: &[(&str, &[(&str, &str)])]) -> ModListPayload {
        ModListPayload {
            entries: entries
                .iter()
                .map(|(id, properties)| {
                    (
                        Identifier::parse(id).unwrap(),
                        properties
                            .iter()
                            .map(|(k, v)| (Identifier::parse(k).unwrap(), (*v).to_owned()))
                            .collect(),
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn prints_like_vanilla() {
        let mut info = ClientDebugInfo::default();
        assert_eq!(info.print(None), "none");
        assert_eq!(info.print(Some("vanilla")), "vanilla(0 mods)");
        info.append_mod_info(list(&[])).unwrap();
        assert_eq!(info.print(None), "none", "the vanilla client's empty list");
        info.append_mod_info(list(&[
            ("melon:melon", &[("melon:version", "0.15.1")]),
            ("melon:bei", &[("melon:version", "1.4.0")]),
            ("melon:empty", &[]),
        ]))
        .unwrap();
        assert_eq!(info.print(Some("melon")), "melon(2 mods)");
        assert_eq!(info.print(None), "<unknown>(2 mods)");
    }

    #[test]
    fn the_brand_comes_once() {
        let mut data = Vec::new();
        pumpkin_protocol::ser::NetworkWriteExt::write_string(&mut data, "melon").unwrap();
        assert_eq!(read_brand(&data, None).unwrap(), "melon");
        assert_eq!(
            read_brand(&data, Some("vanilla")).unwrap_err(),
            "Brand already set to vanilla"
        );
        assert!(read_brand(&[5, b'a'], None).is_err(), "cut short");
    }

    #[test]
    fn lists_add_up_but_a_property_comes_once() {
        let mut info = ClientDebugInfo::default();
        info.append_mod_info(list(&[("melon:bei", &[("melon:version", "1.4.0")])]))
            .unwrap();
        info.append_mod_info(list(&[("melon:bei", &[("melon:side", "client")])]))
            .unwrap();
        assert_eq!(info.mods().next().unwrap().1.len(), 2);
        let error = info
            .append_mod_info(list(&[("melon:bei", &[("melon:version", "2.0.0")])]))
            .unwrap_err();
        assert!(error.starts_with("Duplicate mod property: melon:bei/melon:version"));
    }
}
