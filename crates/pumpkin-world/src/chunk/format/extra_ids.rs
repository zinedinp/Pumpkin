//! Pump chunks name the extra (mod) block states they hold. Extra ids follow the order mods
//! registered in, so they only hold for the registry that wrote them; a chunk with any carries a
//! table from each raw id to its block's name, and reading moves them to the running registry.
//! A state whose mod is gone reads as air. Chunks without extra ids are written as before.
//!
//! Vanilla ids of a chunk an older version wrote go through its [`LegacyRemap`] (upstream PR
//! #4907); extra ids are past that version's tables, so the name table comes first.

use std::collections::HashMap;

use bytes::{Buf, BufMut};
use pumpkin_data::{Block, BlockId, BlockStateId, extra};

use crate::chunk::ChunkParsingError;
use crate::chunk::format::legacy::LegacyRemap;
use crate::chunk::palette::BlockPalette;

/// The chunk flag for a table after the heightmaps.
pub(super) const FLAG: u8 = 1 << 6;

/// Longest block name read back.
const MAX_NAME: usize = 256;

/// The table for `sections`, or none when they hold no extra id.
pub(super) fn table(sections: &[BlockPalette]) -> Option<Vec<u8>> {
    if extra::state_ids().is_empty() {
        return None;
    }
    let mut ids = Vec::new();
    for section in sections {
        section.ids_from(BlockStateId::COUNT, &mut ids);
    }
    let entries: Vec<_> = ids
        .into_iter()
        .filter_map(|raw| {
            let block = extra::block_of_state(raw)?;
            let first = block.states.first()?.id.as_u16();
            Some((raw, block, raw.checked_sub(first)?))
        })
        .collect();
    if entries.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    out.put_u16(entries.len() as u16);
    for (raw, block, index) in entries {
        out.put_u16(raw);
        out.put_u16(block.id.as_u16());
        out.put_u16(index);
        out.put_u16(block.name.len() as u16);
        out.extend_from_slice(block.name.as_bytes());
    }
    Some(out)
}

/// Raw ids of a chunk to the running registry's.
#[derive(Default)]
pub(super) struct Remap {
    states: HashMap<u16, BlockStateId>,
    blocks: HashMap<u16, u16>,
    legacy: Option<&'static LegacyRemap>,
}

impl Remap {
    /// No extra ids; vanilla ids through `legacy` when the chunk is older.
    pub(super) fn new(legacy: Option<&'static LegacyRemap>) -> Self {
        Self {
            legacy,
            ..Self::default()
        }
    }

    /// Reads a table [`table`] wrote.
    pub(super) fn read(
        buf: &mut &[u8],
        legacy: Option<&'static LegacyRemap>,
    ) -> Result<Self, ChunkParsingError> {
        let eof = || {
            ChunkParsingError::ErrorDeserializingChunk("Unexpected EOF reading extra ids".into())
        };
        if buf.remaining() < 2 {
            return Err(eof());
        }
        let count = buf.get_u16();
        let mut remap = Self::new(legacy);
        for _ in 0..count {
            if buf.remaining() < 8 {
                return Err(eof());
            }
            let (raw, raw_block, index) = (buf.get_u16(), buf.get_u16(), buf.get_u16());
            let len = usize::from(buf.get_u16());
            if len > MAX_NAME || buf.remaining() < len {
                return Err(eof());
            }
            let name = std::str::from_utf8(&buf[..len]).unwrap_or_default();
            let block = extra::block_by_name(name);
            buf.advance(len);
            let state = block
                .and_then(|b| b.states.get(usize::from(index)))
                .map_or(BlockStateId::AIR, |s| s.id);
            remap.states.insert(raw, state);
            remap
                .blocks
                .insert(raw_block, block.map_or(Block::AIR.id, |b| b.id).as_u16());
        }
        Ok(remap)
    }

    /// The running id of the raw state id `raw`.
    pub(super) fn state(&self, raw: u16) -> BlockStateId {
        self.states.get(&raw).copied().unwrap_or_else(|| {
            BlockStateId::new_or_air(self.legacy.map_or(raw, |legacy| legacy.block_state(raw)))
        })
    }

    /// The running id of the raw block id `raw`.
    pub(super) fn block(&self, raw: u16) -> Option<BlockId> {
        BlockId::new(
            self.blocks
                .get(&raw)
                .copied()
                .unwrap_or_else(|| self.legacy.map_or(raw, |legacy| legacy.block(raw))),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(out: &mut Vec<u8>, raw: u16, raw_block: u16, index: u16, name: &str) {
        out.put_u16(raw);
        out.put_u16(raw_block);
        out.put_u16(index);
        out.put_u16(name.len() as u16);
        out.extend_from_slice(name.as_bytes());
    }

    #[test]
    fn ids_follow_the_name_and_a_missing_mod_reads_as_air() {
        let block = extra::add_copy("remap_test:moved", &Block::OAK_STAIRS).unwrap();
        // What another registry wrote: the block's third state under ids that are not its own.
        let (old_state, old_block) = (BlockStateId::COUNT + 250, BlockId::COUNT + 250);
        let mut table = Vec::new();
        table.put_u16(2);
        entry(&mut table, old_state, old_block, 2, "remap_test:moved");
        entry(
            &mut table,
            old_state + 1,
            old_block + 1,
            0,
            "remap_test:gone",
        );
        let remap = Remap::read(&mut table.as_slice(), None).unwrap();
        assert_eq!(remap.state(old_state), block.states[2].id);
        assert_eq!(remap.block(old_block), Some(block.id));
        assert_eq!(remap.state(old_state + 1), BlockStateId::AIR);
        assert_eq!(remap.block(old_block + 1), Some(Block::AIR.id));
        // Vanilla ids pass through.
        let stone = Block::STONE.default_state.id;
        assert_eq!(remap.state(stone.as_u16()), stone);
    }

    #[test]
    fn an_older_chunk_keeps_its_mod_blocks_and_remaps_vanilla_ids() {
        let block = extra::add_copy("remap_test:old", &Block::OAK_STAIRS).unwrap();
        // 26.3 had 35723 states; its extra ids started there, past its legacy table.
        let legacy = super::super::legacy::remap_for(5023).expect("26.3 remap");
        let (old_state, old_block) = (35_723 + 4, 1_200);
        let mut table = Vec::new();
        table.put_u16(1);
        entry(&mut table, old_state, old_block, 1, "remap_test:old");
        let remap = Remap::read(&mut table.as_slice(), Some(legacy)).unwrap();
        assert_eq!(remap.state(old_state), block.states[1].id);
        assert_eq!(remap.block(old_block), Some(block.id));
        // 26.3's cactus moved in 26.4.
        assert_eq!(remap.state(8599), Block::CACTUS.default_state.id);
        assert_eq!(
            Remap::new(Some(legacy)).state(8599),
            Block::CACTUS.default_state.id
        );
    }

    #[test]
    fn a_table_names_the_extra_states_of_its_sections() {
        let block = extra::add_copy("remap_test:named", &Block::IRON_BLOCK).unwrap();
        let mut section = BlockPalette::default();
        section.set(0, 0, 0, block.default_state.id);
        section.set(1, 0, 0, Block::STONE.default_state.id);
        let written = table(std::slice::from_ref(&section)).unwrap();
        let remap = Remap::read(&mut written.as_slice(), None).unwrap();
        let raw = block.default_state.id.as_u16();
        assert_eq!(remap.state(raw), block.default_state.id);
        assert_eq!(remap.states.len(), 1);
        assert!(table(&[BlockPalette::default()]).is_none());
    }

    #[test]
    fn ids_that_read_as_one_share_a_palette_entry() {
        let (a, b) = (BlockStateId::COUNT + 240, BlockStateId::COUNT + 241);
        let stone = Block::STONE.default_state.id;
        let mut bytes = Vec::new();
        bytes.put_u8(1);
        bytes.put_u16(3);
        for id in [stone.as_u16(), a, b] {
            bytes.put_u16(id);
            bytes.put_u16(0);
        }
        bytes.extend((0..BlockPalette::VOLUME).map(|i| (i % 3) as u8));
        let missing = |raw: u16| {
            if raw >= BlockStateId::COUNT {
                BlockStateId::AIR
            } else {
                BlockStateId::new_or_air(raw)
            }
        };
        let palette = BlockPalette::read_pump_binary(&mut bytes.as_slice(), missing).unwrap();
        assert_eq!(palette.get(0, 0, 0), stone);
        let mut ids = Vec::new();
        palette.ids_from(0, &mut ids);
        ids.sort_unstable();
        assert_eq!(ids, [BlockStateId::AIR.as_u16(), stone.as_u16()]);
    }
}
