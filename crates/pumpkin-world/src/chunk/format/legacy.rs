//! Reads the numeric ids of `.pump` chunks from before the format named its blocks.
//!
//! The ids are those of the game version that wrote the chunk, so each such version has a table
//! of its registries in `assets/legacy`. Mod states came after them and are named in the chunk.

use std::{collections::HashMap, sync::OnceLock};

use bytes::Buf;
use pumpkin_data::{Block, BlockId, BlockStateId, biome::Biome, extra, fluid::Fluid};
use serde::Deserialize;

use super::PumpBiomeIds;
use crate::{
    chunk::ChunkParsingError,
    generation::structure::template::{BlockStateResolver, PaletteEntry},
};

/// The chunk flag for a table of mod blocks after the heightmaps.
pub(super) const MOD_BLOCKS_FLAG: u8 = 1 << 6;

/// Longest mod block name read back.
const MAX_NAME: usize = 256;

#[derive(Deserialize)]
#[serde(untagged)]
enum LegacyBlock {
    Plain(String),
    WithProperties(String, Vec<(String, Vec<String>)>),
}

#[derive(Deserialize)]
struct LegacyRegistries {
    blocks: Vec<LegacyBlock>,
    biomes: Vec<String>,
    fluids: Vec<String>,
}

/// The ids of an older game version to this one's.
pub(super) struct LegacyRemap {
    block_states: Box<[u16]>,
    blocks: Box<[u16]>,
    biomes: PumpBiomeIds,
    fluids: Box<[u16]>,
}

impl LegacyRemap {
    #[expect(clippy::expect_used)]
    fn from_json(json: &str) -> Self {
        let registries: LegacyRegistries =
            serde_json::from_str(json).expect("legacy registry asset is valid");

        let mut block_states = Vec::new();
        let mut blocks = Vec::with_capacity(registries.blocks.len());
        for block in &registries.blocks {
            let (name, properties) = match block {
                LegacyBlock::Plain(name) => (name, &[][..]),
                LegacyBlock::WithProperties(name, properties) => (name, &properties[..]),
            };
            let current = Block::from_name(name).unwrap_or(&Block::AIR);
            blocks.push(current.id.as_u16());

            let state_count: usize = properties.iter().map(|(_, values)| values.len()).product();
            for index in 0..state_count {
                let mut remaining = index;
                let mut parts = Vec::with_capacity(properties.len());
                for (key, values) in properties.iter().rev() {
                    parts.push(format!("{key}={}", values[remaining % values.len()]));
                    remaining /= values.len();
                }
                parts.reverse();
                let entry = if parts.is_empty() {
                    PaletteEntry::new(name.clone())
                } else {
                    PaletteEntry::from_string(&format!("{name}[{}]", parts.join(",")))
                };
                let state = BlockStateResolver::resolve_simple(&entry)
                    .map_or(current.default_state.id, |state| state.id);
                block_states.push(state.as_u16());
            }
        }

        let mut biomes = [0; _];
        for (id, name) in biomes.iter_mut().zip(&registries.biomes) {
            *id = Biome::from_name(name).map_or(0, |biome| biome.id);
        }
        let fluids = registries
            .fluids
            .iter()
            .map(|name| {
                Fluid::from_registry_key(name.trim_start_matches("flowing_"))
                    .map_or(0, |fluid| fluid.id)
            })
            .collect();

        Self {
            block_states: block_states.into_boxed_slice(),
            blocks: blocks.into_boxed_slice(),
            biomes,
            fluids,
        }
    }

    pub(super) const fn biomes(&self) -> &PumpBiomeIds {
        &self.biomes
    }
}

const LEGACY_FILES: [(i32, &str); 2] = [
    (5023, include_str!("../../../../../assets/legacy/5023.json")),
    (5136, include_str!("../../../../../assets/legacy/5136.json")),
];

static REMAPS: [OnceLock<LegacyRemap>; LEGACY_FILES.len()] =
    [const { OnceLock::new() }; LEGACY_FILES.len()];

/// The remap for chunks `data_version` wrote, if its ids are known.
pub(super) fn remap_for(data_version: i32) -> Option<&'static LegacyRemap> {
    let index = LEGACY_FILES
        .iter()
        .position(|&(version, _)| version == data_version)?;
    Some(REMAPS[index].get_or_init(|| LegacyRemap::from_json(LEGACY_FILES[index].1)))
}

/// The numeric ids of one chunk to the running registry's.
#[derive(Default)]
pub(super) struct NumericIds {
    legacy: Option<&'static LegacyRemap>,
    mod_states: HashMap<u16, BlockStateId>,
    mod_blocks: HashMap<u16, BlockId>,
}

impl NumericIds {
    /// Ids of `legacy`'s version, or of this one.
    pub(super) fn new(legacy: Option<&'static LegacyRemap>) -> Self {
        Self {
            legacy,
            ..Self::default()
        }
    }

    /// Reads the chunk's mod blocks; those of a missing mod become air.
    pub(super) fn read_mod_blocks(&mut self, buf: &mut &[u8]) -> Result<(), ChunkParsingError> {
        let invalid =
            || ChunkParsingError::ErrorDeserializingChunk("Invalid Pump mod block table".into());
        let count = buf.try_get_u16().map_err(|_| invalid())?;
        for _ in 0..count {
            if buf.remaining() < 8 {
                return Err(invalid());
            }
            let (raw, raw_block, index) = (buf.get_u16(), buf.get_u16(), buf.get_u16());
            let len = usize::from(buf.get_u16());
            if len > MAX_NAME || buf.remaining() < len {
                return Err(invalid());
            }
            let name = std::str::from_utf8(&buf[..len]).map_err(|_| invalid())?;
            let block = extra::block_by_name(name);
            buf.advance(len);
            let state = block
                .and_then(|block| block.states.get(usize::from(index)))
                .map_or(BlockStateId::AIR, |state| state.id);
            self.mod_states.insert(raw, state);
            self.mod_blocks
                .insert(raw_block, block.map_or(Block::AIR.id, |block| block.id));
        }
        Ok(())
    }

    pub(super) fn block_state(&self, raw: u16) -> BlockStateId {
        self.mod_states.get(&raw).copied().unwrap_or_else(|| {
            BlockStateId::new_or_air(self.legacy.map_or(raw, |legacy| {
                legacy
                    .block_states
                    .get(usize::from(raw))
                    .copied()
                    .unwrap_or(0)
            }))
        })
    }

    pub(super) fn block(&self, raw: u16) -> Option<&'static Block> {
        let id = match (self.mod_blocks.get(&raw), self.legacy) {
            (Some(&id), _) => Some(id),
            (None, Some(legacy)) => BlockId::new(*legacy.blocks.get(usize::from(raw))?),
            (None, None) => BlockId::new(raw),
        };
        id.map(Block::from_id)
    }

    pub(super) fn fluid(&self, raw: u16) -> Option<&'static Fluid> {
        Fluid::from_id(match self.legacy {
            Some(legacy) => *legacy.fluids.get(usize::from(raw))?,
            None => raw,
        })
    }
}

#[cfg(test)]
mod tests {
    use bytes::BufMut;

    use super::*;

    #[test]
    fn older_ids_follow_their_names() {
        let ids = NumericIds::new(remap_for(5023));
        // 26.3's cactus moved in 26.4, and its flowing fluids were their own entries.
        assert_eq!(ids.block_state(8599), Block::CACTUS.default_state.id);
        assert_eq!(ids.fluid(2).map(|fluid| fluid.id), Some(Fluid::WATER.id));
        assert_eq!(
            remap_for(5023).map(|legacy| legacy.biomes()[27]),
            Some(Biome::ICE_SPIKES.id)
        );

        let ids = NumericIds::new(remap_for(5136));
        for id in 0..BlockId::COUNT {
            let Some(block) = BlockId::new(id).map(Block::from_id) else {
                continue;
            };
            assert_eq!(ids.block(id).map(|block| block.id), Some(block.id));
            for state in block.states {
                assert_eq!(ids.block_state(state.id.as_u16()), state.id);
            }
        }
    }

    #[test]
    fn mod_blocks_follow_their_names_and_a_missing_mod_reads_as_air() {
        let block = extra::add_copy("legacy_test:moved", &Block::OAK_STAIRS).unwrap();
        let (state, id) = (BlockStateId::COUNT + 250, BlockId::COUNT + 250);
        let mut table = Vec::new();
        table.put_u16(2);
        for (offset, index, name) in [(0, 2, "legacy_test:moved"), (1, 0, "legacy_test:gone")] {
            table.put_u16(state + offset);
            table.put_u16(id + offset);
            table.put_u16(index);
            table.put_u16(name.len() as u16);
            table.extend_from_slice(name.as_bytes());
        }
        let mut ids = NumericIds::new(remap_for(5136));
        ids.read_mod_blocks(&mut table.as_slice()).unwrap();
        assert_eq!(ids.block_state(state), block.states[2].id);
        assert_eq!(ids.block(id).map(|block| block.id), Some(block.id));
        assert_eq!(ids.block_state(state + 1), BlockStateId::AIR);
        let stone = Block::STONE.default_state.id;
        assert_eq!(ids.block_state(stone.as_u16()), stone);
    }
}
