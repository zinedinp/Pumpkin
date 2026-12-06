use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::packet::clientbound::play::RECIPE_BOOK_ADD;
use pumpkin_data::recipes::{
    CookingRecipeType, CraftingRecipeTypes, RECIPES_COOKING, RECIPES_CRAFTING, RecipeCategoryTypes,
    RecipeIngredientTypes, RecipeResultStruct,
};
use pumpkin_macros::java_packet;
use pumpkin_util::version::JavaMinecraftVersion;
use std::borrow::Cow;
use std::{collections::HashMap, io::Write};

use crate::codec::item_stack_seralizer::ItemStackTemplateSerializer;
use crate::{ClientPacket, VarInt, WritingError, ser::NetworkWriteExt};

// Recipe Display type IDs
const RECIPE_DISPLAY_SHAPELESS: i32 = 0;
const RECIPE_DISPLAY_SHAPED: i32 = 1;
const RECIPE_DISPLAY_FURNACE: i32 = 2;

// Slot Display base type IDs (26.2)
const SLOT_DISPLAY_EMPTY: u32 = 0;
const SLOT_DISPLAY_ANY_FUEL: u32 = 1;
const SLOT_DISPLAY_ITEM: u32 = 4;
const SLOT_DISPLAY_ITEM_STACK: u32 = 5;
const SLOT_DISPLAY_COMPOSITE: u32 = 10;

const ENTRY_FLAG_NOTIFICATION: u8 = 0x01;
const ENTRY_FLAG_HIGHLIGHT: u8 = 0x02;

// RecipeBookCategory IDs
const CATEGORY_CRAFTING_BUILDING: i32 = 0;
const CATEGORY_CRAFTING_REDSTONE: i32 = 1;
const CATEGORY_CRAFTING_EQUIPMENT: i32 = 2;
const CATEGORY_CRAFTING_MISC: i32 = 3;
const CATEGORY_FURNACE_FOOD: i32 = 4;
const CATEGORY_FURNACE_BLOCKS: i32 = 5;
const CATEGORY_FURNACE_MISC: i32 = 6;
const CATEGORY_BLAST_FURNACE_BLOCKS: i32 = 7;
const CATEGORY_BLAST_FURNACE_MISC: i32 = 8;
const CATEGORY_SMOKER_FOOD: i32 = 9;
const CATEGORY_CAMPFIRE: i32 = 12;

use crate::codec::recipe::DynamicRecipe;

/// Clientbound packet that adds recipes to the client's recipe book.
/// `replace = true` means the client replaces its current recipe list.
#[java_packet(RECIPE_BOOK_ADD)]
pub struct CRecipeBookAdd<'a> {
    pub replace: bool,
    pub dynamic_recipes: &'a [DynamicRecipe],
}

impl<'a> CRecipeBookAdd<'a> {
    #[must_use]
    pub const fn new(replace: bool, dynamic_recipes: &'a [DynamicRecipe]) -> Self {
        Self {
            replace,
            dynamic_recipes,
        }
    }
}

fn write_item_slot_display(
    write: &mut impl Write,
    item: &Item,
    _version: JavaMinecraftVersion,
) -> Result<(), WritingError> {
    write.write_var_int(&VarInt(SLOT_DISPLAY_ITEM as i32))?;
    write.write_var_int(&VarInt(item.id as i32))?;
    Ok(())
}

fn write_item_stack_slot_display(
    write: &mut impl Write,
    item: &Item,
    count: u8,
    version: JavaMinecraftVersion,
) -> Result<(), WritingError> {
    let static_item = Item::from_id(item.id)
        .ok_or_else(|| WritingError::Message(format!("item id {} must exist", item.id)))?;
    let stack = ItemStack::new(count, static_item);
    // A result without an `id` lowers to air, which vanilla rejects as an item stack
    if stack.is_empty() {
        return write_empty_slot_display(write, version);
    }
    write.write_var_int(&VarInt(SLOT_DISPLAY_ITEM_STACK as i32))?;
    ItemStackTemplateSerializer::from(stack).write_with_version(write, &version)
}

fn write_empty_slot_display(
    write: &mut impl Write,
    _version: JavaMinecraftVersion,
) -> Result<(), WritingError> {
    write.write_var_int(&VarInt(SLOT_DISPLAY_EMPTY as i32))?;
    Ok(())
}

fn write_any_fuel_slot_display(
    write: &mut impl Write,
    _version: JavaMinecraftVersion,
) -> Result<(), WritingError> {
    write.write_var_int(&VarInt(SLOT_DISPLAY_ANY_FUEL as i32))?;
    Ok(())
}

fn resolve_item_tag(tag: &str, version: JavaMinecraftVersion) -> Option<Vec<&'static Item>> {
    let tag = tag.strip_prefix('#').unwrap_or(tag);
    let full_tag = if tag.contains(':') {
        Cow::Borrowed(tag)
    } else {
        Cow::Owned(format!("minecraft:{tag}"))
    };

    let item_names =
        pumpkin_data::tag::get_registry_key_tags(version, pumpkin_data::tag::RegistryKey::Item)
            .and_then(|map| map.get(full_tag.as_ref()))
            .map(|t| t.0)
            .or_else(|| {
                pumpkin_data::tag::get_tag_values(
                    pumpkin_data::tag::RegistryKey::Item,
                    full_tag.as_ref(),
                )
            })?;

    let mut items = Vec::new();
    for name in item_names {
        let key = name.strip_prefix("minecraft:").unwrap_or(name);
        if let Some(item) = Item::from_registry_key(key) {
            items.push(item);
        }
    }
    if items.is_empty() { None } else { Some(items) }
}

fn write_ingredient_slot_display(
    write: &mut impl Write,
    ingredient: &RecipeIngredientTypes,
    version: JavaMinecraftVersion,
) -> Result<(), WritingError> {
    match ingredient {
        RecipeIngredientTypes::Simple(id) => {
            let key = id.strip_prefix("minecraft:").unwrap_or(id);
            if let Some(item) = Item::from_registry_key(key) {
                write_item_slot_display(write, item, version)?;
            } else {
                write_empty_slot_display(write, version)?;
            }
        }
        RecipeIngredientTypes::Tagged(tag) => {
            if let Some(items) = resolve_item_tag(tag, version) {
                if items.len() == 1 {
                    write_item_slot_display(write, items[0], version)?;
                } else {
                    write.write_var_int(&VarInt(SLOT_DISPLAY_COMPOSITE as i32))?;
                    write.write_var_int(&VarInt(items.len() as i32))?;
                    for item in &items {
                        write_item_slot_display(write, item, version)?;
                    }
                }
            } else {
                write_empty_slot_display(write, version)?;
            }
        }
        RecipeIngredientTypes::OneOf(ids) => {
            let mut items: Vec<&Item> = Vec::new();
            for id in *ids {
                let key = id.strip_prefix("minecraft:").unwrap_or(id);
                if let Some(item) = Item::from_registry_key(key) {
                    items.push(item);
                }
            }
            if items.is_empty() {
                write_empty_slot_display(write, version)?;
            } else if items.len() == 1 {
                write_item_slot_display(write, items[0], version)?;
            } else {
                write.write_var_int(&VarInt(SLOT_DISPLAY_COMPOSITE as i32))?;
                write.write_var_int(&VarInt(items.len() as i32))?;
                for item in &items {
                    write_item_slot_display(write, item, version)?;
                }
            }
        }
    }
    Ok(())
}

/// Write a single Ingredient as a `HolderSet`<Item> for craftingRequirements.
///
/// Vanilla wire format for `ByteBufCodecs.holderSet(Registries.ITEM)`:
///   VarInt(0)     -> named tag reference (followed by `ResourceLocation`)
///   VarInt(n + 1) -> direct list of n item IDs
fn write_ingredient_holderset(
    write: &mut impl Write,
    ingredient: &RecipeIngredientTypes,
    version: JavaMinecraftVersion,
) -> Result<(), WritingError> {
    match ingredient {
        RecipeIngredientTypes::Simple(id) => {
            let key = id.strip_prefix("minecraft:").unwrap_or(id);
            // 1 item -> VarInt(1 + 1) = VarInt(2)
            write.write_var_int(&VarInt(2))?;
            if let Some(item) = Item::from_registry_key(key) {
                write.write_var_int(&VarInt(item.id as i32))?;
            } else {
                // Non-empty fallback item to prevent client UnsupportedOperationException
                write.write_var_int(&VarInt(0))?;
            }
        }
        RecipeIngredientTypes::Tagged(tag) => {
            if let Some(items) = resolve_item_tag(tag, version) {
                write.write_var_int(&VarInt(items.len() as i32 + 1))?;
                for item in &items {
                    write.write_var_int(&VarInt(item.id as i32))?;
                }
            } else {
                let tag = tag.strip_prefix('#').unwrap_or(tag);
                let full_tag = if tag.contains(':') {
                    tag.to_string()
                } else {
                    format!("minecraft:{tag}")
                };
                write.write_var_int(&VarInt(0))?;
                write.write_string(&full_tag)?;
            }
        }
        RecipeIngredientTypes::OneOf(ids) => {
            let items: Vec<i32> = ids
                .iter()
                .filter_map(|id| {
                    let key = id.strip_prefix("minecraft:").unwrap_or(id);
                    Item::from_registry_key(key).map(|item| item.id as i32)
                })
                .collect();
            if items.is_empty() {
                write.write_var_int(&VarInt(2))?;
                write.write_var_int(&VarInt(0))?;
            } else {
                write.write_var_int(&VarInt(items.len() as i32 + 1))?;
                for id in &items {
                    write.write_var_int(&VarInt(*id))?;
                }
            }
        }
    }
    Ok(())
}

/// Write the `craftingRequirements: Option<List<Ingredient>>` field (present).
fn write_crafting_requirements(
    write: &mut impl Write,
    slots: &[&RecipeIngredientTypes],
    version: JavaMinecraftVersion,
) -> Result<(), WritingError> {
    write.write_bool(true)?; // present
    write.write_var_int(&VarInt(slots.len() as i32))?;
    for slot in slots {
        write_ingredient_holderset(write, slot, version)?;
    }
    Ok(())
}

fn write_result_slot_display(
    write: &mut impl Write,
    result: &RecipeResultStruct,
    version: JavaMinecraftVersion,
) -> Result<(), WritingError> {
    let key = result.id.strip_prefix("minecraft:").unwrap_or(result.id);
    if let Some(item) = Item::from_registry_key(key) {
        write_item_stack_slot_display(write, item, result.count, version)?;
    } else {
        write_empty_slot_display(write, version)?;
    }
    Ok(())
}

fn write_optional_var_int(write: &mut impl Write, value: Option<i32>) -> Result<(), WritingError> {
    let encoded = value.map_or(Ok(0), |v| {
        v.checked_add(1)
            .ok_or_else(|| WritingError::Message(format!("group id {v} overflow")))
    })?;
    write.write_var_int(&VarInt(encoded))?;
    Ok(())
}
const fn entry_flags(replace: bool, notification: bool, highlight: bool) -> u8 {
    if replace {
        return 0;
    }

    (if notification {
        ENTRY_FLAG_NOTIFICATION
    } else {
        0
    }) | (if highlight { ENTRY_FLAG_HIGHLIGHT } else { 0 })
}

const fn crafting_category(cat: &RecipeCategoryTypes) -> i32 {
    match cat {
        RecipeCategoryTypes::Equipment => CATEGORY_CRAFTING_EQUIPMENT,
        RecipeCategoryTypes::Building | RecipeCategoryTypes::Blocks => CATEGORY_CRAFTING_BUILDING,
        RecipeCategoryTypes::Restone => CATEGORY_CRAFTING_REDSTONE,
        RecipeCategoryTypes::Food | RecipeCategoryTypes::Misc => CATEGORY_CRAFTING_MISC,
    }
}

/// What of a recipe to write: a whole `RecipeDisplayEntry` with its flags
/// byte, or only its `RecipeDisplay` (`ClientboundPlaceGhostRecipePacket`).
#[derive(Clone, Copy)]
enum Part {
    Entry {
        display_id: i32,
        group_id: Option<i32>,
        flags: u8,
    },
    Display,
}

impl Part {
    /// The entry's `RecipeDisplayId`; a lone display has none.
    fn write_id(self, write: &mut impl Write) -> Result<(), WritingError> {
        match self {
            Self::Entry { display_id, .. } => write.write_var_int(&VarInt(display_id)),
            Self::Display => Ok(()),
        }
    }
}

/// Write a single `RecipeDisplayEntry` + flags byte.
/// Returns `Ok(true)` if written, `Ok(false)` if skipped (special recipe).
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
fn write_entry(
    write: &mut impl Write,
    part: Part,
    version: JavaMinecraftVersion,
    crafting_table: &Item,
    furnace: &Item,
    blast_furnace: &Item,
    smoker: &Item,
    campfire: &Item,
    crafting_recipe: Option<&CraftingRecipeTypes>,
    cooking_recipe: Option<(&CookingRecipeType, i32)>,
) -> Result<bool, WritingError> {
    if let Some(recipe) = crafting_recipe {
        match recipe {
            CraftingRecipeTypes::CraftingShaped {
                category,
                pattern,
                key,
                result,
                ..
            } => {
                // Compute width and height from pattern
                let height = pattern.len() as i32;
                let width = pattern.first().map_or(0, |r| r.len()) as i32;

                part.write_id(write)?;
                // RecipeDisplay type = shaped (1)
                write.write_var_int(&VarInt(RECIPE_DISPLAY_SHAPED))?;
                // width, height
                write.write_var_int(&VarInt(width))?;
                write.write_var_int(&VarInt(height))?;
                // ingredients: flat list, row by row
                write.write_var_int(&VarInt(width * height))?;
                for row in *pattern {
                    for ch in row.chars() {
                        if ch == ' ' {
                            write_empty_slot_display(write, version)?;
                        } else if let Some((_, ingredient)) = key.iter().find(|(k, _)| *k == ch) {
                            write_ingredient_slot_display(write, ingredient, version)?;
                        } else {
                            write_empty_slot_display(write, version)?;
                        }
                    }
                }
                // result
                write_result_slot_display(write, result, version)?;
                // craftingStation
                write_item_slot_display(write, crafting_table, version)?;
                let Part::Entry {
                    group_id, flags, ..
                } = part
                else {
                    return Ok(true);
                };
                // group: OptionalVarInt
                write_optional_var_int(write, group_id)?;
                // category
                write.write_var_int(&VarInt(crafting_category(category)))?;
                // craftingRequirements: one HolderSet per non-empty grid slot
                // (Ingredient cannot be empty, so empty slots must be excluded)
                {
                    let mut slots: Vec<&RecipeIngredientTypes> = Vec::new();
                    for row in *pattern {
                        for ch in row.chars() {
                            if ch != ' '
                                && let Some((_, ing)) = key.iter().find(|(k, _)| *k == ch)
                            {
                                slots.push(ing);
                            }
                        }
                    }
                    write_crafting_requirements(write, &slots, version)?;
                };
                write.write_u8(flags)?;
            }
            CraftingRecipeTypes::CraftingShapeless {
                category,
                ingredients,
                result,
                ..
            } => {
                part.write_id(write)?;
                // RecipeDisplay type = shapeless (0)
                write.write_var_int(&VarInt(RECIPE_DISPLAY_SHAPELESS))?;
                // ingredients list
                write.write_var_int(&VarInt(ingredients.len() as i32))?;
                for ing in *ingredients {
                    write_ingredient_slot_display(write, ing, version)?;
                }
                // result
                write_result_slot_display(write, result, version)?;
                // craftingStation
                write_item_slot_display(write, crafting_table, version)?;
                let Part::Entry {
                    group_id, flags, ..
                } = part
                else {
                    return Ok(true);
                };
                // group: OptionalVarInt
                write_optional_var_int(write, group_id)?;
                // category
                write.write_var_int(&VarInt(crafting_category(category)))?;
                // craftingRequirements: one HolderSet per ingredient
                {
                    let slots: Vec<&RecipeIngredientTypes> = ingredients.iter().collect();
                    write_crafting_requirements(write, &slots, version)?;
                };
                write.write_u8(flags)?;
            }
            CraftingRecipeTypes::CraftingTransmute {
                category,
                input,
                material,
                result,
                ..
            } => {
                // Transmute shown as shapeless with 2 ingredients
                part.write_id(write)?;
                write.write_var_int(&VarInt(RECIPE_DISPLAY_SHAPELESS))?;
                // 2 ingredients
                write.write_var_int(&VarInt(2))?;
                write_ingredient_slot_display(write, input, version)?;
                write_ingredient_slot_display(write, material, version)?;
                write_result_slot_display(write, result, version)?;
                write_item_slot_display(write, crafting_table, version)?;
                let Part::Entry {
                    group_id, flags, ..
                } = part
                else {
                    return Ok(true);
                };
                write_optional_var_int(write, group_id)?;
                write.write_var_int(&VarInt(crafting_category(category)))?;
                // craftingRequirements: input + material
                write_crafting_requirements(write, &[input, material], version)?;
                write.write_u8(flags)?;
            }
            // Skip special/decorated_pot recipes as they have no useful display
            CraftingRecipeTypes::CraftingDecoratedPot { .. }
            | CraftingRecipeTypes::CraftingSpecial(_) => {
                return Ok(false);
            }
        }
        return Ok(true);
    }

    if let Some((recipe, book_category)) = cooking_recipe {
        let (cooking, station) = match recipe {
            CookingRecipeType::Smelting(r) => (r, furnace),
            CookingRecipeType::Blasting(r) => (r, blast_furnace),
            CookingRecipeType::Smoking(r) => (r, smoker),
            CookingRecipeType::CampfireCooking(r) => (r, campfire),
        };

        part.write_id(write)?;
        // RecipeDisplay type = furnace (2)
        write.write_var_int(&VarInt(RECIPE_DISPLAY_FURNACE))?;
        // ingredient
        write_ingredient_slot_display(write, &cooking.ingredient, version)?;
        // fuel: AnyFuel
        write_any_fuel_slot_display(write, version)?;
        // result
        write_result_slot_display(write, &cooking.result, version)?;
        // craftingStation
        write_item_slot_display(write, station, version)?;
        // duration
        write.write_var_int(&VarInt(cooking.cookingtime))?;
        // experience
        write.write_f32_be(cooking.experience)?;
        let Part::Entry {
            group_id, flags, ..
        } = part
        else {
            return Ok(true);
        };
        // group: OptionalVarInt
        write_optional_var_int(write, group_id)?;
        // category
        write.write_var_int(&VarInt(book_category))?;
        // craftingRequirements: the single ingredient
        write_crafting_requirements(write, &[&cooking.ingredient], version)?;
        write.write_u8(flags)?;
        return Ok(true);
    }

    Ok(false)
}

#[allow(clippy::too_many_lines)]
impl ClientPacket for CRecipeBookAdd<'_> {
    fn write_packet_data(
        &self,
        write: impl Write,
        version: &JavaMinecraftVersion,
    ) -> Result<(), WritingError> {
        let mut write = write;

        // Station items (these IDs are stable across all versions we support)
        let crafting_table = Item::from_registry_key("crafting_table")
            .ok_or_else(|| WritingError::Message("crafting_table item must exist".into()))?;
        let furnace = Item::from_registry_key("furnace")
            .ok_or_else(|| WritingError::Message("furnace item must exist".into()))?;
        let blast_furnace = Item::from_registry_key("blast_furnace")
            .ok_or_else(|| WritingError::Message("blast_furnace item must exist".into()))?;
        let smoker = Item::from_registry_key("smoker")
            .ok_or_else(|| WritingError::Message("smoker item must exist".into()))?;
        let campfire = Item::from_registry_key("campfire")
            .ok_or_else(|| WritingError::Message("campfire item must exist".into()))?;

        // First pass - count and skip CraftingSpecial and CraftingDecoratedPot entries.
        let crafting_count: usize = RECIPES_CRAFTING
            .iter()
            .filter(|r| {
                !matches!(
                    r,
                    CraftingRecipeTypes::CraftingSpecial(_)
                        | CraftingRecipeTypes::CraftingDecoratedPot { .. }
                )
            })
            .count();
        let dynamic_count = self
            .dynamic_recipes
            .iter()
            .filter(|r| matches!(r, DynamicRecipe::Crafting(_) | DynamicRecipe::Cooking(_)))
            .count();
        let total = crafting_count + RECIPES_COOKING.len() + dynamic_count;

        // Entry count (VarInt)
        write.write_var_int(&VarInt(total as i32))?;

        let mut display_id: i32 = 0;
        let mut group_ids: HashMap<Cow<'_, str>, i32> = HashMap::new();
        let mut next_group_id: i32 = 0;
        let highlight = !self.replace;

        // Write crafting recipes
        for recipe in RECIPES_CRAFTING {
            let (group, notification) = match recipe {
                CraftingRecipeTypes::CraftingShaped {
                    group,
                    show_notification,
                    ..
                } => (group.map(Cow::Borrowed), *show_notification),
                CraftingRecipeTypes::CraftingShapeless { group, .. }
                | CraftingRecipeTypes::CraftingTransmute { group, .. } => {
                    (group.map(Cow::Borrowed), true)
                }
                CraftingRecipeTypes::CraftingDecoratedPot { .. }
                | CraftingRecipeTypes::CraftingSpecial(_) => (None, true),
            };
            let group_id = resolve_group_id_owned(&mut group_ids, &mut next_group_id, group);
            let flags = entry_flags(self.replace, notification, highlight);
            let written = write_entry(
                &mut write,
                Part::Entry {
                    display_id,
                    group_id,
                    flags,
                },
                *version,
                crafting_table,
                furnace,
                blast_furnace,
                smoker,
                campfire,
                Some(recipe),
                None,
            )?;
            if written {
                display_id += 1;
            }
        }

        // Write cooking recipes
        for recipe in RECIPES_COOKING {
            let (book_category, group) = match recipe {
                CookingRecipeType::Smelting(r) => (
                    match r.category {
                        RecipeCategoryTypes::Food => CATEGORY_FURNACE_FOOD,
                        RecipeCategoryTypes::Blocks => CATEGORY_FURNACE_BLOCKS,
                        _ => CATEGORY_FURNACE_MISC,
                    },
                    r.group,
                ),
                CookingRecipeType::Blasting(r) => (
                    match r.category {
                        RecipeCategoryTypes::Blocks => CATEGORY_BLAST_FURNACE_BLOCKS,
                        _ => CATEGORY_BLAST_FURNACE_MISC,
                    },
                    r.group,
                ),
                CookingRecipeType::Smoking(r) => (CATEGORY_SMOKER_FOOD, r.group),
                CookingRecipeType::CampfireCooking(r) => (CATEGORY_CAMPFIRE, r.group),
            };
            let group_id = resolve_group_id_owned(
                &mut group_ids,
                &mut next_group_id,
                group.map(Cow::Borrowed),
            );
            let flags = entry_flags(self.replace, true, highlight);
            write_entry(
                &mut write,
                Part::Entry {
                    display_id,
                    group_id,
                    flags,
                },
                *version,
                crafting_table,
                furnace,
                blast_furnace,
                smoker,
                campfire,
                None,
                Some((recipe, book_category)),
            )?;
            display_id += 1;
        }

        // Write dynamic recipes
        for recipe in self.dynamic_recipes {
            match recipe {
                DynamicRecipe::Crafting(crafting) => {
                    let (group, flags) = match crafting {
                        crate::codec::recipe::OwnedCraftingRecipe::Shaped {
                            group,
                            show_notification,
                            ..
                        } => (
                            group.as_deref().map(Cow::Borrowed),
                            entry_flags(self.replace, *show_notification, highlight),
                        ),
                        crate::codec::recipe::OwnedCraftingRecipe::Shapeless { group, .. } => (
                            group.as_deref().map(Cow::Borrowed),
                            entry_flags(self.replace, true, highlight),
                        ),
                    };
                    let group_id =
                        resolve_group_id_owned(&mut group_ids, &mut next_group_id, group);
                    write_dynamic_crafting_entry(
                        &mut write,
                        Part::Entry {
                            display_id,
                            group_id,
                            flags,
                        },
                        *version,
                        crafting_table,
                        crafting,
                    )?;
                }
                DynamicRecipe::Cooking(cooking) => {
                    let (book_category, group, owned_cooking) = match cooking {
                        crate::codec::recipe::OwnedCookingRecipeType::Smelting(r) => (
                            match r.category {
                                RecipeCategoryTypes::Food => CATEGORY_FURNACE_FOOD,
                                RecipeCategoryTypes::Blocks => CATEGORY_FURNACE_BLOCKS,
                                _ => CATEGORY_FURNACE_MISC,
                            },
                            r.group.as_deref().map(Cow::Borrowed),
                            r,
                        ),
                        crate::codec::recipe::OwnedCookingRecipeType::Blasting(r) => (
                            match r.category {
                                RecipeCategoryTypes::Blocks => CATEGORY_BLAST_FURNACE_BLOCKS,
                                _ => CATEGORY_BLAST_FURNACE_MISC,
                            },
                            r.group.as_deref().map(Cow::Borrowed),
                            r,
                        ),
                        crate::codec::recipe::OwnedCookingRecipeType::Smoking(r) => (
                            CATEGORY_SMOKER_FOOD,
                            r.group.as_deref().map(Cow::Borrowed),
                            r,
                        ),
                        crate::codec::recipe::OwnedCookingRecipeType::CampfireCooking(r) => {
                            (CATEGORY_CAMPFIRE, r.group.as_deref().map(Cow::Borrowed), r)
                        }
                    };
                    let station = match cooking {
                        crate::codec::recipe::OwnedCookingRecipeType::Smelting(_) => furnace,
                        crate::codec::recipe::OwnedCookingRecipeType::Blasting(_) => blast_furnace,
                        crate::codec::recipe::OwnedCookingRecipeType::Smoking(_) => smoker,
                        crate::codec::recipe::OwnedCookingRecipeType::CampfireCooking(_) => {
                            campfire
                        }
                    };

                    let group_id =
                        resolve_group_id_owned(&mut group_ids, &mut next_group_id, group);
                    let flags = entry_flags(self.replace, true, highlight);
                    write_dynamic_cooking_entry(
                        &mut write,
                        Part::Entry {
                            display_id,
                            group_id,
                            flags,
                        },
                        *version,
                        station,
                        owned_cooking,
                        book_category,
                    )?;
                }
                DynamicRecipe::Brewing(_)
                | DynamicRecipe::Stonecutting(_)
                | DynamicRecipe::SmithingTransform(_)
                | DynamicRecipe::SmithingTrim(_)
                | DynamicRecipe::SpecialCrafting(_) => {
                    // Non-crafting/cooking recipes are not displayed in the recipe book
                    continue;
                }
            }
            display_id += 1;
        }

        // replace flag
        write.write_bool(self.replace)?;
        Ok(())
    }
}

fn resolve_group_id_owned<'a>(
    group_ids: &mut HashMap<Cow<'a, str>, i32>,
    next_group_id: &mut i32,
    group: Option<Cow<'a, str>>,
) -> Option<i32> {
    let key = group?;
    Some(*group_ids.entry(key).or_insert_with(|| {
        let id = *next_group_id;
        *next_group_id += 1;
        id
    }))
}

fn write_dynamic_ingredient_slot_display(
    write: &mut impl Write,
    ingredient: &crate::codec::recipe::OwnedRecipeIngredient,
    version: JavaMinecraftVersion,
) -> Result<(), WritingError> {
    match ingredient {
        crate::codec::recipe::OwnedRecipeIngredient::Simple(id) => {
            let key = id.strip_prefix("minecraft:").unwrap_or(id);
            if let Some(item) = Item::from_registry_key(key) {
                write_item_slot_display(write, item, version)?;
            } else {
                write_empty_slot_display(write, version)?;
            }
        }
        crate::codec::recipe::OwnedRecipeIngredient::Tagged(tag) => {
            if let Some(items) = resolve_item_tag(tag, version) {
                if items.len() == 1 {
                    write_item_slot_display(write, items[0], version)?;
                } else {
                    write.write_var_int(&VarInt(SLOT_DISPLAY_COMPOSITE as i32))?;
                    write.write_var_int(&VarInt(items.len() as i32))?;
                    for item in &items {
                        write_item_slot_display(write, item, version)?;
                    }
                }
            } else {
                write_empty_slot_display(write, version)?;
            }
        }
        crate::codec::recipe::OwnedRecipeIngredient::OneOf(ids) => {
            let items: Vec<&Item> = ids
                .iter()
                .filter_map(|id| {
                    let key = id.strip_prefix("minecraft:").unwrap_or(id);
                    Item::from_registry_key(key)
                })
                .collect();

            if items.is_empty() {
                write_empty_slot_display(write, version)?;
            } else if items.len() == 1 {
                write_item_slot_display(write, items[0], version)?;
            } else {
                write.write_var_int(&VarInt(SLOT_DISPLAY_COMPOSITE as i32))?;
                write.write_var_int(&VarInt(items.len() as i32))?;
                for item in &items {
                    write_item_slot_display(write, item, version)?;
                }
            }
        }
    }
    Ok(())
}

fn write_dynamic_ingredient_holderset(
    write: &mut impl Write,
    ingredient: &crate::codec::recipe::OwnedRecipeIngredient,
    version: JavaMinecraftVersion,
) -> Result<(), WritingError> {
    match ingredient {
        crate::codec::recipe::OwnedRecipeIngredient::Simple(id) => {
            let key = id.strip_prefix("minecraft:").unwrap_or(id);
            write.write_var_int(&VarInt(2))?;
            if let Some(item) = Item::from_registry_key(key) {
                write.write_var_int(&VarInt(item.id as i32))?;
            } else {
                write.write_var_int(&VarInt(0))?;
            }
        }
        crate::codec::recipe::OwnedRecipeIngredient::Tagged(tag) => {
            if let Some(items) = resolve_item_tag(tag, version) {
                write.write_var_int(&VarInt(items.len() as i32 + 1))?;
                for item in &items {
                    write.write_var_int(&VarInt(item.id as i32))?;
                }
            } else {
                let tag = tag.strip_prefix('#').unwrap_or(tag);
                let full_tag = if tag.contains(':') {
                    tag.to_string()
                } else {
                    format!("minecraft:{tag}")
                };
                write.write_var_int(&VarInt(0))?;
                write.write_string(&full_tag)?;
            }
        }
        crate::codec::recipe::OwnedRecipeIngredient::OneOf(ids) => {
            let items: Vec<i32> = ids
                .iter()
                .filter_map(|id| {
                    let key = id.strip_prefix("minecraft:").unwrap_or(id);
                    Item::from_registry_key(key).map(|item| item.id as i32)
                })
                .collect();
            if items.is_empty() {
                write.write_var_int(&VarInt(2))?;
                write.write_var_int(&VarInt(0))?;
            } else {
                write.write_var_int(&VarInt(items.len() as i32 + 1))?;
                for id in &items {
                    write.write_var_int(&VarInt(*id))?;
                }
            }
        }
    }
    Ok(())
}

fn write_dynamic_result_slot_display(
    write: &mut impl Write,
    result: &crate::codec::recipe::OwnedRecipeResult,
    version: JavaMinecraftVersion,
) -> Result<(), WritingError> {
    let key = result
        .item_id
        .strip_prefix("minecraft:")
        .unwrap_or(&result.item_id);
    if let Some(item) = Item::from_registry_key(key) {
        write_item_stack_slot_display(write, item, result.count, version)?;
    } else {
        write_empty_slot_display(write, version)?;
    }
    Ok(())
}

fn write_dynamic_crafting_entry(
    write: &mut impl Write,
    part: Part,
    version: JavaMinecraftVersion,
    crafting_table: &Item,
    recipe: &crate::codec::recipe::OwnedCraftingRecipe,
) -> Result<(), WritingError> {
    match recipe {
        crate::codec::recipe::OwnedCraftingRecipe::Shaped {
            category,
            pattern,
            key,
            result,
            ..
        } => {
            let height = pattern.len() as i32;
            let width = pattern.first().map_or(0, String::len) as i32;

            part.write_id(write)?;
            write.write_var_int(&VarInt(RECIPE_DISPLAY_SHAPED))?;
            write.write_var_int(&VarInt(width))?;
            write.write_var_int(&VarInt(height))?;
            write.write_var_int(&VarInt(width * height))?;
            for row in pattern {
                for ch in row.chars() {
                    if ch == ' ' {
                        write_empty_slot_display(write, version)?;
                    } else if let Some((_, ingredient)) = key.iter().find(|(k, _)| *k == ch) {
                        write_dynamic_ingredient_slot_display(write, ingredient, version)?;
                    } else {
                        write_empty_slot_display(write, version)?;
                    }
                }
            }
            write_dynamic_result_slot_display(write, result, version)?;
            write_item_slot_display(write, crafting_table, version)?;
            let Part::Entry {
                group_id, flags, ..
            } = part
            else {
                return Ok(());
            };
            write_optional_var_int(write, group_id)?;
            write.write_var_int(&VarInt(crafting_category(category)))?;

            let mut slots: Vec<&crate::codec::recipe::OwnedRecipeIngredient> = Vec::new();
            for row in pattern {
                for ch in row.chars() {
                    if ch != ' '
                        && let Some((_, ing)) = key.iter().find(|(k, _)| *k == ch)
                    {
                        slots.push(ing);
                    }
                }
            }
            write.write_bool(true)?; // present
            write.write_var_int(&VarInt(slots.len() as i32))?;
            for ing in slots {
                write_dynamic_ingredient_holderset(write, ing, version)?;
            }
            write.write_u8(flags)?;
        }
        crate::codec::recipe::OwnedCraftingRecipe::Shapeless {
            category,
            ingredients,
            result,
            ..
        } => {
            part.write_id(write)?;
            write.write_var_int(&VarInt(RECIPE_DISPLAY_SHAPELESS))?;
            write.write_var_int(&VarInt(ingredients.len() as i32))?;
            for ing in ingredients {
                write_dynamic_ingredient_slot_display(write, ing, version)?;
            }
            write_dynamic_result_slot_display(write, result, version)?;
            write_item_slot_display(write, crafting_table, version)?;
            let Part::Entry {
                group_id, flags, ..
            } = part
            else {
                return Ok(());
            };
            write_optional_var_int(write, group_id)?;
            write.write_var_int(&VarInt(crafting_category(category)))?;

            write.write_bool(true)?;
            write.write_var_int(&VarInt(ingredients.len() as i32))?;
            for ing in ingredients {
                write_dynamic_ingredient_holderset(write, ing, version)?;
            }
            write.write_u8(flags)?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_dynamic_cooking_entry(
    write: &mut impl Write,
    part: Part,
    version: JavaMinecraftVersion,
    station: &Item,
    cooking: &crate::codec::recipe::OwnedCookingRecipe,
    book_category: i32,
) -> Result<(), WritingError> {
    part.write_id(write)?;
    write.write_var_int(&VarInt(RECIPE_DISPLAY_FURNACE))?;
    write_dynamic_ingredient_slot_display(write, &cooking.ingredient, version)?;
    write_any_fuel_slot_display(write, version)?;
    write_dynamic_result_slot_display(write, &cooking.result, version)?;
    write_item_slot_display(write, station, version)?;
    write.write_var_int(&VarInt(cooking.cooking_time))?;
    write.write_f32_be(cooking.experience)?;
    let Part::Entry {
        group_id, flags, ..
    } = part
    else {
        return Ok(());
    };
    write_optional_var_int(write, group_id)?;
    write.write_var_int(&VarInt(book_category))?;
    write.write_bool(true)?;
    write.write_var_int(&VarInt(1))?;
    write_dynamic_ingredient_holderset(write, &cooking.ingredient, version)?;
    write.write_u8(flags)?;
    Ok(())
}

/// `ClientboundUpdateRecipesPacket`: the item sets furnaces and smithing
/// tables accept, and the stonecutter's recipes, the vanilla ones then
/// `dynamic_recipes`'.
#[java_packet(pumpkin_data::packet::clientbound::play::UPDATE_RECIPES)]
pub struct CUpdateRecipeSets<'a> {
    pub dynamic_recipes: &'a [DynamicRecipe],
}

/// The items `ingredient` accepts.
fn ingredient_items(
    ingredient: &RecipeIngredientTypes,
    version: JavaMinecraftVersion,
) -> Vec<&'static Item> {
    let by_key = |id: &str| Item::from_registry_key(id.strip_prefix("minecraft:").unwrap_or(id));
    match ingredient {
        RecipeIngredientTypes::Simple(id) => by_key(id).into_iter().collect(),
        RecipeIngredientTypes::Tagged(tag) => resolve_item_tag(tag, version).unwrap_or_default(),
        RecipeIngredientTypes::OneOf(ids) => ids.iter().filter_map(|id| by_key(id)).collect(),
    }
}

/// [`ingredient_items`] of a dynamic recipe's ingredient.
fn dynamic_ingredient_items(
    ingredient: &crate::codec::recipe::OwnedRecipeIngredient,
    version: JavaMinecraftVersion,
) -> Vec<&'static Item> {
    use crate::codec::recipe::OwnedRecipeIngredient;
    let by_key = |id: &str| Item::from_registry_key(id.strip_prefix("minecraft:").unwrap_or(id));
    match ingredient {
        OwnedRecipeIngredient::Simple(id) => by_key(id).into_iter().collect(),
        OwnedRecipeIngredient::Tagged(tag) => resolve_item_tag(tag, version).unwrap_or_default(),
        OwnedRecipeIngredient::OneOf(ids) => ids.iter().filter_map(|id| by_key(id)).collect(),
    }
}

impl CUpdateRecipeSets<'_> {
    /// `RecipeManager.finalizeRecipeLoading`'s property sets, by name.
    fn property_sets(&self, version: JavaMinecraftVersion) -> Vec<(&'static str, Vec<i32>)> {
        use crate::codec::recipe::OwnedCookingRecipeType;
        use pumpkin_data::recipes::{RECIPES_SMITHING_TRANSFORM, RECIPES_SMITHING_TRIM};
        const NAMES: [&str; 7] = [
            "minecraft:furnace_input",
            "minecraft:blast_furnace_input",
            "minecraft:smoker_input",
            "minecraft:campfire_input",
            "minecraft:smithing_base",
            "minecraft:smithing_template",
            "minecraft:smithing_addition",
        ];
        let mut sets: [Vec<i32>; 7] = Default::default();
        let mut add = |set: usize, items: Vec<&'static Item>| {
            for item in items {
                let id = i32::from(item.id);
                if !sets[set].contains(&id) {
                    sets[set].push(id);
                }
            }
        };
        for recipe in RECIPES_COOKING {
            let (set, r) = match recipe {
                CookingRecipeType::Smelting(r) => (0, r),
                CookingRecipeType::Blasting(r) => (1, r),
                CookingRecipeType::Smoking(r) => (2, r),
                CookingRecipeType::CampfireCooking(r) => (3, r),
            };
            add(set, ingredient_items(&r.ingredient, version));
        }
        for r in RECIPES_SMITHING_TRANSFORM {
            add(4, ingredient_items(&r.base, version));
            add(5, ingredient_items(&r.template, version));
            add(6, ingredient_items(&r.addition, version));
        }
        for r in RECIPES_SMITHING_TRIM {
            add(4, ingredient_items(&r.base, version));
            add(5, ingredient_items(&r.template, version));
            add(6, ingredient_items(&r.addition, version));
        }
        for recipe in self.dynamic_recipes {
            match recipe {
                DynamicRecipe::Cooking(cooking) => {
                    let (set, r) = match cooking {
                        OwnedCookingRecipeType::Smelting(r) => (0, r),
                        OwnedCookingRecipeType::Blasting(r) => (1, r),
                        OwnedCookingRecipeType::Smoking(r) => (2, r),
                        OwnedCookingRecipeType::CampfireCooking(r) => (3, r),
                    };
                    add(set, dynamic_ingredient_items(&r.ingredient, version));
                }
                DynamicRecipe::SmithingTransform(r) => {
                    add(4, dynamic_ingredient_items(&r.base, version));
                    add(5, dynamic_ingredient_items(&r.template, version));
                    add(6, dynamic_ingredient_items(&r.addition, version));
                }
                DynamicRecipe::SmithingTrim(r) => {
                    add(4, dynamic_ingredient_items(&r.base, version));
                    add(5, dynamic_ingredient_items(&r.template, version));
                    add(6, dynamic_ingredient_items(&r.addition, version));
                }
                _ => {}
            }
        }
        NAMES.into_iter().zip(sets).collect()
    }
}

impl ClientPacket for CUpdateRecipeSets<'_> {
    fn write_packet_data(
        &self,
        mut write: impl Write,
        version: &JavaMinecraftVersion,
    ) -> Result<(), WritingError> {
        let sets = self.property_sets(*version);
        write.write_var_int(&VarInt(sets.len() as i32))?;
        for (name, items) in sets {
            write.write_string(name)?;
            write.write_var_int(&VarInt(items.len() as i32))?;
            for id in items {
                write.write_var_int(&VarInt(id))?;
            }
        }
        // `SelectableRecipe.SingleInputSet`: each recipe's input and result.
        let dynamic: Vec<_> = self
            .dynamic_recipes
            .iter()
            .filter_map(|r| match r {
                DynamicRecipe::Stonecutting(r) => Some(r),
                _ => None,
            })
            .collect();
        let vanilla = pumpkin_data::recipes::RECIPES_STONECUTTING;
        write.write_var_int(&VarInt((vanilla.len() + dynamic.len()) as i32))?;
        for recipe in vanilla {
            write_ingredient_holderset(&mut write, &recipe.ingredient, *version)?;
            write_result_slot_display(&mut write, &recipe.result, *version)?;
        }
        for recipe in dynamic {
            write_dynamic_ingredient_holderset(&mut write, &recipe.ingredient, *version)?;
            write_dynamic_result_slot_display(&mut write, &recipe.result, *version)?;
        }
        Ok(())
    }
}

/// A recipe whose `RecipeDisplay` alone is sent: the ghost of
/// [`super::CPlaceGhostRecipeDisplay`].
#[derive(Clone, Copy)]
pub enum GhostRecipe<'a> {
    Crafting(&'a CraftingRecipeTypes),
    Cooking(&'a CookingRecipeType),
    DynamicCrafting(&'a crate::codec::recipe::OwnedCraftingRecipe),
    DynamicCooking(&'a crate::codec::recipe::OwnedCookingRecipeType),
}

/// The station item `key` (`crafting_table`, `furnace`...).
fn station(key: &str) -> Result<&'static Item, WritingError> {
    Item::from_registry_key(key)
        .ok_or_else(|| WritingError::Message(format!("{key} item must exist")))
}

/// Writes `recipe`'s `RecipeDisplay` as the recipe book shows it.
pub fn write_recipe_display(
    write: &mut impl Write,
    version: JavaMinecraftVersion,
    recipe: GhostRecipe<'_>,
) -> Result<(), WritingError> {
    use crate::codec::recipe::OwnedCookingRecipeType;
    let crafting_table = station("crafting_table")?;
    match recipe {
        GhostRecipe::Crafting(crafting) => {
            let (furnace, campfire) = (station("furnace")?, station("campfire")?);
            write_entry(
                write,
                Part::Display,
                version,
                crafting_table,
                furnace,
                furnace,
                furnace,
                campfire,
                Some(crafting),
                None,
            )?;
        }
        GhostRecipe::Cooking(cooking) => {
            write_entry(
                write,
                Part::Display,
                version,
                crafting_table,
                station("furnace")?,
                station("blast_furnace")?,
                station("smoker")?,
                station("campfire")?,
                None,
                Some((cooking, 0)),
            )?;
        }
        GhostRecipe::DynamicCrafting(crafting) => {
            write_dynamic_crafting_entry(write, Part::Display, version, crafting_table, crafting)?;
        }
        GhostRecipe::DynamicCooking(cooking) => {
            let (key, inner) = match cooking {
                OwnedCookingRecipeType::Smelting(r) => ("furnace", r),
                OwnedCookingRecipeType::Blasting(r) => ("blast_furnace", r),
                OwnedCookingRecipeType::Smoking(r) => ("smoker", r),
                OwnedCookingRecipeType::CampfireCooking(r) => ("campfire", r),
            };
            write_dynamic_cooking_entry(write, Part::Display, version, station(key)?, inner, 0)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipe_sets_hold_furnace_inputs_and_stonecutter_recipes() {
        let version = JavaMinecraftVersion::V_26_3;
        let packet = CUpdateRecipeSets {
            dynamic_recipes: &[],
        };
        let sets = packet.property_sets(version);
        let furnace = &sets
            .iter()
            .find(|(n, _)| *n == "minecraft:furnace_input")
            .unwrap()
            .1;
        let iron_ore = Item::from_registry_key("iron_ore").unwrap();
        assert!(furnace.contains(&i32::from(iron_ore.id)));
        let template = &sets
            .iter()
            .find(|(n, _)| *n == "minecraft:smithing_template")
            .unwrap()
            .1;
        let upgrade = Item::from_registry_key("netherite_upgrade_smithing_template").unwrap();
        assert!(template.contains(&i32::from(upgrade.id)));
        let mut bytes = Vec::new();
        packet.write_packet_data(&mut bytes, &version).unwrap();
        assert_eq!(bytes[0], 7, "seven sets");
    }

    #[test]
    fn a_ghost_is_the_entry_without_id_and_book_data() {
        let recipe = RECIPES_CRAFTING
            .iter()
            .find(|r| matches!(r, CraftingRecipeTypes::CraftingShaped { .. }))
            .unwrap();
        let version = JavaMinecraftVersion::V_26_3;
        let mut ghost = Vec::new();
        write_recipe_display(&mut ghost, version, GhostRecipe::Crafting(recipe)).unwrap();
        let mut entry = Vec::new();
        let table = station("crafting_table").unwrap();
        let part = Part::Entry {
            display_id: 5,
            group_id: None,
            flags: 0,
        };
        write_entry(
            &mut entry,
            part,
            version,
            table,
            table,
            table,
            table,
            table,
            Some(recipe),
            None,
        )
        .unwrap();
        assert_eq!(entry[0], 5, "the id leads the entry");
        assert_eq!(&entry[1..=ghost.len()], ghost.as_slice());
        assert_eq!(ghost[0], RECIPE_DISPLAY_SHAPED as u8);
    }

    #[test]
    fn air_result_writes_the_empty_slot_display() {
        let result = RecipeResultStruct {
            id: "minecraft:air",
            count: 1,
            components: &[],
        };
        for version in [JavaMinecraftVersion::V_1_21_2, JavaMinecraftVersion::V_26_3] {
            let mut bytes = Vec::new();
            write_result_slot_display(&mut bytes, &result, version).unwrap();
            assert_eq!(bytes, [SLOT_DISPLAY_EMPTY as u8]);
        }
    }

    #[test]
    fn vanilla_recipes_serialize_for_every_recipe_book_version() {
        let packet = CRecipeBookAdd::new(true, &[]);
        for version in [JavaMinecraftVersion::V_1_21_2, JavaMinecraftVersion::V_26_3] {
            packet.write_packet_data(Vec::new(), &version).unwrap();
        }
    }
}
