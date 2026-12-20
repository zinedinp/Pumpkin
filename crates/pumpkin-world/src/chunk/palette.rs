use std::{collections::HashMap, hash::Hash};

use pumpkin_data::{
    BlockState, BlockStateId,
    block_properties::{has_random_ticks, is_air, is_liquid},
    fluid::Fluid,
};
use pumpkin_util::encompassing_bits;
use rustc_hash::FxHashMap;
use tracing::warn;

use super::format::{ChunkSectionBiomes, ChunkSectionBlockStates};

fn bedrock_palette_bits(palette_len: usize) -> u8 {
    match encompassing_bits(palette_len) {
        bits @ 0..=6 => bits,
        7..=8 => 8,
        _ => 16,
    }
}

/// 3d array indexed by y,z,x
type AbstractCube<T, const DIM: usize> = [[[T; DIM]; DIM]; DIM];

#[inline]
#[must_use]
pub fn has_random_ticking_fluid(id: BlockStateId) -> bool {
    Fluid::from_state_id(id).is_some_and(|fluid| Fluid::same_fluid_type(fluid.id, Fluid::LAVA.id))
}

/// Returns the block state for Bedrock's secondary water storage.
///
/// Java stores water inside waterlogged and aquatic block states, while Bedrock stores it in a
/// separate subchunk layer. Pure fluid blocks stay in the primary layer.
#[must_use]
pub fn bedrock_water_state(id: BlockStateId) -> BlockStateId {
    let state = BlockState::from_id(id);
    if state.is_waterlogged() || (state.is_liquid() && Fluid::from_state_id(id).is_none()) {
        pumpkin_data::Block::WATER.default_state.id
    } else {
        pumpkin_data::Block::AIR.default_state.id
    }
}

#[derive(Clone)]
pub struct HeterogeneousPaletteData<V: Hash + Eq + Copy, const DIM: usize> {
    storage: PaletteStorage<V, DIM>,
    palette: Vec<V>,
    counts: Vec<u16>,
}

#[derive(Clone)]
enum PaletteStorage<V, const DIM: usize> {
    Dense(Box<AbstractCube<V, DIM>>),
    Packed(PackedIndices),
}

/// A cube's palette indices, `bits` (1, 2, 4 or 8) to a slot in y, z, x order, packed into
/// longs lowest slot first: vanilla's `SimpleBitStorage` at those widths, so every access is a
/// shift and a mask. The width only grows as the palette does; a section read or built again
/// gets the narrowest one.
#[derive(Clone)]
struct PackedIndices {
    bits: u8,
    words: Box<[u64]>,
}

impl PackedIndices {
    /// The narrowest width that holds indices into a palette of `len` entries.
    const fn bits_for(len: usize) -> u8 {
        match len {
            0..=2 => 1,
            3..=4 => 2,
            5..=16 => 4,
            _ => 8,
        }
    }

    fn zeroed(bits: u8, volume: usize) -> Self {
        Self {
            bits,
            words: vec![0; (volume * usize::from(bits)).div_ceil(64)].into_boxed_slice(),
        }
    }

    /// Packs one index per slot, each below `1 << bits`.
    fn from_indices(indices: &[u8], bits: u8) -> Self {
        let mut packed = Self::zeroed(bits, indices.len());
        let per_word = 64 / usize::from(bits);
        for (word, slots) in packed.words.iter_mut().zip(indices.chunks(per_word)) {
            *word = slots
                .iter()
                .rev()
                .fold(0, |word, &index| (word << bits) | u64::from(index));
        }
        packed
    }

    const fn mask(&self) -> u64 {
        (1 << self.bits) - 1
    }

    /// The word slot `i` is in and its bit offset there.
    #[inline]
    const fn locate(&self, i: usize) -> (usize, u32) {
        let width_log = self.bits.trailing_zeros();
        let per_word_log = 6 - width_log;
        (
            i >> per_word_log,
            ((i & ((1 << per_word_log) - 1)) as u32) << width_log,
        )
    }

    #[inline]
    fn get(&self, i: usize) -> usize {
        let (word, offset) = self.locate(i);
        ((self.words[word] >> offset) & self.mask()) as usize
    }

    #[inline]
    fn set(&mut self, i: usize, index: usize) {
        let (word, offset) = self.locate(i);
        let mask = self.mask() << offset;
        self.words[word] = (self.words[word] & !mask) | (((index as u64) << offset) & mask);
    }

    /// Every slot's index, in order.
    fn iter(&self, volume: usize) -> impl Iterator<Item = usize> + '_ {
        let (bits, mask) = (u32::from(self.bits), self.mask());
        self.words
            .iter()
            .flat_map(move |&word| {
                (0..64 / bits).map(move |slot| ((word >> (slot * bits)) & mask) as usize)
            })
            .take(volume)
    }

    /// The same indices `bits` wide.
    fn widened(&self, bits: u8, volume: usize) -> Self {
        let mut wide = Self::zeroed(bits, volume);
        for (i, index) in self.iter(volume).enumerate() {
            wide.set(i, index);
        }
        wide
    }
}

/// Slot of `(x, y, z)` in a cube's y, z, x order.
#[inline]
const fn slot<const DIM: usize>(x: usize, y: usize, z: usize) -> usize {
    (y * DIM + z) * DIM + x
}

impl<V: Hash + Eq + Copy + Default, const DIM: usize> HeterogeneousPaletteData<V, DIM> {
    fn get(&self, x: usize, y: usize, z: usize) -> V {
        debug_assert!(x < DIM);
        debug_assert!(y < DIM);
        debug_assert!(z < DIM);

        match &self.storage {
            PaletteStorage::Dense(cube) => cube[y][z][x],
            PaletteStorage::Packed(packed) => self.palette[packed.get(slot::<DIM>(x, y, z))],
        }
    }

    /// Returns the Original
    fn set(&mut self, x: usize, y: usize, z: usize, value: V) -> V {
        debug_assert!(x < DIM);
        debug_assert!(y < DIM);
        debug_assert!(z < DIM);

        let original = self.get(x, y, z);
        if original == value {
            return original;
        }

        let original_index = self
            .palette
            .iter()
            .position(|v| v == &original)
            .unwrap_or(0);

        // Find or add the new value to the palette.
        let new_index = if let Some(new_index) = self.palette.iter().position(|v| v == &value) {
            self.counts[new_index] += 1;
            new_index
        } else {
            self.palette.push(value);
            self.counts.push(1);
            self.palette.len() - 1
        };

        // Handle storage upgrades or updates
        let mut upgraded = false;
        match &mut self.storage {
            PaletteStorage::Dense(cube) => {
                cube[y][z][x] = value;
            }
            PaletteStorage::Packed(packed) => {
                if new_index < 1 << packed.bits {
                    packed.set(slot::<DIM>(x, y, z), new_index);
                } else if new_index <= 255 {
                    let mut wide =
                        packed.widened(PackedIndices::bits_for(new_index + 1), DIM * DIM * DIM);
                    wide.set(slot::<DIM>(x, y, z), new_index);
                    *packed = wide;
                } else {
                    // Upgrade to Dense
                    let mut cube = Box::new([[[V::default(); DIM]; DIM]; DIM]);
                    for (v, index) in cube
                        .as_flattened_mut()
                        .as_flattened_mut()
                        .iter_mut()
                        .zip(packed.iter(DIM * DIM * DIM))
                    {
                        *v = self.palette[index];
                    }
                    cube[y][z][x] = value;
                    self.storage = PaletteStorage::Dense(cube);
                    upgraded = true;
                }
            }
        }

        self.counts[original_index] -= 1;

        if self.counts[original_index] == 0 {
            let last_index = self.palette.len() - 1;
            // Remove from palette and counts Vecs if the count hits zero.
            self.palette.swap_remove(original_index);
            self.counts.swap_remove(original_index);

            if self.palette.capacity() > 16 && self.palette.len() < self.palette.capacity() / 2 {
                self.palette.shrink_to_fit();
                self.counts.shrink_to_fit();
            }

            // If we are indexed, we need to update all indices because swap_remove changed indices
            if !upgraded
                && original_index != last_index
                && let PaletteStorage::Packed(packed) = &mut self.storage
            {
                for i in 0..DIM * DIM * DIM {
                    if packed.get(i) == last_index {
                        packed.set(i, original_index);
                    }
                }
            }
        }

        original
    }
}

/// Palette keys packed `64 / bits` to a long, lowest bits first, none split across two longs
/// (vanilla `SimpleBitStorage`).
struct PackedKeys<'a> {
    words: &'a [i64],
    bits: u8,
}

impl<'a> PackedKeys<'a> {
    const fn new(words: &'a [i64], bits: u8) -> Self {
        Self { words, bits }
    }

    /// Calls `put` with each slot of `out` and its key, in order. Missing longs read as zero.
    fn unpack_into<T>(&self, out: &mut [T], mut put: impl FnMut(&mut T, usize)) {
        let mask = (1u64 << self.bits) - 1;
        let words = self.words.iter().chain(std::iter::repeat(&0));
        for (slots, &word) in out.chunks_mut(usize::from(64 / self.bits)).zip(words) {
            let mut word = word as u64;
            for slot in slots {
                put(slot, (word & mask) as usize);
                word >>= self.bits;
            }
        }
    }
}

/// A paletted container is a cube of registry ids. It uses a custom compression scheme based on how
/// may distinct registry ids are in the cube.
#[derive(Clone)]
pub enum PalettedContainer<V: Hash + Eq + Copy + Default, const DIM: usize> {
    Homogeneous(V),
    Heterogeneous(Box<HeterogeneousPaletteData<V, DIM>>),
}

impl<V: Hash + Eq + Copy + Default, const DIM: usize> PalettedContainer<V, DIM> {
    pub const SIZE: usize = DIM;
    pub const VOLUME: usize = DIM * DIM * DIM;

    fn from_cube(cube: Box<AbstractCube<V, DIM>>) -> Self {
        let mut palette: Vec<V> = Vec::new();
        let mut counts: Vec<u16> = Vec::new();

        // Iterate over the flattened cube to populate the palette and counts
        for val in cube.as_flattened().as_flattened() {
            if let Some(index) = palette.iter().position(|v| v == val) {
                // Value already exists, increment its count
                counts[index] += 1;
            } else {
                // New value, add it to the palette and start its count
                palette.push(*val);
                counts.push(1);
            }
        }

        if palette.len() == 1 {
            // Fast path: the cube is homogeneous, so we can store just one value
            Self::Homogeneous(palette[0])
        } else {
            // Heterogeneous cube, store the full data
            if palette.len() <= 256 && std::mem::size_of::<V>() > 1 {
                let mut indices = [[[0u8; DIM]; DIM]; DIM];
                for (index, v) in indices
                    .as_flattened_mut()
                    .as_flattened_mut()
                    .iter_mut()
                    .zip(cube.as_flattened().as_flattened())
                {
                    *index = palette.iter().position(|p| p == v).unwrap_or(0) as u8;
                }
                Self::Heterogeneous(Box::new(HeterogeneousPaletteData {
                    storage: PaletteStorage::Packed(PackedIndices::from_indices(
                        indices.as_flattened().as_flattened(),
                        PackedIndices::bits_for(palette.len()),
                    )),
                    palette,
                    counts,
                }))
            } else {
                Self::Heterogeneous(Box::new(HeterogeneousPaletteData {
                    storage: PaletteStorage::Dense(cube),
                    palette,
                    counts,
                }))
            }
        }
    }

    /// Builds a complete palette without paying the bookkeeping cost of individual mutations.
    #[expect(clippy::too_many_lines)]
    pub(crate) fn from_fn(mut value_at: impl FnMut(usize, usize, usize) -> V) -> Self {
        let first = value_at(0, 0, 0);
        let mut first_count: u16 = 1;
        let mut first_diff = None;

        'homogeneous: for y in 0..DIM {
            for z in 0..DIM {
                let x_start = usize::from(y == 0 && z == 0);
                for x in x_start..DIM {
                    let value = value_at(x, y, z);
                    if value == first {
                        first_count += 1;
                    } else {
                        first_diff = Some((x, y, z, value));
                        break 'homogeneous;
                    }
                }
            }
        }

        let Some((diff_x, diff_y, diff_z, second)) = first_diff else {
            return Self::Homogeneous(first);
        };

        let mut palette = Vec::with_capacity(16);
        palette.push(first);
        palette.push(second);
        let mut counts = Vec::<u16>::with_capacity(16);
        counts.push(first_count);
        counts.push(1);

        if std::mem::size_of::<V>() <= 1 {
            let mut cube = Box::new([[[first; DIM]; DIM]; DIM]);
            cube[diff_y][diff_z][diff_x] = second;
            let mut last_val = second;
            let mut last_idx = 1usize;

            for (y, plane) in cube.iter_mut().enumerate().skip(diff_y) {
                let z_start = if y == diff_y { diff_z } else { 0 };
                for (z, row) in plane.iter_mut().enumerate().skip(z_start) {
                    let x_start = if y == diff_y && z == diff_z {
                        diff_x + 1
                    } else {
                        0
                    };
                    for (x, cell) in row.iter_mut().enumerate().skip(x_start) {
                        let value = value_at(x, y, z);
                        *cell = value;
                        let index = if value == last_val {
                            last_idx
                        } else if let Some(idx) = palette.iter().position(|&e| e == value) {
                            last_val = value;
                            last_idx = idx;
                            idx
                        } else {
                            palette.push(value);
                            counts.push(0);
                            last_val = value;
                            last_idx = palette.len() - 1;
                            last_idx
                        };
                        counts[index] += 1;
                    }
                }
            }

            return Self::Heterogeneous(Box::new(HeterogeneousPaletteData {
                storage: PaletteStorage::Dense(cube),
                palette,
                counts,
            }));
        }

        // Indices as they come; packed once the palette is known.
        let mut indices = [[[0u8; DIM]; DIM]; DIM];
        indices[diff_y][diff_z][diff_x] = 1;
        let mut dense_cube: Option<Box<[[[V; DIM]; DIM]; DIM]>> = None;
        let mut last_val = second;
        let mut last_idx = 1usize;

        for y in diff_y..DIM {
            let z_start = if y == diff_y { diff_z } else { 0 };
            for z in z_start..DIM {
                let x_start = if y == diff_y && z == diff_z {
                    diff_x + 1
                } else {
                    0
                };
                for x in x_start..DIM {
                    let value = value_at(x, y, z);
                    let index = if value == last_val {
                        counts[last_idx] += 1;
                        last_idx
                    } else if value == first {
                        counts[0] += 1;
                        last_val = first;
                        last_idx = 0;
                        0
                    } else if let Some(idx) = palette.iter().position(|&e| e == value) {
                        counts[idx] += 1;
                        last_val = value;
                        last_idx = idx;
                        idx
                    } else {
                        palette.push(value);
                        counts.push(1);
                        let idx = palette.len() - 1;
                        last_val = value;
                        last_idx = idx;
                        if idx == 256 {
                            let mut cube = Box::new([[[first; DIM]; DIM]; DIM]);
                            for cy in 0..=y {
                                let cz_end = if cy == y { z + 1 } else { DIM };
                                for cz in 0..cz_end {
                                    let cx_end = if cy == y && cz == z { x } else { DIM };
                                    for cx in 0..cx_end {
                                        cube[cy][cz][cx] = palette[indices[cy][cz][cx] as usize];
                                    }
                                }
                            }
                            dense_cube = Some(cube);
                        }
                        idx
                    };

                    if let Some(cube) = &mut dense_cube {
                        cube[y][z][x] = value;
                    } else {
                        indices[y][z][x] = index as u8;
                    }
                }
            }
        }

        let storage = dense_cube.map_or_else(
            || {
                PaletteStorage::Packed(PackedIndices::from_indices(
                    indices.as_flattened().as_flattened(),
                    PackedIndices::bits_for(palette.len()),
                ))
            },
            PaletteStorage::Dense,
        );
        Self::Heterogeneous(Box::new(HeterogeneousPaletteData {
            storage,
            palette,
            counts,
        }))
    }

    fn bits_per_entry(&self) -> u8 {
        match self {
            Self::Homogeneous(_) => 0,
            Self::Heterogeneous(data) => encompassing_bits(data.counts.len()),
        }
    }

    pub fn to_palette_and_packed_data(&self, bits_per_entry: u8) -> (Box<[V]>, Box<[i64]>) {
        match self {
            Self::Homogeneous(registry_id) => (Box::new([*registry_id]), Box::new([])),
            Self::Heterogeneous(data) => {
                debug_assert!(bits_per_entry >= encompassing_bits(data.counts.len()));
                debug_assert!(bits_per_entry <= 15);

                // Don't use HashMap's here, because its slow
                let blocks_per_i64 = 64 / bits_per_entry;

                let packed_indices: Box<[i64]> = match &data.storage {
                    PaletteStorage::Dense(cube) => cube
                        .as_flattened()
                        .as_flattened()
                        .chunks(blocks_per_i64 as usize)
                        .map(|chunk| {
                            chunk.iter().enumerate().fold(0, |acc, (index, key)| {
                                let key_index =
                                    data.palette.iter().position(|&x| x == *key).unwrap_or(0);
                                debug_assert!((1 << bits_per_entry) > key_index);

                                let packed_offset_index =
                                    (key_index as u64) << (bits_per_entry as u64 * index as u64);
                                acc | packed_offset_index as i64
                            })
                        })
                        .collect(),
                    // The same layout at the same width: the words as they are.
                    PaletteStorage::Packed(packed) if packed.bits == bits_per_entry => {
                        packed.words.iter().map(|&word| word as i64).collect()
                    }
                    PaletteStorage::Packed(packed) => {
                        let mut keys = packed.iter(Self::VOLUME);
                        (0..Self::VOLUME.div_ceil(usize::from(blocks_per_i64)))
                            .map(|_| {
                                keys.by_ref()
                                    .take(usize::from(blocks_per_i64))
                                    .enumerate()
                                    .fold(0, |acc, (index, key_index)| {
                                        debug_assert!((1 << bits_per_entry) > key_index);
                                        acc | ((key_index as u64)
                                            << (u64::from(bits_per_entry) * index as u64))
                                            as i64
                                    })
                            })
                            .collect()
                    }
                };

                (data.palette.clone().into_boxed_slice(), packed_indices)
            }
        }
    }

    #[must_use]
    pub fn from_palette_and_packed_data(
        palette: &[V],
        packed_data: &[i64],
        minimum_bits_per_entry: u8,
    ) -> Self {
        if palette.is_empty() {
            warn!("No palette data! Defaulting...");
            return Self::Homogeneous(V::default());
        }

        if palette.len() == 1 {
            return Self::Homogeneous(palette[0]);
        }

        let bits_per_key = encompassing_bits(palette.len()).max(minimum_bits_per_entry);
        let keys = PackedKeys::new(packed_data, bits_per_key);

        // Optimized path for indexed storage if palette is small enough
        if palette.len() <= 256 && std::mem::size_of::<V>() > 1 {
            let mut indices = [[[0u8; DIM]; DIM]; DIM];
            let mut counts = vec![0u16; palette.len()];
            let mut out_of_bounds = 0;

            keys.unpack_into(
                indices.as_flattened_mut().as_flattened_mut(),
                |index_out, idx| {
                    if idx < palette.len() {
                        *index_out = idx as u8;
                        counts[idx] += 1;
                    } else {
                        out_of_bounds += 1;
                        counts[0] += 1;
                    }
                },
            );
            if out_of_bounds > 0 {
                warn!("{out_of_bounds} lookup indices out of bounds! Defaulting...");
            }

            return Self::Heterogeneous(Box::new(HeterogeneousPaletteData {
                storage: PaletteStorage::Packed(PackedIndices::from_indices(
                    indices.as_flattened().as_flattened(),
                    PackedIndices::bits_for(palette.len()),
                )),
                palette: palette.to_vec(),
                counts,
            }));
        }

        // Each key counts toward the first palette entry with its value, as a lookup by value
        // would; an out-of-bounds key reads as the default value.
        let mut first_index = HashMap::with_capacity(palette.len());
        let first_of: Vec<usize> = palette
            .iter()
            .enumerate()
            .map(|(index, value)| *first_index.entry(*value).or_insert(index))
            .collect();
        let default_index = first_index.get(&V::default()).copied();
        let mut counts = vec![0; palette.len()];
        let (mut out_of_bounds, mut uncounted) = (0, 0);

        let mut cube = Box::new([[[V::default(); DIM]; DIM]; DIM]);
        keys.unpack_into(
            cube.as_flattened_mut().as_flattened_mut(),
            |value_out, idx| {
                let counted = palette.get(idx).map_or_else(
                    || {
                        out_of_bounds += 1;
                        default_index
                    },
                    |value| {
                        *value_out = *value;
                        Some(first_of[idx])
                    },
                );
                counted.map_or_else(|| uncounted += 1, |index| counts[index] += 1);
            },
        );
        if out_of_bounds > 0 {
            warn!("{out_of_bounds} lookup indices out of bounds! Defaulting...");
        }
        if uncounted > 0 {
            warn!("{uncounted} decompressed values not found in palette!");
        }

        Self::Heterogeneous(Box::new(HeterogeneousPaletteData {
            storage: PaletteStorage::Dense(cube),
            palette: palette.to_vec(),
            counts,
        }))
    }

    pub fn get(&self, x: usize, y: usize, z: usize) -> V {
        match self {
            Self::Homogeneous(value) => *value,
            Self::Heterogeneous(data) => data.get(x, y, z),
        }
    }

    pub fn set(&mut self, x: usize, y: usize, z: usize, value: V) -> V {
        debug_assert!(x < Self::SIZE);
        debug_assert!(y < Self::SIZE);
        debug_assert!(z < Self::SIZE);

        match self {
            Self::Homogeneous(original) => {
                let original = *original;
                if value != original {
                    let mut cube = Box::new([[[original; DIM]; DIM]; DIM]);
                    cube[y][z][x] = value;
                    *self = Self::from_cube(cube);
                }
                original
            }
            Self::Heterogeneous(data) => {
                let original = data.set(x, y, z, value);
                if data.counts.len() == 1 {
                    *self = Self::Homogeneous(data.palette[0]);
                }
                original
            }
        }
    }

    /// Returns whether any stored value matches the predicate.
    #[must_use]
    pub fn contains_matching(&self, mut predicate: impl FnMut(V) -> bool) -> bool {
        match self {
            Self::Homogeneous(value) => predicate(*value),
            Self::Heterogeneous(data) => data
                .palette
                .iter()
                .zip(&data.counts)
                .any(|(&value, &count)| count > 0 && predicate(value)),
        }
    }

    pub fn iter(&self) -> Box<dyn Iterator<Item = V> + '_> {
        match self {
            Self::Homogeneous(registry_id) => {
                Box::new(std::iter::repeat_n(*registry_id, Self::VOLUME))
            }
            Self::Heterogeneous(data) => match &data.storage {
                PaletteStorage::Dense(cube) => {
                    Box::new(cube.as_flattened().as_flattened().iter().copied())
                }
                PaletteStorage::Packed(packed) => {
                    Box::new(packed.iter(Self::VOLUME).map(|index| data.palette[index]))
                }
            },
        }
    }

    pub fn is_empty(&self) -> bool {
        match self {
            Self::Homogeneous(value) => *value == V::default(),
            Self::Heterogeneous(_) => false,
        }
    }
}

impl<'a, V: Hash + Eq + Copy + Default, const DIM: usize> IntoIterator
    for &'a PalettedContainer<V, DIM>
{
    type Item = V;
    type IntoIter = Box<dyn Iterator<Item = Self::Item> + 'a>;

    fn into_iter(self) -> Self::IntoIter {
        match self {
            PalettedContainer::Homogeneous(registry_id) => Box::new(std::iter::repeat_n(
                *registry_id,
                PalettedContainer::<V, DIM>::VOLUME,
            )),
            PalettedContainer::Heterogeneous(data) => match &data.storage {
                PaletteStorage::Dense(cube) => {
                    Box::new(cube.as_flattened().as_flattened().iter().copied())
                }
                PaletteStorage::Packed(packed) => Box::new(
                    packed
                        .iter(PalettedContainer::<V, DIM>::VOLUME)
                        .map(|index| data.palette[index]),
                ),
            },
        }
    }
}

impl<V: Default + Hash + Eq + Copy, const DIM: usize> Default for PalettedContainer<V, DIM> {
    fn default() -> Self {
        Self::Homogeneous(V::default())
    }
}

impl BiomePalette {
    #[must_use]
    pub fn convert_network(&self) -> NetworkSerialization<u8> {
        match self {
            Self::Homogeneous(registry_id) => NetworkSerialization {
                bits_per_entry: 0,
                palette: NetworkPalette::Single(*registry_id),
                packed_data: Box::new([]),
            },
            Self::Heterogeneous(data) => {
                let raw_bits_per_entry = encompassing_bits(data.counts.len());
                if raw_bits_per_entry > BIOME_NETWORK_MAX_MAP_BITS {
                    let bits_per_entry = crate::biome::custom::direct_bits();
                    let values_per_i64 = 64 / bits_per_entry;
                    let mut packed_data =
                        Vec::with_capacity(Self::VOLUME.div_ceil(values_per_i64 as usize));
                    let mut current_idx = 0;
                    while current_idx < Self::VOLUME {
                        let mut acc = 0u64;
                        for i in 0..values_per_i64 as usize {
                            if current_idx + i < Self::VOLUME {
                                let y = (current_idx + i) / (Self::SIZE * Self::SIZE);
                                let z = ((current_idx + i) / Self::SIZE) % Self::SIZE;
                                let x = (current_idx + i) % Self::SIZE;
                                let value = data.get(x, y, z);
                                debug_assert!((1u16 << bits_per_entry) > u16::from(value));
                                acc |= (value as u64) << (bits_per_entry as u64 * i as u64);
                            }
                        }
                        packed_data.push(acc as i64);
                        current_idx += values_per_i64 as usize;
                    }

                    NetworkSerialization {
                        bits_per_entry,
                        palette: NetworkPalette::Direct,
                        packed_data: packed_data.into_boxed_slice(),
                    }
                } else {
                    let bits_per_entry = raw_bits_per_entry.max(BIOME_NETWORK_MIN_MAP_BITS);
                    let (palette, packed) = self.to_palette_and_packed_data(bits_per_entry);

                    NetworkSerialization {
                        bits_per_entry,
                        palette: NetworkPalette::Indirect(palette),
                        packed_data: packed,
                    }
                }
            }
        }
    }

    #[must_use]
    pub fn convert_be_network(&self) -> BeNetworkSerialization<u8> {
        match self {
            Self::Homogeneous(registry_id) => BeNetworkSerialization {
                bits_per_entry: 0,
                palette: NetworkPalette::Single(
                    pumpkin_data::biome::Biome::from_id(*registry_id)
                        .map_or(1, |b| b.be_network_id),
                ),
                packed_data: Box::new([]),
            },
            Self::Heterogeneous(data) => {
                let bits_per_entry = bedrock_palette_bits(data.palette.len());

                let key_to_index_map: HashMap<_, usize> = data
                    .palette
                    .iter()
                    .enumerate()
                    .map(|(index, key)| (*key, index))
                    .collect();

                let biomes_per_word = 32 / bits_per_entry;
                let volume: usize = 4096;
                let expected_word_count = volume.div_ceil(biomes_per_word as usize);
                let mut packed_data = Vec::with_capacity(expected_word_count);

                let mut current_word: u32 = 0;
                let mut current_index_in_word = 0;

                for x in 0..16 {
                    for y in 0..16 {
                        for z in 0..16 {
                            let key = self.get(x / 4, z / 4, y / 4);
                            let key_index = key_to_index_map.get(&key).unwrap_or(&0);
                            debug_assert!((1 << bits_per_entry) > *key_index);

                            current_word |= (*key_index as u32)
                                << (bits_per_entry as u32 * current_index_in_word);
                            current_index_in_word += 1;

                            if current_index_in_word == biomes_per_word as u32 {
                                packed_data.push(current_word);
                                current_word = 0;
                                current_index_in_word = 0;
                            }
                        }
                    }
                }

                // Push any remaining bits if the volume isn't a multiple of biomes_per_word
                if current_index_in_word > 0 {
                    packed_data.push(current_word);
                }

                BeNetworkSerialization {
                    bits_per_entry,
                    palette: NetworkPalette::Indirect(
                        data.palette
                            .iter()
                            .map(|&id| {
                                pumpkin_data::biome::Biome::from_id(id)
                                    .map_or(1, |b| b.be_network_id)
                            })
                            .collect::<Vec<_>>()
                            .into_boxed_slice(),
                    ),
                    packed_data: packed_data.into_boxed_slice(),
                }
            }
        }
    }

    #[must_use]
    pub fn from_disk_nbt(nbt: ChunkSectionBiomes) -> Self {
        let palette = nbt.palette;

        Self::from_palette_and_packed_data(
            &palette,
            nbt.data.as_ref().unwrap_or(&Box::default()),
            BIOME_DISK_MIN_BITS,
        )
    }

    #[must_use]
    pub fn to_disk_nbt(&self) -> ChunkSectionBiomes {
        #[expect(clippy::unnecessary_min_or_max)]
        let bits_per_entry = self.bits_per_entry().max(BIOME_DISK_MIN_BITS);
        let (palette, packed_data) = self.to_palette_and_packed_data(bits_per_entry);
        ChunkSectionBiomes {
            data: if packed_data.is_empty() {
                None
            } else {
                Some(packed_data)
            },
            palette,
        }
    }
}

impl BlockPalette {
    /// Builds Bedrock's secondary water storage for blocks whose Java state also contains water.
    ///
    /// Bedrock expects mixed secondary storages to use a one-bit, air-first palette. The first
    /// entry is the default for every position not occupied by water.
    #[must_use]
    pub fn convert_be_water_network(&self) -> Option<BeNetworkSerialization<u32>> {
        let air = pumpkin_data::Block::AIR.default_state.id;
        let water = pumpkin_data::Block::WATER.default_state.id;
        match self {
            Self::Homogeneous(id) => {
                (bedrock_water_state(*id) != air).then_some(BeNetworkSerialization {
                    bits_per_entry: 0,
                    palette: NetworkPalette::Single(BlockState::to_be_network_id(water)),
                    packed_data: Box::new([]),
                })
            }
            Self::Heterogeneous(data) => {
                let water_states = data
                    .palette
                    .iter()
                    .map(|&id| bedrock_water_state(id) != air)
                    .collect::<Vec<_>>();
                if !water_states.iter().any(|&waterlogged| waterlogged) {
                    return None;
                }

                let key_to_index = data
                    .palette
                    .iter()
                    .enumerate()
                    .map(|(index, &id)| (id, index))
                    .collect::<HashMap<_, _>>();
                let mut packed_data = vec![0u32; Self::VOLUME / u32::BITS as usize];
                let mut output_index = 0;
                for x in 0..Self::SIZE {
                    for y in 0..Self::SIZE {
                        for z in 0..Self::SIZE {
                            let palette_index = key_to_index[&data.get(x, z, y)];
                            if water_states[palette_index] {
                                packed_data[output_index / u32::BITS as usize] |=
                                    1 << (output_index % u32::BITS as usize);
                            }
                            output_index += 1;
                        }
                    }
                }

                Some(BeNetworkSerialization {
                    bits_per_entry: 1,
                    palette: NetworkPalette::Indirect(Box::new([
                        BlockState::to_be_network_id(air),
                        BlockState::to_be_network_id(water),
                    ])),
                    packed_data: packed_data.into_boxed_slice(),
                })
            }
        }
    }

    #[must_use]
    pub fn convert_network(&self) -> NetworkSerialization<u16> {
        match self {
            Self::Homogeneous(registry_id) => NetworkSerialization {
                bits_per_entry: 0,
                palette: NetworkPalette::Single(registry_id.as_u16()),
                packed_data: Box::new([]),
            },
            Self::Heterogeneous(data) => {
                let raw_bits_per_entry = encompassing_bits(data.counts.len());
                if raw_bits_per_entry > BLOCK_NETWORK_MAX_MAP_BITS {
                    let bits_per_entry = BLOCK_NETWORK_MAX_BITS;
                    let values_per_i64 = 64 / bits_per_entry;
                    let mut packed_data =
                        Vec::with_capacity(Self::VOLUME.div_ceil(values_per_i64 as usize));
                    let mut current_idx = 0;
                    while current_idx < Self::VOLUME {
                        let mut acc = 0u64;
                        for i in 0..values_per_i64 as usize {
                            if current_idx + i < Self::VOLUME {
                                let y = (current_idx + i) / (Self::SIZE * Self::SIZE);
                                let z = ((current_idx + i) / Self::SIZE) % Self::SIZE;
                                let x = (current_idx + i) % Self::SIZE;
                                let value = data.get(x, y, z).as_u16();
                                debug_assert!((1u32 << bits_per_entry) > u32::from(value));
                                acc |= (value as u64) << (bits_per_entry as u64 * i as u64);
                            }
                        }
                        packed_data.push(acc as i64);
                        current_idx += values_per_i64 as usize;
                    }

                    NetworkSerialization {
                        bits_per_entry,
                        palette: NetworkPalette::Direct,
                        packed_data: packed_data.into_boxed_slice(),
                    }
                } else {
                    let bits_per_entry = raw_bits_per_entry.max(BLOCK_NETWORK_MIN_MAP_BITS);
                    let (palette, packed) = self.to_palette_and_packed_data(bits_per_entry);

                    NetworkSerialization {
                        bits_per_entry,
                        palette: NetworkPalette::Indirect(
                            palette.iter().map(|v| v.as_u16()).collect(),
                        ),
                        packed_data: packed,
                    }
                }
            }
        }
    }

    #[must_use]
    pub fn convert_be_network(&self) -> BeNetworkSerialization<u32> {
        match self {
            Self::Homogeneous(registry_id) => BeNetworkSerialization {
                bits_per_entry: 0,
                palette: NetworkPalette::Single(BlockState::to_be_network_id(*registry_id)),
                packed_data: Box::new([]),
            },
            Self::Heterogeneous(data) => {
                let bits_per_entry = bedrock_palette_bits(data.palette.len());

                let key_to_index_map: HashMap<_, usize> = data
                    .palette
                    .iter()
                    .enumerate()
                    .map(|(index, key)| (*key, index))
                    .collect();

                let blocks_per_word = 32 / bits_per_entry;
                let expected_word_count = Self::VOLUME.div_ceil(blocks_per_word as usize);
                let mut packed_data = Vec::with_capacity(expected_word_count);

                let mut current_word: u32 = 0;
                let mut current_index_in_word = 0;

                for x in 0..16 {
                    for y in 0..16 {
                        for z in 0..16 {
                            // Java has it in y, z, x order, so we need to convert it back to x, y, z
                            // Please test your code on bedrock before merging
                            let key = data.get(x, z, y);
                            let key_index = key_to_index_map.get(&key).unwrap_or(&0);
                            debug_assert!((1 << bits_per_entry) > *key_index);

                            current_word |= (*key_index as u32)
                                << (bits_per_entry as u32 * current_index_in_word);
                            current_index_in_word += 1;

                            if current_index_in_word == blocks_per_word as u32 {
                                packed_data.push(current_word);
                                current_word = 0;
                                current_index_in_word = 0;
                            }
                        }
                    }
                }

                // Push any remaining bits if the volume isn't a multiple of blocks_per_word
                if current_index_in_word > 0 {
                    packed_data.push(current_word);
                }

                BeNetworkSerialization {
                    bits_per_entry,
                    palette: NetworkPalette::Indirect(
                        data.palette
                            .iter()
                            .map(|&id| BlockState::to_be_network_id(id))
                            .collect(),
                    ),
                    packed_data: packed_data.into_boxed_slice(),
                }
            }
        }
    }

    /// Highest block light any state in the section emits; zero means none at all. Reads the
    /// palette, not the 4096 blocks.
    #[must_use]
    pub fn max_luminance(&self) -> u8 {
        match self {
            Self::Homogeneous(id) => BlockState::from_id(*id).luminance,
            Self::Heterogeneous(data) => data
                .palette
                .iter()
                .map(|&id| BlockState::from_id(id).luminance)
                .max()
                .unwrap_or(0),
        }
    }

    /// Check if the entire chunk is filled with only air
    #[must_use]
    pub fn has_only_air(&self) -> bool {
        match self {
            Self::Homogeneous(id) => is_air(*id),
            Self::Heterogeneous(data) => data.palette.iter().all(|&id| is_air(id)),
        }
    }

    #[must_use]
    pub fn random_ticking_counts(&self) -> (u16, u16) {
        match self {
            Self::Homogeneous(registry_id) => {
                let block_count = if has_random_ticks(*registry_id) {
                    Self::VOLUME as u16
                } else {
                    0
                };
                let fluid_count = if has_random_ticking_fluid(*registry_id) {
                    Self::VOLUME as u16
                } else {
                    0
                };
                (block_count, fluid_count)
            }
            Self::Heterogeneous(data) => data.palette.iter().zip(data.counts.iter()).fold(
                (0, 0),
                |(block_count, fluid_count), (registry_id, count)| {
                    let block_count = if has_random_ticks(*registry_id) {
                        block_count.saturating_add(*count)
                    } else {
                        block_count
                    };
                    let fluid_count = if has_random_ticking_fluid(*registry_id) {
                        fluid_count.saturating_add(*count)
                    } else {
                        fluid_count
                    };
                    (block_count, fluid_count)
                },
            ),
        }
    }

    #[must_use]
    pub fn non_air_block_count(&self) -> u16 {
        match self {
            Self::Homogeneous(registry_id) => {
                if is_air(*registry_id) {
                    0
                } else {
                    Self::VOLUME as u16
                }
            }
            Self::Heterogeneous(data) => data
                .palette
                .iter()
                .zip(data.counts.iter())
                .filter_map(|(registry_id, count)| (!is_air(*registry_id)).then_some(*count))
                .sum(),
        }
    }

    #[must_use]
    pub fn liquid_block_count(&self) -> u16 {
        match self {
            Self::Homogeneous(registry_id) => {
                if is_liquid(*registry_id) {
                    Self::VOLUME as u16
                } else {
                    0
                }
            }
            Self::Heterogeneous(data) => data
                .palette
                .iter()
                .zip(data.counts.iter())
                .filter_map(|(registry_id, count)| is_liquid(*registry_id).then_some(*count))
                .sum(),
        }
    }

    #[must_use]
    pub fn from_disk_nbt(nbt: ChunkSectionBlockStates) -> Self {
        let palette = nbt.palette;

        Self::from_palette_and_packed_data(
            &palette,
            nbt.data.as_ref().unwrap_or(&Box::default()),
            BLOCK_DISK_MIN_BITS,
        )
    }

    #[must_use]
    pub fn to_disk_nbt(&self) -> ChunkSectionBlockStates {
        let bits_per_entry = self.bits_per_entry().max(BLOCK_DISK_MIN_BITS);
        let (palette, packed_data) = self.to_palette_and_packed_data(bits_per_entry);
        ChunkSectionBlockStates {
            data: if packed_data.is_empty() {
                None
            } else {
                Some(packed_data)
            },
            palette,
        }
    }

    #[cfg(test)]
    pub(crate) fn write_pump_binary(&self, out: &mut Vec<u8>) {
        use bytes::BufMut;

        match self {
            Self::Homogeneous(id) => {
                out.put_u8(0);
                out.put_u16(id.as_u16());
            }
            Self::Heterogeneous(data) => match &data.storage {
                PaletteStorage::Packed(packed) => {
                    out.put_u8(1);
                    out.put_u16(data.palette.len() as u16);
                    for (&id, &count) in data.palette.iter().zip(&data.counts) {
                        out.put_u16(id.as_u16());
                        out.put_u16(count);
                    }
                    // One byte an index on disk, whatever the width in memory.
                    out.extend(packed.iter(Self::VOLUME).map(|index| index as u8));
                }
                PaletteStorage::Dense(cube) => {
                    out.put_u8(2);
                    for &id in cube.as_flattened().as_flattened() {
                        out.put_u16(id.as_u16());
                    }
                }
            },
        }
    }

    pub(crate) fn collect_pump_v4_states(
        &self,
        table: &mut Vec<BlockStateId>,
        index_map: &mut FxHashMap<BlockStateId, u16>,
    ) {
        let mut insert = |id: BlockStateId| {
            if !index_map.contains_key(&id)
                && let Ok(idx) = u16::try_from(table.len())
            {
                index_map.insert(id, idx);
                table.push(id);
            }
        };
        match self {
            Self::Homogeneous(id) => insert(*id),
            Self::Heterogeneous(data) => match &data.storage {
                PaletteStorage::Packed(_) => {
                    for &id in &data.palette {
                        insert(id);
                    }
                }
                PaletteStorage::Dense(cube) => {
                    for &id in cube.as_flattened().as_flattened() {
                        insert(id);
                    }
                }
            },
        }
    }

    pub(crate) fn write_pump_binary_v4(
        &self,
        out: &mut Vec<u8>,
        index_map: &FxHashMap<BlockStateId, u16>,
    ) {
        use bytes::BufMut;

        let idx_of = |id: BlockStateId| index_map.get(&id).copied().unwrap_or(0);
        match self {
            Self::Homogeneous(id) => {
                out.put_u8(0);
                out.put_u16(idx_of(*id));
            }
            Self::Heterogeneous(data) => match &data.storage {
                PaletteStorage::Packed(packed) => {
                    out.put_u8(1);
                    out.put_u16(data.palette.len() as u16);
                    for &id in &data.palette {
                        out.put_u16(idx_of(id));
                    }
                    // One byte an index on disk, whatever the width in memory.
                    out.extend(packed.iter(Self::VOLUME).map(|index| index as u8));
                }
                PaletteStorage::Dense(cube) => {
                    out.put_u8(2);
                    for &id in cube.as_flattened().as_flattened() {
                        out.put_u16(idx_of(id));
                    }
                }
            },
        }
    }

    pub(crate) fn read_pump_binary_v4(
        buf: &mut &[u8],
        table: &[BlockStateId],
    ) -> Result<Self, super::ChunkParsingError> {
        use bytes::Buf;

        let resolve = |idx: u16| -> Result<BlockStateId, super::ChunkParsingError> {
            table.get(idx as usize).copied().ok_or_else(|| {
                super::ChunkParsingError::ErrorDeserializingChunk(format!(
                    "Block state table index {idx} out of bounds (len {})",
                    table.len()
                ))
            })
        };

        if !buf.has_remaining() {
            return Err(super::ChunkParsingError::ErrorDeserializingChunk(
                "Unexpected EOF reading block palette mode".into(),
            ));
        }
        match buf.get_u8() {
            0 => {
                if buf.remaining() < 2 {
                    return Err(super::ChunkParsingError::ErrorDeserializingChunk(
                        "Unexpected EOF reading homogeneous block palette".into(),
                    ));
                }
                Ok(Self::Homogeneous(resolve(buf.get_u16())?))
            }
            1 => {
                if buf.remaining() < 2 {
                    return Err(super::ChunkParsingError::ErrorDeserializingChunk(
                        "Unexpected EOF reading indexed block palette length".into(),
                    ));
                }
                let palette_len = buf.get_u16() as usize;
                if !(1..=256).contains(&palette_len)
                    || buf.remaining() < palette_len * 2 + Self::VOLUME
                {
                    return Err(super::ChunkParsingError::ErrorDeserializingChunk(
                        "Invalid indexed block palette length".into(),
                    ));
                }
                let mut palette = Vec::with_capacity(palette_len);
                for _ in 0..palette_len {
                    palette.push(resolve(buf.get_u16())?);
                }
                let indices = &buf[..Self::VOLUME];
                if let Some(&index) = indices.iter().find(|&&i| usize::from(i) >= palette_len) {
                    return Err(super::ChunkParsingError::ErrorDeserializingChunk(format!(
                        "Block palette index {index} out of bounds (len {palette_len})"
                    )));
                }
                let read = Self::from_saved_indices(&palette, indices);
                buf.advance(Self::VOLUME);
                Ok(read)
            }
            2 => {
                if buf.remaining() < Self::VOLUME * 2 {
                    return Err(super::ChunkParsingError::ErrorDeserializingChunk(
                        "Unexpected EOF reading dense block palette".into(),
                    ));
                }
                let mut cube =
                    Box::new([[[BlockStateId::AIR; Self::SIZE]; Self::SIZE]; Self::SIZE]);
                for slot in cube.as_flattened_mut().as_flattened_mut() {
                    *slot = resolve(buf.get_u16())?;
                }
                Ok(Self::from_cube(cube))
            }
            mode => Err(super::ChunkParsingError::ErrorDeserializingChunk(format!(
                "Unknown block palette mode {mode}"
            ))),
        }
    }

    /// A section from its saved palette and one index per block; an index past the palette
    /// reads as the first entry. Two saved states can read as one (a missing mod's turn to
    /// air), so equal entries are merged: each state keeps one palette entry.
    fn from_saved_indices(saved: &[BlockStateId], indices: &[u8]) -> Self {
        let mut palette = Vec::with_capacity(saved.len());
        let merged: Vec<u8> = saved
            .iter()
            .map(|state| {
                let at = palette.iter().position(|p| p == state);
                at.unwrap_or_else(|| {
                    palette.push(*state);
                    palette.len() - 1
                }) as u8
            })
            .collect();
        if let [state] = palette[..] {
            return Self::Homogeneous(state);
        }
        let mut counts = vec![0; palette.len()];
        let indices: Vec<u8> = indices
            .iter()
            .map(|&index| {
                let index = merged.get(usize::from(index)).copied().unwrap_or(0);
                counts[usize::from(index)] += 1;
                index
            })
            .collect();
        Self::Heterogeneous(Box::new(HeterogeneousPaletteData {
            storage: PaletteStorage::Packed(PackedIndices::from_indices(
                &indices,
                PackedIndices::bits_for(palette.len()),
            )),
            palette,
            counts,
        }))
    }

    pub(crate) fn read_pump_binary(
        buf: &mut &[u8],
        state: impl Fn(u16) -> BlockStateId,
    ) -> Result<Self, super::ChunkParsingError> {
        use bytes::Buf;

        if !buf.has_remaining() {
            return Err(super::ChunkParsingError::ErrorDeserializingChunk(
                "Unexpected EOF reading block palette mode".into(),
            ));
        }
        match buf.get_u8() {
            0 => {
                if buf.remaining() < 2 {
                    return Err(super::ChunkParsingError::ErrorDeserializingChunk(
                        "Unexpected EOF reading homogeneous block palette".into(),
                    ));
                }
                Ok(Self::Homogeneous(state(buf.get_u16())))
            }
            1 => {
                if buf.remaining() < 2 {
                    return Err(super::ChunkParsingError::ErrorDeserializingChunk(
                        "Unexpected EOF reading indexed block palette length".into(),
                    ));
                }
                let palette_len = buf.get_u16() as usize;
                if !(1..=256).contains(&palette_len)
                    || buf.remaining() < palette_len * 4 + Self::VOLUME
                {
                    return Err(super::ChunkParsingError::ErrorDeserializingChunk(
                        "Invalid indexed block palette length".into(),
                    ));
                }
                let mut palette = Vec::with_capacity(palette_len);
                for _ in 0..palette_len {
                    palette.push(state(buf.get_u16()));
                    buf.advance(2);
                }
                let read = Self::from_saved_indices(&palette, &buf[..Self::VOLUME]);
                buf.advance(Self::VOLUME);
                Ok(read)
            }
            2 => {
                if buf.remaining() < Self::VOLUME * 2 {
                    return Err(super::ChunkParsingError::ErrorDeserializingChunk(
                        "Unexpected EOF reading dense block palette".into(),
                    ));
                }
                let mut cube =
                    Box::new([[[BlockStateId::AIR; Self::SIZE]; Self::SIZE]; Self::SIZE]);
                for slot in cube.as_flattened_mut().as_flattened_mut() {
                    *slot = state(buf.get_u16());
                }
                Ok(Self::from_cube(cube))
            }
            mode => Err(super::ChunkParsingError::ErrorDeserializingChunk(format!(
                "Unknown block palette mode {mode}"
            ))),
        }
    }
}

impl BiomePalette {
    #[cfg(test)]
    pub(crate) fn write_pump_binary(&self, out: &mut Vec<u8>) {
        use bytes::BufMut;

        match self {
            Self::Homogeneous(id) => {
                out.put_u8(0);
                out.put_u8(*id);
            }
            Self::Heterogeneous(data) => {
                out.put_u8(1);
                out.put_u8(data.palette.len() as u8);
                for (&id, &count) in data.palette.iter().zip(&data.counts) {
                    out.put_u8(id);
                    out.put_u16(count);
                }
                match &data.storage {
                    PaletteStorage::Dense(cube) => {
                        out.extend_from_slice(cube.as_flattened().as_flattened());
                    }
                    PaletteStorage::Packed(packed) => {
                        for index in packed.iter(Self::VOLUME) {
                            out.put_u8(data.palette.get(index).copied().unwrap_or(0));
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn collect_pump_v4_biomes(
        &self,
        table: &mut Vec<u8>,
        index_map: &mut FxHashMap<u8, u16>,
    ) {
        let mut insert = |id: u8| {
            if !index_map.contains_key(&id)
                && let Ok(idx) = u16::try_from(table.len())
            {
                index_map.insert(id, idx);
                table.push(id);
            }
        };
        match self {
            Self::Homogeneous(id) => insert(*id),
            Self::Heterogeneous(data) => {
                for &id in &data.palette {
                    insert(id);
                }
                if let PaletteStorage::Dense(cube) = &data.storage {
                    for &id in cube.as_flattened().as_flattened() {
                        insert(id);
                    }
                }
            }
        }
    }

    pub(crate) fn write_pump_binary_v4(&self, out: &mut Vec<u8>, index_map: &FxHashMap<u8, u16>) {
        use bytes::BufMut;

        let idx_of = |id: u8| index_map.get(&id).copied().unwrap_or(0);
        match self {
            Self::Homogeneous(id) => {
                out.put_u8(0);
                out.put_u16(idx_of(*id));
            }
            Self::Heterogeneous(data) => {
                out.put_u8(1);
                out.put_u8(data.palette.len() as u8);
                for &id in &data.palette {
                    out.put_u16(idx_of(id));
                }
                match &data.storage {
                    PaletteStorage::Packed(packed) => {
                        out.extend(packed.iter(Self::VOLUME).map(|index| index as u8));
                    }
                    PaletteStorage::Dense(cube) => {
                        for &id in cube.as_flattened().as_flattened() {
                            let local_idx =
                                data.palette.iter().position(|&p| p == id).unwrap_or(0) as u8;
                            out.put_u8(local_idx);
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn read_pump_binary_v4(
        buf: &mut &[u8],
        table: &[u8],
    ) -> Result<Self, super::ChunkParsingError> {
        use bytes::Buf;

        let resolve = |idx: u16| -> Result<u8, super::ChunkParsingError> {
            table.get(idx as usize).copied().ok_or_else(|| {
                super::ChunkParsingError::ErrorDeserializingChunk(format!(
                    "Biome table index {idx} out of bounds (len {})",
                    table.len()
                ))
            })
        };

        if !buf.has_remaining() {
            return Err(super::ChunkParsingError::ErrorDeserializingChunk(
                "Unexpected EOF reading biome palette mode".into(),
            ));
        }
        match buf.get_u8() {
            0 => {
                if buf.remaining() < 2 {
                    return Err(super::ChunkParsingError::ErrorDeserializingChunk(
                        "Unexpected EOF reading homogeneous biome palette".into(),
                    ));
                }
                Ok(Self::Homogeneous(resolve(buf.get_u16())?))
            }
            1 => {
                if !buf.has_remaining() {
                    return Err(super::ChunkParsingError::ErrorDeserializingChunk(
                        "Unexpected EOF reading indexed biome palette length".into(),
                    ));
                }
                let palette_len = buf.get_u8() as usize;
                if !(1..=Self::VOLUME).contains(&palette_len)
                    || buf.remaining() < palette_len * 2 + Self::VOLUME
                {
                    return Err(super::ChunkParsingError::ErrorDeserializingChunk(
                        "Invalid indexed biome palette length".into(),
                    ));
                }
                let mut palette = Vec::with_capacity(palette_len);
                for _ in 0..palette_len {
                    palette.push(resolve(buf.get_u16())?);
                }
                let raw_indices = &buf[..Self::VOLUME];
                buf.advance(Self::VOLUME);
                if palette_len == 1 {
                    return Ok(Self::Homogeneous(palette[0]));
                }
                let mut cube = Box::new([[[0u8; Self::SIZE]; Self::SIZE]; Self::SIZE]);
                let mut counts = vec![0u16; palette_len];
                for (slot, &idx) in cube
                    .as_flattened_mut()
                    .as_flattened_mut()
                    .iter_mut()
                    .zip(raw_indices)
                {
                    let Some(&biome_id) = palette.get(idx as usize) else {
                        return Err(super::ChunkParsingError::ErrorDeserializingChunk(format!(
                            "Biome palette index {idx} out of bounds (len {palette_len})"
                        )));
                    };
                    *slot = biome_id;
                    counts[idx as usize] += 1;
                }
                Ok(Self::Heterogeneous(Box::new(HeterogeneousPaletteData {
                    storage: PaletteStorage::Dense(cube),
                    palette,
                    counts,
                })))
            }
            mode => Err(super::ChunkParsingError::ErrorDeserializingChunk(format!(
                "Unknown biome palette mode {mode}"
            ))),
        }
    }

    pub(super) fn read_pump_binary(
        buf: &mut &[u8],
        biome_ids: Option<&super::format::PumpBiomeIds>,
    ) -> Result<Self, super::ChunkParsingError> {
        use bytes::Buf;

        if !buf.has_remaining() {
            return Err(super::ChunkParsingError::ErrorDeserializingChunk(
                "Unexpected EOF reading biome palette mode".into(),
            ));
        }
        let resolve = |id| biome_ids.map_or(id, |ids| ids[usize::from(id)]);
        match buf.get_u8() {
            0 => {
                if !buf.has_remaining() {
                    return Err(super::ChunkParsingError::ErrorDeserializingChunk(
                        "Unexpected EOF reading homogeneous biome palette".into(),
                    ));
                }
                Ok(Self::Homogeneous(resolve(buf.get_u8())))
            }
            1 => {
                if !buf.has_remaining() {
                    return Err(super::ChunkParsingError::ErrorDeserializingChunk(
                        "Unexpected EOF reading heterogeneous biome palette length".into(),
                    ));
                }
                let palette_len = buf.get_u8() as usize;
                if !(1..=Self::VOLUME).contains(&palette_len)
                    || buf.remaining() < palette_len * 3 + Self::VOLUME
                {
                    return Err(super::ChunkParsingError::ErrorDeserializingChunk(
                        "Invalid heterogeneous biome palette length".into(),
                    ));
                }
                let mut palette = Vec::with_capacity(palette_len);
                let mut counts = Vec::with_capacity(palette_len);
                let mut count_sum = 0u32;
                for _ in 0..palette_len {
                    palette.push(resolve(buf.get_u8()));
                    let c = buf.get_u16();
                    counts.push(c);
                    count_sum += u32::from(c);
                }
                let mut cube = Box::new([[[0u8; Self::SIZE]; Self::SIZE]; Self::SIZE]);
                cube.as_flattened_mut()
                    .as_flattened_mut()
                    .copy_from_slice(&buf[..Self::VOLUME]);
                buf.advance(Self::VOLUME);
                if biome_ids.is_some() {
                    for id in cube.as_flattened_mut().as_flattened_mut() {
                        *id = resolve(*id);
                    }
                    return Ok(Self::from_cube(cube));
                }
                if palette_len == 1 {
                    return Ok(Self::Homogeneous(palette[0]));
                }
                if count_sum != Self::VOLUME as u32 {
                    return Ok(Self::from_cube(cube));
                }
                Ok(Self::Heterogeneous(Box::new(HeterogeneousPaletteData {
                    storage: PaletteStorage::Dense(cube),
                    palette,
                    counts,
                })))
            }
            mode => Err(super::ChunkParsingError::ErrorDeserializingChunk(format!(
                "Unknown biome palette mode {mode}"
            ))),
        }
    }
}

/// Represents the different types of data encoding used in Minecraft's bit-packed chunk sections.
///
/// Minecraft uses a "Palette" system to compress chunk data. Instead of sending a full
/// 15-bit `BlockState` ID for every block, it sends a smaller index (e.g., 4 bits) that
/// points to a value in these palettes.
pub enum NetworkPalette<V> {
    /// **Single Value Palette (Bits per entry: 0)**
    ///
    /// Used when an entire chunk section (16x16x16) consists of only one type of block or biome.
    /// No data array follows this palette in the network buffer.
    Single(V),
    /// **Indirect Palette (Bits per entry: 1-8 for blocks, 1-3 for biomes)**
    ///
    /// A list of unique values present in the section. The data array contains indices
    /// pointing into this list.
    Indirect(Box<[V]>),
    /// **Direct Palette (Bits per entry: 15+ for blocks, 6+ for biomes)**
    ///
    /// Used when the section is too complex for a small palette. The data array
    /// contains global Registry IDs directly. No palette list is sent.
    Direct,
}

pub struct NetworkSerialization<V> {
    pub bits_per_entry: u8,
    pub palette: NetworkPalette<V>,
    pub packed_data: Box<[i64]>,
}

pub struct BeNetworkSerialization<V> {
    pub bits_per_entry: u8,
    pub palette: NetworkPalette<V>,
    pub packed_data: Box<[u32]>,
}

// According to the wiki, palette serialization for disk and network is different. Disk
// serialization always uses a palette if greater than one entry. Network serialization packs ids
// directly instead of using a palette above a certain bits-per-entry

// TODO: Do our own testing; do we really need to handle network and disk serialization differently?
pub type BlockPalette = PalettedContainer<BlockStateId, 16>;
const BLOCK_DISK_MIN_BITS: u8 = 4;
const BLOCK_NETWORK_MIN_MAP_BITS: u8 = 4;
const BLOCK_NETWORK_MAX_MAP_BITS: u8 = 8;
pub(crate) const BLOCK_NETWORK_MAX_BITS: u8 = 16;

pub type BiomePalette = PalettedContainer<u8, 4>;
const BIOME_DISK_MIN_BITS: u8 = 0;
const BIOME_NETWORK_MIN_MAP_BITS: u8 = 1;
const BIOME_NETWORK_MAX_MAP_BITS: u8 = 3;
pub(crate) const VANILLA_BIOME_BITS: u8 = 7;

pub type SectionBiomePalette = PalettedContainer<u8, 16>;

impl SectionBiomePalette {
    #[must_use]
    pub fn convert_network(&self) -> NetworkSerialization<u8> {
        match self {
            Self::Homogeneous(registry_id) => NetworkSerialization {
                bits_per_entry: 0,
                palette: NetworkPalette::Single(*registry_id),
                packed_data: Box::new([]),
            },
            Self::Heterogeneous(data) => {
                let bits_per_entry = encompassing_bits(data.counts.len());
                let (palette, packed_data) = self.to_palette_and_packed_data(bits_per_entry);
                NetworkSerialization {
                    bits_per_entry,
                    palette: NetworkPalette::Indirect(palette),
                    packed_data,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BiomePalette, BlockPalette, NetworkPalette, PalettedContainer, SectionBiomePalette,
    };
    use pumpkin_data::{Block, BlockStateId};

    #[test]
    fn matching_visits_distinct_values_after_mutations() {
        let mut palette = BlockPalette::default();
        let plate = Block::STONE_PRESSURE_PLATE.default_state.id;
        assert!(!palette.contains_matching(|state| state == plate));
        palette.set(1, 2, 3, plate);
        assert!(palette.contains_matching(|state| state == plate));
        let mut visited = Vec::new();
        assert!(!palette.contains_matching(|state| {
            visited.push(state);
            false
        }));
        assert_eq!(visited.len(), 2);
        palette.set(1, 2, 3, Block::AIR.default_state.id);
        assert!(!palette.contains_matching(|state| state == plate));
    }

    #[test]
    fn matching_ignores_unused_entries_in_packed_palettes() {
        let indexed =
            PalettedContainer::<u16, 2>::from_palette_and_packed_data(&[10, 20, 30], &[2], 2);
        assert!(indexed.contains_matching(|value| value == 10));
        assert!(indexed.contains_matching(|value| value == 30));
        assert!(!indexed.contains_matching(|value| value == 20));

        let dense =
            PalettedContainer::<u8, 2>::from_palette_and_packed_data(&[10, 20, 30], &[2], 2);
        assert!(dense.contains_matching(|value| value == 10));
        assert!(dense.contains_matching(|value| value == 30));
        assert!(!dense.contains_matching(|value| value == 20));
    }

    #[test]
    fn matching_includes_fallback_for_invalid_packed_indices() {
        let palette =
            PalettedContainer::<u16, 2>::from_palette_and_packed_data(&[10, 20, 30], &[0xffff], 2);
        assert!(palette.iter().all(|value| value == 10));
        assert!(palette.contains_matching(|value| value == 10));
        assert!(!palette.contains_matching(|value| value == 20 || value == 30));
    }

    #[test]
    fn matching_uses_stored_indices_when_binary_counts_are_incorrect()
    -> Result<(), Box<dyn std::error::Error>> {
        use bytes::BufMut;

        let plate = Block::STONE_PRESSURE_PLATE.default_state.id;
        let air = Block::AIR.default_state.id;
        let mut encoded = vec![1, 0, 2];
        encoded.put_u16(plate.as_u16());
        encoded.put_u16(0);
        encoded.put_u16(air.as_u16());
        encoded.put_u16(BlockPalette::VOLUME as u16);
        encoded.resize(encoded.len() + BlockPalette::VOLUME, 0);
        let palette =
            BlockPalette::read_pump_binary(&mut encoded.as_slice(), BlockStateId::new_or_air)?;
        assert!(palette.iter().all(|value| value == plate));
        assert!(palette.contains_matching(|value| value == plate));
        assert!(!palette.contains_matching(|value| value == air));
        Ok(())
    }

    fn network_palette_values(palette: NetworkPalette<u16>) -> Option<Box<[u16]>> {
        match palette {
            NetworkPalette::Single(value) => Some(Box::new([value])),
            NetworkPalette::Indirect(values) => Some(values),
            NetworkPalette::Direct => None,
        }
    }

    fn assert_bulk_matches_mutations(value_at: impl Fn(usize, usize, usize) -> BlockStateId) {
        let mut mutated = BlockPalette::default();
        for y in 0..BlockPalette::SIZE {
            for z in 0..BlockPalette::SIZE {
                for x in 0..BlockPalette::SIZE {
                    mutated.set(x, y, z, value_at(x, y, z));
                }
            }
        }
        let bulk = BlockPalette::from_fn(value_at);

        assert_eq!(
            mutated.iter().collect::<Vec<_>>(),
            bulk.iter().collect::<Vec<_>>()
        );
        assert_eq!(
            mutated.random_ticking_counts(),
            bulk.random_ticking_counts()
        );
        assert_eq!(mutated.non_air_block_count(), bulk.non_air_block_count());
        assert_eq!(mutated.liquid_block_count(), bulk.liquid_block_count());

        let mutated_network = mutated.convert_network();
        let bulk_network = bulk.convert_network();
        assert_eq!(mutated_network.bits_per_entry, bulk_network.bits_per_entry);
        assert_eq!(mutated_network.packed_data, bulk_network.packed_data);
        assert_eq!(
            network_palette_values(mutated_network.palette),
            network_palette_values(bulk_network.palette)
        );
    }

    #[test]
    fn packed_indices_keep_every_block_as_they_widen_and_entries_go() {
        let at = |k: usize| {
            let i = k * 1031 % BlockPalette::VOLUME;
            (i % 16, i / 256, i / 16 % 16)
        };
        let mut palette = BlockPalette::default();
        let mut expected = vec![BlockStateId::AIR; BlockPalette::VOLUME];
        let check = |palette: &BlockPalette, expected: &[BlockStateId]| {
            assert_eq!(palette.iter().collect::<Vec<_>>(), expected);
        };
        // 1, 2, 4 and 8 bits, then past the 256 entries a packed palette holds.
        for k in 0..300 {
            let state = BlockStateId::new_or_air(k as u16 + 1);
            let (x, y, z) = at(k);
            palette.set(x, y, z, state);
            expected[(y * 16 + z) * 16 + x] = state;
            check(&palette, &expected);
        }
        // Entries leave out of order, so the palette's last entry moves into their place.
        let mut palette = BlockPalette::default();
        let mut expected = vec![BlockStateId::AIR; BlockPalette::VOLUME];
        for k in 0..20 {
            for copy in 0..3 {
                let (x, y, z) = at(k * 3 + copy);
                palette.set(x, y, z, BlockStateId::new_or_air(k as u16 + 1));
                expected[(y * 16 + z) * 16 + x] = BlockStateId::new_or_air(k as u16 + 1);
            }
        }
        for k in [3, 0, 17, 8, 19, 1] {
            for copy in 0..3 {
                let (x, y, z) = at(k * 3 + copy);
                palette.set(x, y, z, BlockStateId::AIR);
                expected[(y * 16 + z) * 16 + x] = BlockStateId::AIR;
                check(&palette, &expected);
            }
        }
    }

    #[test]
    fn bulk_palette_matches_individual_mutations() {
        let states = [
            Block::AIR.default_state.id,
            Block::STONE.default_state.id,
            Block::WATER.default_state.id,
            Block::LAVA.default_state.id,
        ];
        assert_bulk_matches_mutations(|x, y, z| states[(x + y + z) % states.len()]);
    }

    #[test]
    fn anvil_round_trip_keeps_every_block_at_every_key_width() {
        // 4 to 9 bits per key: 5, 6 and 7 leave unused bits in each long, 300 states are dense.
        for len in [5, 17, 40, 100, 200, 300] {
            let states: Vec<BlockStateId> =
                (1..=len as u16).map(BlockStateId::new_or_air).collect();
            let section = BlockPalette::from_fn(|x, y, z| states[(x * 7 + y * 31 + z * 131) % len]);
            let decoded = BlockPalette::from_disk_nbt(section.to_disk_nbt());
            assert_eq!(
                section.iter().collect::<Vec<_>>(),
                decoded.iter().collect::<Vec<_>>(),
                "{len} states"
            );
            assert_eq!(section.non_air_block_count(), decoded.non_air_block_count());
        }
    }

    #[test]
    fn bulk_palette_handles_homogeneous_sections() {
        assert_bulk_matches_mutations(|_, _, _| Block::STONE.default_state.id);
    }

    #[test]
    fn bulk_palette_handles_direct_network_palettes() {
        assert_bulk_matches_mutations(|x, y, z| {
            BlockStateId::new_or_air(((y * 256 + z * 16 + x) % 300) as u16)
        });
    }

    #[test]
    fn direct_biome_palette_keeps_the_high_bit() {
        crate::biome::custom::register(240, "pumpkin_test:direct_palette");
        let palette = BiomePalette::from_fn(|x, y, z| if x == 0 { 240 } else { (y * 4 + z) as u8 });
        let network = palette.convert_network();
        assert_eq!(network.bits_per_entry, 8);
        assert_eq!(network.packed_data[0] & 0xffff, 240);
    }

    #[test]
    fn section_biomes_use_per_block_network_layout() {
        let palette = SectionBiomePalette::from_fn(|x, _, _| (x % 9) as u8);
        let network = palette.convert_network();

        assert_eq!(network.bits_per_entry, 4);
        assert_eq!(network.packed_data.len(), 4096 / 16);
        assert!(matches!(network.palette, NetworkPalette::Indirect(values) if values.len() == 9));
    }

    #[test]
    fn bedrock_palette_uses_supported_bit_widths() {
        let palette = BlockPalette::from_fn(|x, y, z| {
            BlockStateId::new(((y * 256 + z * 16 + x) % 65) as u16).unwrap()
        });
        let network = palette.convert_be_network();

        assert_eq!(network.bits_per_entry, 8);
        assert_eq!(network.packed_data.len(), 1024);
        assert!(matches!(network.palette, NetworkPalette::Indirect(values) if values.len() == 65));
    }

    #[test]
    fn bedrock_water_palette_uses_bedrock_block_order() {
        let mut palette = BlockPalette::default();
        palette.set(1, 2, 3, Block::SEAGRASS.default_state.id);

        let network = palette.convert_be_water_network().unwrap();
        let (x, y, z) = (1, 2, 3);
        let bedrock_index = x * 256 + z * 16 + y;

        assert_eq!(network.bits_per_entry, 1);
        assert_eq!(
            network.packed_data[bedrock_index / 32],
            1 << (bedrock_index % 32)
        );
        assert_eq!(
            network
                .packed_data
                .iter()
                .filter(|&&word| word != 0)
                .count(),
            1
        );
    }

    #[test]
    fn saved_states_that_read_as_one_share_a_palette_entry() {
        let (air, stone) = (BlockStateId::AIR, Block::STONE.default_state.id);
        let mut bytes = vec![1, 0, 3, 0, 0, 0, 1, 0, 2];
        bytes.extend((0..BlockPalette::VOLUME).map(|i| (i % 3) as u8));
        // Two blocks of a missing mod, both air now.
        let mut palette =
            BlockPalette::read_pump_binary_v4(&mut bytes.as_slice(), &[stone, air, air]).unwrap();
        for (i, state) in palette.iter().enumerate() {
            assert_eq!(state, if i % 3 == 0 { stone } else { air });
        }
        for i in 0..BlockPalette::VOLUME {
            palette.set(i % 16, i / 256, i / 16 % 16, stone);
        }
        assert!(!palette.contains_matching(|state| state == air));
    }

    #[test]
    fn mod_block_state_survives_pump_and_anvil_round_trips() {
        let block =
            pumpkin_data::extra::add_copy("persist:block", &pumpkin_data::Block::IRON_BLOCK)
                .unwrap();
        let id = block.default_state.id;
        let mut palette = BlockPalette::default();
        palette.set(1, 2, 3, id);

        let mut bytes = Vec::new();
        palette.write_pump_binary(&mut bytes);
        let read = BlockPalette::read_pump_binary(&mut bytes.as_slice(), BlockStateId::new_or_air)
            .unwrap();
        assert_eq!(read.get(1, 2, 3), id);

        let disk = BlockPalette::from_disk_nbt(palette.to_disk_nbt());
        assert_eq!(disk.get(1, 2, 3), id);

        // Anvil stores names, not ids: the name must resolve back.
        let entry =
            crate::generation::structure::template::PaletteEntry::new(block.name.to_string());
        let state =
            crate::generation::structure::template::BlockStateResolver::resolve_simple(&entry);
        assert_eq!(state.map(|s| s.id), Some(id));
    }
}
