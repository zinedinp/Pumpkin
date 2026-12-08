//! Standalone items of zip mods (not block items): `data/<ns>/items/*.json`
//! with vanilla's data components, shortcuts for weapons and durability,
//! and the host's own item traits (`two_handed`).
//!
//! Like the mod blocks, ids follow registration order and every item is
//! leaked once, so lookups hand out `&'static Item`.

use crate::data_component::DataComponent;
use crate::data_component_impl::{
    AttributeModifiersImpl, DataComponentImpl, ItemModelImpl, ItemNameImpl, MaxDamageImpl,
    MaxStackSizeImpl, Modifier, ModifierDisplay, Operation, WeaponImpl, attribute_from_name,
    read_data,
};
use crate::item::Item;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use serde::Deserialize;
use std::borrow::Cow;
use std::path::Path;
use std::sync::{Mutex, OnceLock, PoisonError};

/// First item id of standalone mod items, after the block items' range.
const ITEM_BASE: u16 = 17_000 + crate::mod_registry::BLOCK_CAP;
/// How many standalone items fit.
pub const ITEM_CAP: u16 = 4096;

/// The base values vanilla's attack attributes add to (a player's attack
/// damage is 1, attack speed 4), and the modifier ids vanilla's weapons use.
const BASE_ATTACK_DAMAGE: f64 = 1.0;
const BASE_ATTACK_SPEED: f64 = 4.0;
const DAMAGE_MODIFIER: &str = "minecraft:base_attack_damage";
const SPEED_MODIFIER: &str = "minecraft:base_attack_speed";

/// What the host does with an item beyond vanilla's components.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ItemTraits {
    /// Held in the main hand, it takes both hands: the off hand can not be
    /// used (no blocking, eating or placing with it).
    pub two_handed: bool,
}

/// `weapon`: what vanilla's swords say through attribute modifiers and the
/// weapon component, as the tooltip shows it.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WeaponSpec {
    /// Damage per full hit, as the tooltip shows it (a diamond sword: 7).
    pub attack_damage: f64,
    /// Full hits per second (a sword: 1.6, an axe: 0.8-1.0).
    pub attack_speed: f64,
    /// Durability a hit costs (vanilla: 1).
    #[serde(default = "one")]
    pub durability_per_hit: u32,
    /// Seconds a hit disables a blocking shield (an axe: 5).
    #[serde(default)]
    pub disables_blocking_for: f32,
}

const fn one() -> u32 {
    1
}

/// `data/<ns>/items/<name>.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ItemFile {
    id: String,
    /// Uses before it breaks; makes it unstackable.
    #[serde(default)]
    durability: Option<u32>,
    #[serde(default)]
    weapon: Option<WeaponSpec>,
    /// Vanilla data components by name, in vanilla's JSON form. They win
    /// over what the fields above make.
    #[serde(default)]
    components: serde_json::Map<String, serde_json::Value>,
    /// [`ItemTraits::two_handed`].
    #[serde(default)]
    two_handed: bool,
}

impl ItemFile {
    const fn traits(&self) -> ItemTraits {
        ItemTraits {
            two_handed: self.two_handed,
        }
    }
}

struct Entry {
    item: &'static Item,
    traits: ItemTraits,
}

fn table() -> std::sync::MutexGuard<'static, Vec<Entry>> {
    static TABLE: OnceLock<Mutex<Vec<Entry>>> = OnceLock::new();
    TABLE
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Why an item file was not taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemError {
    Unreadable(String),
    EmptyId,
    Full,
    UnknownComponent(String),
    BadComponent(String),
    BadValue(&'static str),
}

impl std::fmt::Display for ItemError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable(e) => write!(f, "unreadable: {e}"),
            Self::EmptyId => f.write_str("empty id"),
            Self::Full => write!(f, "more than {ITEM_CAP} mod items"),
            Self::UnknownComponent(name) => write!(f, "no data component `{name}`"),
            Self::BadComponent(name) => write!(f, "`{name}` does not read as vanilla writes it"),
            Self::BadValue(what) => write!(f, "{what}"),
        }
    }
}

/// A standalone mod item already registered under `name`.
#[must_use]
pub fn item_from_name(name: &str) -> Option<&'static Item> {
    let name = name.strip_prefix("minecraft:").unwrap_or(name);
    table()
        .iter()
        .find(|e| e.item.registry_key == name)
        .map(|e| e.item)
}

/// A standalone mod item by numeric id.
#[must_use]
pub fn item_from_id(id: u16) -> Option<&'static Item> {
    let index = usize::from(id.checked_sub(ITEM_BASE)?);
    table().get(index).map(|e| e.item)
}

/// The host traits of `item`; vanilla items and block items have none.
#[must_use]
pub fn traits(item: &Item) -> ItemTraits {
    if item.id < ITEM_BASE {
        return ItemTraits::default();
    }
    table()
        .get(usize::from(item.id - ITEM_BASE))
        .map(|e| e.traits)
        .unwrap_or_default()
}

/// Reads every `data/<ns>/items/*.json` of an extracted mod folder.
pub(crate) fn load_dir(files: Vec<std::path::PathBuf>) {
    for path in files {
        if let Err(e) = load_file(&path) {
            // pumpkin-data has no logger; a skipped mod item must still show.
            #[allow(clippy::print_stderr)]
            {
                eprintln!("mod item {}: {e}", path.display());
            };
        }
    }
}

fn load_file(path: &Path) -> Result<&'static Item, ItemError> {
    let file: ItemFile =
        crate::mod_registry::read_data_file(path).map_err(ItemError::Unreadable)?;
    register(&file)
}

/// Registers `json` as an item file says it; for tests and plugins.
pub fn register_json(json: &str) -> Result<&'static Item, ItemError> {
    let file: ItemFile =
        serde_json::from_str(json).map_err(|e| ItemError::Unreadable(e.to_string()))?;
    register(&file)
}

fn register(file: &ItemFile) -> Result<&'static Item, ItemError> {
    if file.id.is_empty() {
        return Err(ItemError::EmptyId);
    }
    if let Some(existing) = item_from_name(&file.id) {
        return Ok(existing);
    }
    let components = components(file)?;
    let mut guard = table();
    let index = u16::try_from(guard.len()).map_err(|_| ItemError::Full)?;
    if index >= ITEM_CAP {
        return Err(ItemError::Full);
    }
    let item: &'static Item = Box::leak(Box::new(Item {
        id: ITEM_BASE + index,
        registry_key: Box::leak(file.id.clone().into_boxed_str()),
        components,
        crafting_remainder: None,
    }));
    guard.push(Entry {
        item,
        traits: file.traits(),
    });
    Ok(item)
}

type Components = &'static [(DataComponent, &'static dyn DataComponentImpl)];

/// The item's components: defaults, then the shortcuts, then the file's own.
fn components(file: &ItemFile) -> Result<Components, ItemError> {
    let (namespace, path) = file.id.split_once(':').unwrap_or(("minecraft", &file.id));
    let name = format!("item.{namespace}.{}", path.replace('/', "."));
    let mut list: Vec<(DataComponent, Box<dyn DataComponentImpl>)> = vec![
        (
            DataComponent::ItemName,
            Box::new(ItemNameImpl {
                name: Cow::Owned(name),
            }),
        ),
        (
            DataComponent::ItemModel,
            Box::new(ItemModelImpl {
                id: Cow::Owned(file.id.clone()),
            }),
        ),
    ];
    let unstackable = file.durability.is_some() || file.weapon.is_some();
    list.push((
        DataComponent::MaxStackSize,
        Box::new(MaxStackSizeImpl {
            size: if unstackable { 1 } else { 64 },
        }),
    ));
    if let Some(durability) = file.durability {
        let max_damage = i32::try_from(durability)
            .ok()
            .filter(|&d| d > 0)
            .ok_or(ItemError::BadValue("durability must be 1 or more"))?;
        list.push((
            DataComponent::MaxDamage,
            Box::new(MaxDamageImpl { max_damage }),
        ));
    }
    if let Some(weapon) = &file.weapon {
        if !(weapon.attack_damage >= 0.0 && weapon.attack_speed > 0.0) {
            return Err(ItemError::BadValue(
                "weapon: attack_damage >= 0 and attack_speed > 0",
            ));
        }
        list.push((
            DataComponent::AttributeModifiers,
            Box::new(weapon_modifiers(weapon)?),
        ));
        list.push((
            DataComponent::Weapon,
            Box::new(WeaponImpl {
                item_damage_per_attack: weapon.durability_per_hit,
                disable_blocking_for_seconds: weapon.disables_blocking_for.max(0.0),
            }),
        ));
    }
    for (name, value) in &file.components {
        let id = DataComponent::try_from_name(name)
            .or_else(|| DataComponent::try_from_name(&format!("minecraft:{name}")))
            .ok_or_else(|| ItemError::UnknownComponent(name.clone()))?;
        let component =
            read_data(id, &json_nbt(value)).ok_or_else(|| ItemError::BadComponent(name.clone()))?;
        list.retain(|(existing, _)| *existing != id);
        list.push((id, component));
    }
    let leaked: Vec<(DataComponent, &'static dyn DataComponentImpl)> = list
        .into_iter()
        .map(|(id, c)| (id, &*Box::leak(c)))
        .collect();
    Ok(Box::leak(leaked.into_boxed_slice()))
}

/// What vanilla gives a sword: main-hand modifiers on the base values.
fn weapon_modifiers(weapon: &WeaponSpec) -> Result<AttributeModifiersImpl, ItemError> {
    let attribute =
        |name| attribute_from_name(name).ok_or(ItemError::BadValue("attack attributes missing"));
    let (damage, speed) = (
        attribute("minecraft:attack_damage")?,
        attribute("minecraft:attack_speed")?,
    );
    let modifier = |r#type, id: &'static str, amount: f64| Modifier {
        r#type,
        id: Cow::Borrowed(id),
        amount,
        operation: Operation::AddValue,
        slot: crate::AttributeModifierSlot::MainHand,
        display: ModifierDisplay::Default,
    };
    Ok(AttributeModifiersImpl {
        attribute_modifiers: Cow::Owned(vec![
            modifier(
                damage,
                DAMAGE_MODIFIER,
                weapon.attack_damage - BASE_ATTACK_DAMAGE,
            ),
            modifier(
                speed,
                SPEED_MODIFIER,
                weapon.attack_speed - BASE_ATTACK_SPEED,
            ),
        ]),
    })
}

/// A component's JSON as NBT: whole numbers become the narrowest integer tag,
/// fractions doubles; the NBT getters widen them to what a reader asks for.
fn json_nbt(value: &serde_json::Value) -> NbtTag {
    match value {
        serde_json::Value::Null => NbtTag::End,
        serde_json::Value::Bool(b) => NbtTag::Byte(i8::from(*b)),
        serde_json::Value::Number(n) => match n.as_i64() {
            Some(i) => i8::try_from(i).map_or_else(
                |_| {
                    i16::try_from(i).map_or_else(
                        |_| i32::try_from(i).map_or(NbtTag::Long(i), NbtTag::Int),
                        NbtTag::Short,
                    )
                },
                NbtTag::Byte,
            ),
            None => NbtTag::Double(n.as_f64().unwrap_or(0.0)),
        },
        serde_json::Value::String(s) => NbtTag::String(s.clone().into()),
        serde_json::Value::Array(list) => NbtTag::List(list.iter().map(json_nbt).collect()),
        serde_json::Value::Object(map) => {
            let mut compound = NbtCompound::new();
            for (key, value) in map {
                compound.put(key, json_nbt(value));
            }
            NbtTag::Compound(compound)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data_component_impl::MaxStackSizeImpl;

    fn component<T: 'static>(item: &Item, id: DataComponent) -> Option<&T> {
        item.components
            .iter()
            .find(|(c, _)| *c == id)
            .and_then(|(_, imp)| imp.as_any().downcast_ref::<T>())
    }

    #[test]
    fn a_longsword_is_a_two_handed_weapon() {
        let item = register_json(
            r#"{
                "id": "probe:longsword",
                "durability": 900,
                "weapon": { "attack_damage": 9.0, "attack_speed": 1.2 },
                "two_handed": true
            }"#,
        )
        .unwrap();
        assert_eq!(
            Item::from_registry_key("probe:longsword").map(|i| i.id),
            Some(item.id)
        );
        assert_eq!(
            Item::from_id(item.id).map(|i| i.registry_key),
            Some("probe:longsword")
        );
        assert!(traits(item).two_handed);
        assert!(!traits(&Item::DIAMOND_SWORD).two_handed);
        let stack = component::<MaxStackSizeImpl>(item, DataComponent::MaxStackSize).unwrap();
        assert_eq!(stack.size, 1);
        let damage = component::<MaxDamageImpl>(item, DataComponent::MaxDamage).unwrap();
        assert_eq!(damage.max_damage, 900);
        let modifiers =
            component::<AttributeModifiersImpl>(item, DataComponent::AttributeModifiers).unwrap();
        let amounts: Vec<f64> = modifiers
            .attribute_modifiers
            .iter()
            .map(|m| m.amount)
            .collect();
        assert!(
            (amounts[0] - 8.0).abs() < 1e-9 && (amounts[1] + 2.8).abs() < 1e-9,
            "{amounts:?}"
        );
    }

    #[test]
    fn vanilla_components_override_the_shortcuts() {
        let item = register_json(
            r#"{
                "id": "probe:gem",
                "durability": 10,
                "components": { "minecraft:max_stack_size": 16, "max_damage": 250 }
            }"#,
        )
        .unwrap();
        let stack = component::<MaxStackSizeImpl>(item, DataComponent::MaxStackSize).unwrap();
        assert_eq!(stack.size, 16);
        let damage = component::<MaxDamageImpl>(item, DataComponent::MaxDamage).unwrap();
        assert_eq!(damage.max_damage, 250);
        assert_eq!(
            item.components
                .iter()
                .filter(|(c, _)| *c == DataComponent::MaxDamage)
                .count(),
            1
        );
    }

    #[test]
    fn json_numbers_fit_float_and_int_fields() {
        use crate::data_component_impl::ToolImpl;
        let item = register_json(
            r#"{
                "id": "probe:pick",
                "components": { "minecraft:tool": {
                    "default_mining_speed": 2,
                    "damage_per_block": 3,
                    "rules": [{ "blocks": "minecraft:stone", "speed": 6.5, "correct_for_drops": true }]
                } }
            }"#,
        )
        .unwrap();
        let tool = component::<ToolImpl>(item, DataComponent::Tool).unwrap();
        assert!((tool.default_mining_speed - 2.0).abs() < f32::EPSILON);
        assert_eq!(tool.damage_per_block, 3);
        assert_eq!(tool.rules.len(), 1);
        assert_eq!(tool.rules[0].speed, Some(6.5));
        assert_eq!(tool.rules[0].correct_for_drops, Some(true));
    }

    #[test]
    fn the_documented_components_load() {
        for json in [
            r#"{"id": "probe:ruby", "durability": 250, "components": {
                "minecraft:rarity": "rare", "minecraft:max_stack_size": 16,
                "minecraft:enchantable": { "value": 10 },
                "minecraft:repairable": { "items": "minecraft:diamond" },
                "minecraft:food": { "nutrition": 4, "saturation": 2.4 },
                "minecraft:consumable": {},
                "minecraft:lore": ["Found in the deep"]
            }}"#,
            r#"{"id": "probe:blade", "durability": 1200,
                "weapon": { "attack_damage": 9.0, "attack_speed": 1.2, "durability_per_hit": 1, "disables_blocking_for": 0 },
                "two_handed": true,
                "components": {
                "minecraft:enchantable": { "value": 10 },
                "minecraft:repairable": { "items": "minecraft:iron_ingot" },
                "minecraft:tool": {
                    "rules": [{ "blocks": "minecraft:cobweb", "speed": 15, "correct_for_drops": true }],
                    "damage_per_block": 2,
                    "can_destroy_blocks_in_creative": false
                }
            }}"#,
        ] {
            if let Err(e) = register_json(json) {
                panic!("{json}: {e}");
            }
        }
    }

    #[test]
    fn bad_files_are_named() {
        for (json, error) in [
            (
                r#"{"id": "probe:a", "components": {"minecraft:nope": 1}}"#,
                "no data component",
            ),
            (
                r#"{"id": "probe:b", "components": {"minecraft:max_damage": "x"}}"#,
                "does not read",
            ),
            (
                r#"{"id": "probe:c", "weapon": {"attack_damage": 3.0, "attack_speed": 0.0}}"#,
                "attack_speed",
            ),
            (r#"{"id": "probe:d", "two_hands": true}"#, "unreadable"),
        ] {
            let e = register_json(json).unwrap_err().to_string();
            assert!(e.contains(error), "{json}: {e}");
        }
    }
}
