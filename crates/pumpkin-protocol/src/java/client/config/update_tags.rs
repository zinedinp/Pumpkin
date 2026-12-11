use std::io::Write;

use crate::{ClientPacket, WritingError, ser::NetworkWriteExt};

use crate::codec::var_int::VarInt;
use pumpkin_data::{
    extra::tags,
    packet::clientbound::config::UPDATE_TAGS,
    tag::{RegistryKey, get_registry_key_tags},
};
use pumpkin_macros::java_packet;
use pumpkin_util::version::JavaMinecraftVersion;

#[java_packet(UPDATE_TAGS)]
pub struct CUpdateTags<'a> {
    pub tags: &'a [pumpkin_data::tag::RegistryKey],
}

impl<'a> CUpdateTags<'a> {
    #[must_use]
    pub const fn new(tags: &'a [RegistryKey]) -> Self {
        Self { tags }
    }
}

impl ClientPacket for CUpdateTags<'_> {
    fn write_packet_data(
        &self,
        mut write: impl Write,
        version: &JavaMinecraftVersion,
    ) -> Result<(), WritingError> {
        let valid_keys: Vec<_> = self
            .tags
            .iter()
            .copied()
            .filter(|key| key.is_valid_for_version(*version))
            .collect();

        write.write_list(&valid_keys, |p, &registry_key| {
            p.write_string(&format!("minecraft:{}", registry_key.identifier_string()))?;

            let vanilla: Vec<_> = get_registry_key_tags(*version, registry_key)
                .map(|values| values.entries().collect())
                .unwrap_or_default();
            // Mods' tags: members of a vanilla tag join it, new tags follow the vanilla ones.
            let extra = tags::all(registry_key);
            let added_to = |key: &str| extra.iter().find(|(name, _)| name == key);
            let new_tags: Vec<_> = extra
                .iter()
                .filter(|(name, _)| !vanilla.iter().any(|(key, _)| *key == name))
                .collect();
            let count = vanilla.len() + new_tags.len();
            p.write_var_int(&count.try_into().map_err(|_| {
                WritingError::Message(format!("{count} isn't representable as a VarInt"))
            })?)?;

            for (key, tag) in vanilla {
                // This is technically a `ResourceLocation` but same thing
                p.write_string_bounded(key, u16::MAX as usize)?;
                match added_to(key) {
                    None => p.write_list(tag.1, |p, &id| p.write_var_int(&VarInt::from(id)))?,
                    Some((_, ids)) => {
                        let mut all = tag.1.to_vec();
                        all.extend(ids.iter().filter(|id| !tag.1.contains(id)));
                        p.write_list(&all, |p, &id| p.write_var_int(&VarInt::from(id)))?;
                    }
                }
            }
            for (key, ids) in new_tags {
                p.write_string_bounded(key, u16::MAX as usize)?;
                p.write_list(ids, |p, &id| p.write_var_int(&VarInt::from(id)))?;
            }

            Ok(())
        })
    }
}
