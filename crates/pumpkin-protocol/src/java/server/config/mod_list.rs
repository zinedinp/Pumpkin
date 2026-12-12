use std::collections::BTreeMap;

use pumpkin_util::identifier::Identifier;

use crate::{
    ReadingError,
    ser::{NetworkReadExt, NetworkWriteExt, WritingError},
};

/// The custom payload channel of [`ModListPayload`].
pub const MOD_LIST_CHANNEL: &str = "minecraft:mod_list";

/// A mod's properties: `PropertyMap`.
pub type ModProperties = BTreeMap<Identifier, String>;

/// The body of a `minecraft:mod_list` custom payload (26.4 `ModListPayload`).
///
/// The mods a client reports, by identifier, each with its properties. Serverbound in
/// configuration and play; the vanilla client sends an empty one right after its brand. The
/// server only records it (`ClientDebugInfo`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModListPayload {
    pub entries: BTreeMap<Identifier, ModProperties>,
}

impl ModListPayload {
    /// `MAX_MOD_ENTRY_COUNT`.
    pub const MAX_MODS: usize = 8192;
    /// `PropertyMap.MAX_PROPERTY_COUNT`.
    pub const MAX_PROPERTIES: usize = 32;
    /// `PropertyMap`'s `stringUtf8(128)`.
    pub const MAX_VALUE: usize = 128;
    /// `Identifier.STREAM_CODEC`'s string bound.
    const MAX_IDENTIFIER: usize = 32767;

    /// Reads the payload's bytes (after the channel), with vanilla's limits.
    ///
    /// # Errors
    /// When the bytes are not a mod list within the limits, or there are bytes left over.
    pub fn read(mut data: &[u8]) -> Result<Self, ReadingError> {
        let read = &mut data;
        let mut entries = BTreeMap::new();
        for _ in 0..count(read, Self::MAX_MODS)? {
            let mod_id = identifier(read)?;
            let mut properties = BTreeMap::new();
            for _ in 0..count(read, Self::MAX_PROPERTIES)? {
                let key = identifier(read)?;
                let value = read.get_str_bounded(Self::MAX_VALUE)?;
                properties.insert(key, value.into_string());
            }
            entries.insert(mod_id, properties);
        }
        if !read.is_empty() {
            return Err(ReadingError::Message(format!(
                "{} bytes after the mod list",
                read.len()
            )));
        }
        Ok(Self { entries })
    }

    /// Writes the payload's bytes (after the channel).
    ///
    /// # Errors
    /// When writing fails.
    pub fn write(&self, mut write: impl std::io::Write) -> Result<(), WritingError> {
        write.write_var_int(&len(self.entries.len()))?;
        for (mod_id, properties) in &self.entries {
            write.write_string(&mod_id.to_string())?;
            write.write_var_int(&len(properties.len()))?;
            for (key, value) in properties {
                write.write_string(&key.to_string())?;
                write.write_string(value)?;
            }
        }
        Ok(())
    }
}

fn len(n: usize) -> crate::VarInt {
    crate::VarInt(i32::try_from(n).unwrap_or(i32::MAX))
}

/// `ByteBufCodecs.readCount`.
fn count(read: &mut &[u8], max: usize) -> Result<usize, ReadingError> {
    let n = read.get_var_int()?.0;
    let n = usize::try_from(n).map_err(|_| ReadingError::Message(format!("negative count {n}")))?;
    if n > max {
        return Err(ReadingError::TooLarge(format!(
            "{n} elements, at most {max}"
        )));
    }
    Ok(n)
}

fn identifier(read: &mut &[u8]) -> Result<Identifier, ReadingError> {
    let text = read.get_str_bounded(ModListPayload::MAX_IDENTIFIER)?;
    Identifier::parse(&text).map_err(|e| ReadingError::Message(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(text: &str) -> Identifier {
        Identifier::parse(text).unwrap()
    }

    #[test]
    fn the_vanilla_client_s_empty_list_is_one_zero() {
        let mut bytes = Vec::new();
        ModListPayload::default().write(&mut bytes).unwrap();
        assert_eq!(bytes, [0]);
        assert_eq!(
            ModListPayload::read(&bytes).unwrap(),
            ModListPayload::default()
        );
    }

    #[test]
    fn a_mod_list_round_trips() {
        let payload = ModListPayload {
            entries: BTreeMap::from([
                (
                    id("melon:melon"),
                    BTreeMap::from([(id("melon:version"), "0.15.1".into())]),
                ),
                (
                    id("melon:bei"),
                    BTreeMap::from([
                        (id("melon:version"), "1.4.0".into()),
                        (id("melon:side"), "client".into()),
                    ]),
                ),
            ]),
        };
        let mut bytes = Vec::new();
        payload.write(&mut bytes).unwrap();
        assert_eq!(ModListPayload::read(&bytes).unwrap(), payload);
    }

    #[test]
    fn vanilla_s_limits_hold() {
        let mut too_many = Vec::new();
        NetworkWriteExt::write_var_int(&mut too_many, &len(ModListPayload::MAX_MODS + 1)).unwrap();
        assert!(ModListPayload::read(&too_many).is_err());

        let long = ModListPayload {
            entries: BTreeMap::from([(
                id("melon:x"),
                BTreeMap::from([(id("melon:v"), "9".repeat(ModListPayload::MAX_VALUE + 1))]),
            )]),
        };
        let mut bytes = Vec::new();
        long.write(&mut bytes).unwrap();
        assert!(ModListPayload::read(&bytes).is_err());

        let mut bad_id = Vec::new();
        NetworkWriteExt::write_var_int(&mut bad_id, &len(1)).unwrap();
        bad_id.write_string("Melon:Upper").unwrap();
        NetworkWriteExt::write_var_int(&mut bad_id, &len(0)).unwrap();
        assert!(ModListPayload::read(&bad_id).is_err());

        let mut trailing = vec![0];
        trailing.push(7);
        assert!(ModListPayload::read(&trailing).is_err());
    }
}
