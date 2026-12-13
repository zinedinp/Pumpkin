//! The options of each particle type: what vanilla's `ParticleType.codec()` reads from the
//! command's SNBT, written the way the type's `streamCodec()` puts it on the wire.

use std::borrow::Cow;

use pumpkin_data::data_component::DataComponent;
use pumpkin_data::data_component_impl::{DataComponentImpl, read_data};
use pumpkin_data::game_event::PositionSourceType;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::particle::Particle;
use pumpkin_data::{Block, BlockStateId};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::codec::item_stack_seralizer::ItemStackTemplateSerializer;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

/// Why the options don't fit their particle: the message `particle.invalidOptions` shows.
pub type Invalid = String;

/// `particle`'s options read from `options`, as its `streamCodec()` writes them.
///
/// A type without options (`SimpleParticleType`) ignores them and writes nothing.
pub fn encode(particle: Particle, options: &NbtCompound) -> Result<Vec<u8>, Invalid> {
    use Particle as P;
    let mut out = Out::default();
    match particle {
        // `BlockParticleOption`
        P::Block | P::BlockMarker | P::FallingDust | P::DustPillar | P::BlockCrumble => {
            let state = block_state(required(options, "block_state")?)?;
            out.var_int(i32::from(state.as_u16()));
        }
        // `GeyserParticleOptions`
        P::Geyser | P::GeyserPlume => {
            out.i32(positive_int(required(options, "water_blocks")?)?);
        }
        // `GeyserBaseParticleOptions`
        P::GeyserBase | P::GeyserPoof => {
            let water_blocks = positive_int(required(options, "water_blocks")?)?;
            let impulse = float(required(options, "burst_impulse_base")?)?;
            out.i32(water_blocks);
            out.f32(impulse);
        }
        // `PowerParticleOption`
        P::DragonBreath => out.f32(optional(options, "power", float)?.unwrap_or(1.0)),
        // `DustParticleOptions`
        P::Dust => {
            let color = rgb(required(options, "color")?)?;
            let scale = scale(required(options, "scale")?)?;
            out.i32(color);
            out.f32(scale);
        }
        // `DustColorTransitionOptions`
        P::DustColorTransition => {
            let from = rgb(required(options, "from_color")?)?;
            let to = rgb(required(options, "to_color")?)?;
            let scale = scale(required(options, "scale")?)?;
            out.i32(from);
            out.i32(to);
            out.f32(scale);
        }
        // `ColorParticleOption`
        P::EntityEffect | P::TintedLeaves | P::Flash => {
            out.i32(argb(required(options, "color")?)?);
        }
        // `SpellParticleOption`
        P::Effect | P::InstantEffect => {
            let color = optional(options, "color", rgb)?.unwrap_or(-1);
            let power = optional(options, "power", float)?.unwrap_or(1.0);
            out.i32(color);
            out.f32(power);
        }
        // `SculkChargeParticleOptions`
        P::SculkCharge => out.f32(float(required(options, "roll")?)?),
        // `ItemParticleOption`
        P::Item => {
            let stack = item_template(required(options, "item")?)?;
            ItemStackTemplateSerializer(Cow::Owned(stack))
                .write(&mut out.0)
                .map_err(|e| e.to_string())?;
        }
        // `VibrationParticleOption`
        P::Vibration => {
            let destination = block_destination(required(options, "destination")?)?;
            let ticks = int(required(options, "arrival_in_ticks")?)?;
            out.var_int(PositionSourceType::Block.to_id());
            out.i64(destination.as_long());
            out.var_int(ticks);
        }
        // `TrailParticleOption`
        P::Trail => {
            let target = fixed::<3, _>(required(options, "target")?, NbtTag::as_numeric_double)?;
            let color = rgb(required(options, "color")?)?;
            let duration = positive_int(required(options, "duration")?)?;
            for axis in target {
                out.f64(axis);
            }
            out.i32(color);
            out.var_int(duration);
        }
        // `WaterCurrentDownParticleOptions`
        P::CurrentDown => out.f32(non_negative(required(options, "radius")?)?),
        // `BubbleColumnUpParticleOptions`
        P::BubbleColumnUp => {
            let pop_chance = optional(options, "pop_chance", |tag| float_in(tag, 0.0, 1.0))?;
            out.f32(pop_chance.unwrap_or(0.0));
        }
        // `ShriekParticleOption`
        P::Shriek => out.var_int(int(required(options, "delay")?)?),
        _ => {}
    }
    Ok(out.0)
}

/// The bytes written so far.
#[derive(Default)]
struct Out(Vec<u8>);

impl Out {
    /// `ByteBufCodecs.VAR_INT`.
    #[expect(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    fn var_int(&mut self, value: i32) {
        let mut rest = value as u32;
        while rest >= 0x80 {
            self.0.push((rest as u8 & 0x7F) | 0x80);
            rest >>= 7;
        }
        self.0.push(rest as u8);
    }

    fn i32(&mut self, value: i32) {
        self.0.extend_from_slice(&value.to_be_bytes());
    }

    fn i64(&mut self, value: i64) {
        self.0.extend_from_slice(&value.to_be_bytes());
    }

    fn f32(&mut self, value: f32) {
        self.0.extend_from_slice(&value.to_be_bytes());
    }

    fn f64(&mut self, value: f64) {
        self.0.extend_from_slice(&value.to_be_bytes());
    }
}

/// `fieldOf(key)`.
fn required<'a>(map: &'a NbtCompound, key: &str) -> Result<&'a NbtTag, Invalid> {
    map.get(key)
        .ok_or_else(|| format!("No key {key} in MapLike[{map}]"))
}

/// `optionalFieldOf(key)`: absent is fine, present must be valid.
fn optional<T>(
    map: &NbtCompound,
    key: &str,
    read: impl FnOnce(&NbtTag) -> Result<T, Invalid>,
) -> Result<Option<T>, Invalid> {
    map.get(key).map(read).transpose()
}

/// `Codec.INT`.
fn int(tag: &NbtTag) -> Result<i32, Invalid> {
    tag.as_numeric_int()
        .ok_or_else(|| format!("Not a number: {tag}"))
}

/// `Codec.FLOAT`.
fn float(tag: &NbtTag) -> Result<f32, Invalid> {
    tag.as_numeric_float()
        .ok_or_else(|| format!("Not a number: {tag}"))
}

/// `ExtraCodecs.POSITIVE_INT`.
fn positive_int(tag: &NbtTag) -> Result<i32, Invalid> {
    let value = int(tag)?;
    if value >= 1 {
        Ok(value)
    } else {
        Err(format!("Value must be positive: {value}"))
    }
}

/// `ExtraCodecs.intRange(min, max)`.
fn int_in(tag: &NbtTag, min: i32, max: i32) -> Result<i32, Invalid> {
    let value = int(tag)?;
    if (min..=max).contains(&value) {
        Ok(value)
    } else {
        Err(format!("Value must be within range [{min};{max}]: {value}"))
    }
}

/// `ExtraCodecs.floatRange(min, max)`.
fn float_in(tag: &NbtTag, min: f32, max: f32) -> Result<f32, Invalid> {
    let value = float(tag)?;
    if (min..=max).contains(&value) {
        Ok(value)
    } else {
        Err(format!(
            "Value must be within range [{min:?};{max:?}]: {value:?}"
        ))
    }
}

/// `ExtraCodecs.NON_NEGATIVE_FLOAT`.
fn non_negative(tag: &NbtTag) -> Result<f32, Invalid> {
    let value = float(tag)?;
    if value >= 0.0 {
        Ok(value)
    } else {
        Err(format!("Value must be non-negative: {value:?}"))
    }
}

/// `ScalableParticleOptionsBase.SCALE`.
fn scale(tag: &NbtTag) -> Result<f32, Invalid> {
    let value = float(tag)?;
    if (0.01..=4.0).contains(&value) {
        Ok(value)
    } else {
        Err(format!("Value must be within range [0.01;4.0]: {value:?}"))
    }
}

/// `Util.fixedSize`: a list (or array) of exactly `N` numbers.
fn fixed<const N: usize, T: Copy + Default>(
    tag: &NbtTag,
    number: impl Fn(&NbtTag) -> Option<T>,
) -> Result<[T; N], Invalid> {
    let numbers: Option<Vec<T>> = match tag {
        NbtTag::List(list) => list.iter().map(&number).collect(),
        NbtTag::IntArray(array) => array.iter().map(|&v| number(&NbtTag::Int(v))).collect(),
        NbtTag::LongArray(array) => array.iter().map(|&v| number(&NbtTag::Long(v))).collect(),
        NbtTag::ByteArray(array) => array.iter().map(|&v| number(&NbtTag::Byte(v))).collect(),
        _ => return Err(format!("Not a list: {tag}")),
    };
    let numbers = numbers.ok_or_else(|| format!("Not a list of numbers: {tag}"))?;
    let mut out = [T::default(); N];
    if numbers.len() != N {
        return Err(format!("Input is not a list of {N} elements"));
    }
    out.copy_from_slice(&numbers);
    Ok(out)
}

/// `ARGB.as8BitChannel`.
#[expect(clippy::cast_possible_truncation)]
fn channel(value: f32) -> i32 {
    (value * 255.0).floor() as i32 & 0xFF
}

/// `ExtraCodecs.RGB_COLOR_CODEC`: an int, or `[r, g, b]` made opaque.
fn rgb(tag: &NbtTag) -> Result<i32, Invalid> {
    if let Some(color) = tag.as_numeric_int() {
        return Ok(color);
    }
    let [r, g, b] = fixed::<3, _>(tag, NbtTag::as_numeric_float)?;
    Ok(argb_of(1.0, r, g, b))
}

/// `ExtraCodecs.ARGB_COLOR_CODEC`: an int, or `[r, g, b, a]`.
fn argb(tag: &NbtTag) -> Result<i32, Invalid> {
    if let Some(color) = tag.as_numeric_int() {
        return Ok(color);
    }
    let [r, g, b, a] = fixed::<4, _>(tag, NbtTag::as_numeric_float)?;
    Ok(argb_of(a, r, g, b))
}

/// `ARGB.colorFromFloat`.
fn argb_of(a: f32, r: f32, g: f32, b: f32) -> i32 {
    (channel(a) << 24) | (channel(r) << 16) | (channel(g) << 8) | channel(b)
}

/// A string tag.
fn string(tag: &NbtTag) -> Result<&str, Invalid> {
    tag.extract_string()
        .ok_or_else(|| format!("Not a string: {tag}"))
}

/// `BlockParticleOption.BLOCK_STATE_CODEC`: a state (`{id, properties}`) or a block's name.
///
/// As in `StateHolder.codec`, a property that is unknown or of a wrong value is left at its
/// default.
fn block_state(tag: &NbtTag) -> Result<BlockStateId, Invalid> {
    let (name, properties) = match tag {
        NbtTag::Compound(map) => (
            string(required(map, "id")?)?,
            map.get_compound("properties"),
        ),
        _ => (string(tag)?, None),
    };
    let block = Block::from_name(name).ok_or_else(|| format!("Unknown block: {name}"))?;
    let defined: Vec<_> = properties
        .into_iter()
        .flat_map(|map| map.child_tags.iter())
        .filter_map(|(key, value)| block.parse_property(key, value.extract_string()?).ok())
        .collect();
    Ok(block.apply_properties(block.default_state.id, &defined))
}

/// `Item.CODEC`: an item's name, never air.
fn item_named(name: &str) -> Result<&'static Item, Invalid> {
    let item = Item::from_registry_key(name).ok_or_else(|| format!("Unknown item: {name}"))?;
    if item == &Item::AIR {
        return Err("Item must not be minecraft:air".to_string());
    }
    Ok(item)
}

/// `ItemStackTemplate.CODEC`: `{id, count, components}` or an item's name.
fn item_template(tag: &NbtTag) -> Result<ItemStack, Invalid> {
    let NbtTag::Compound(map) = tag else {
        return Ok(ItemStack::new(1, item_named(string(tag)?)?));
    };
    let item = item_named(string(required(map, "id")?)?)?;
    let count = optional(map, "count", |tag| int_in(tag, 1, 99))?.unwrap_or(1);
    let mut stack = ItemStack::new(u8::try_from(count).unwrap_or(1), item);
    if let Some(components) = map.get("components") {
        stack.patch = component_patch(components)?;
    }
    Ok(stack)
}

/// The components an item's template adds (`Some`) or removes (`None`).
type ComponentPatch = Vec<(DataComponent, Option<Box<dyn DataComponentImpl>>)>;

/// `DataComponentPatch.CODEC`: each component's value, `!` before a removed one.
fn component_patch(tag: &NbtTag) -> Result<ComponentPatch, Invalid> {
    let map = tag
        .extract_compound()
        .ok_or_else(|| format!("Not a map: {tag}"))?;
    let mut entries: Vec<_> = map.child_tags.iter().collect();
    entries.sort_by(|a, b| a.0.cmp(b.0));
    entries
        .into_iter()
        .map(|(key, value)| {
            let (removed, name) = key
                .strip_prefix('!')
                .map_or((false, key.as_ref()), |name| (true, name));
            let component = DataComponent::try_from_name(name)
                .ok_or_else(|| format!("No element {name} in registry"))?;
            if removed {
                return Ok((component, None));
            }
            let data = read_data(component, value)
                .ok_or_else(|| format!("Malformed '{name}' component: {value}"))?;
            Ok((component, Some(data)))
        })
        .collect()
}

/// `VibrationParticleOption.SAFE_POSITION_SOURCE_CODEC`: only `minecraft:block`.
fn block_destination(tag: &NbtTag) -> Result<BlockPos, Invalid> {
    let map = tag
        .extract_compound()
        .ok_or_else(|| format!("Not a map: {tag}"))?;
    let kind = string(required(map, "type")?)?;
    match kind.strip_prefix("minecraft:").unwrap_or(kind) {
        "block" => {
            let [x, y, z] = fixed::<3, _>(required(map, "pos")?, NbtTag::as_numeric_int)?;
            Ok(BlockPos(Vector3::new(x, y, z)))
        }
        "entity" => Err("Entity position sources are not allowed".to_string()),
        _ => Err(format!(
            "Unknown registry key in ResourceKey[minecraft:root / minecraft:position_source_type]: {kind}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(snbt: &str) -> NbtCompound {
        let mut reader = crate::string_reader::StringReader::new(snbt);
        match crate::snbt::SnbtParser::parse_for_commands(&mut reader) {
            Ok(NbtTag::Compound(map)) => map,
            other => panic!("{snbt} is no compound: {other:?}"),
        }
    }

    fn bytes(particle: Particle, snbt: &str) -> Vec<u8> {
        match encode(particle, &options(snbt)) {
            Ok(bytes) => bytes,
            Err(e) => panic!("{snbt}: {e}"),
        }
    }

    #[test]
    fn a_simple_particle_writes_nothing() {
        assert!(bytes(Particle::Flame, "{}").is_empty());
        assert!(bytes(Particle::Flame, "{anything: 1}").is_empty());
    }

    #[test]
    fn the_bubble_column_particles_carry_their_float() {
        assert_eq!(
            bytes(Particle::CurrentDown, "{radius: 0.75f}"),
            0.75f32.to_be_bytes()
        );
        assert!(encode(Particle::CurrentDown, &options("{}")).is_err());
        assert!(encode(Particle::CurrentDown, &options("{radius: -1}")).is_err());
        assert_eq!(
            bytes(Particle::BubbleColumnUp, "{}"),
            0.0f32.to_be_bytes(),
            "pop_chance defaults to 0"
        );
        assert_eq!(
            bytes(Particle::BubbleColumnUp, "{pop_chance: 0.5}"),
            0.5f32.to_be_bytes()
        );
        assert!(encode(Particle::BubbleColumnUp, &options("{pop_chance: 2}")).is_err());
    }

    #[test]
    fn dust_takes_an_int_or_a_float_color() {
        let mut expected = 0x00FF_0000i32.to_be_bytes().to_vec();
        expected.extend_from_slice(&1.0f32.to_be_bytes());
        assert_eq!(
            bytes(Particle::Dust, "{color: 16711680, scale: 1}"),
            expected
        );

        let mut opaque = 0xFFFF_0000u32.to_be_bytes().to_vec();
        opaque.extend_from_slice(&1.0f32.to_be_bytes());
        assert_eq!(
            bytes(Particle::Dust, "{color: [1.0f, 0.0f, 0.0f], scale: 1}"),
            opaque,
            "a float color is made opaque"
        );
        assert!(encode(Particle::Dust, &options("{color: 1, scale: 5}")).is_err());
        assert!(encode(Particle::Dust, &options("{scale: 1}")).is_err());
    }

    #[test]
    fn a_block_particle_takes_a_name_or_a_state() {
        let mut dirt = Out::default();
        dirt.var_int(i32::from(Block::DIRT.default_state.id.as_u16()));
        assert_eq!(bytes(Particle::Block, "{block_state: dirt}"), dirt.0);
        assert_eq!(
            bytes(Particle::Block, "{block_state: {id: \"minecraft:dirt\"}}"),
            dirt.0
        );

        let x = Block::OAK_LOG
            .parse_property("axis", "x")
            .map(|p| Block::OAK_LOG.apply_properties(Block::OAK_LOG.default_state.id, &[p]));
        let Ok(x) = x else {
            panic!("oak logs have an axis");
        };
        let mut log = Out::default();
        log.var_int(i32::from(x.as_u16()));
        assert_eq!(
            bytes(
                Particle::Block,
                "{block_state: {id: oak_log, properties: {axis: x}}}"
            ),
            log.0
        );
        assert!(encode(Particle::Block, &options("{block_state: no_such_block}")).is_err());
    }

    #[test]
    fn an_item_particle_writes_its_template() {
        let mut expected = Out::default();
        expected.var_int(i32::from(Item::SNOWBALL.id));
        expected.var_int(1);
        expected.var_int(0);
        expected.var_int(0);
        assert_eq!(bytes(Particle::Item, "{item: snowball}"), expected.0);
        assert_eq!(
            bytes(Particle::Item, "{item: {id: \"minecraft:snowball\"}}"),
            expected.0
        );
        assert!(encode(Particle::Item, &options("{item: air}")).is_err());
        assert!(encode(Particle::Item, &options("{item: {id: stone, count: 100}}")).is_err());
    }

    #[test]
    fn a_vibration_goes_to_a_block_only() {
        let mut expected = Out::default();
        expected.var_int(PositionSourceType::Block.to_id());
        expected.i64(BlockPos(Vector3::new(1, 2, 3)).as_long());
        expected.var_int(20);
        assert_eq!(
            bytes(
                Particle::Vibration,
                "{destination: {type: block, pos: [I; 1, 2, 3]}, arrival_in_ticks: 20}"
            ),
            expected.0
        );
        assert!(
            encode(
                Particle::Vibration,
                &options("{destination: {type: entity}, arrival_in_ticks: 20}")
            )
            .is_err()
        );
    }

    #[test]
    fn the_other_options_follow_their_stream_codecs() {
        let mut trail = Out::default();
        for axis in [1.0, 2.0, 3.0] {
            trail.f64(axis);
        }
        trail.i32(255);
        trail.var_int(40);
        assert_eq!(
            bytes(
                Particle::Trail,
                "{target: [1, 2, 3], color: 255, duration: 40}"
            ),
            trail.0
        );

        let mut spell = Out::default();
        spell.i32(-1);
        spell.f32(1.0);
        assert_eq!(
            bytes(Particle::Effect, "{}"),
            spell.0,
            "both fields default"
        );

        assert_eq!(bytes(Particle::DragonBreath, "{}"), 1.0f32.to_be_bytes());
        assert_eq!(bytes(Particle::Shriek, "{delay: 300}"), [0xAC, 0x02]);
        assert_eq!(
            bytes(Particle::Flash, "{color: [1.0f, 1.0f, 1.0f, 0.0f]}"),
            0x00FF_FFFFi32.to_be_bytes()
        );
        assert!(encode(Particle::Geyser, &options("{water_blocks: 0}")).is_err());
    }
}
