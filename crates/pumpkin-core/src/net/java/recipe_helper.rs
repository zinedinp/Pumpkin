use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::recipes::RecipeIngredientTypes;
use pumpkin_inventory::player::player_inventory::PlayerInventory;
use pumpkin_protocol::codec::recipe::OwnedRecipeIngredient;

#[derive(Clone, Copy)]
pub enum GenericIngredient<'a> {
    Vanilla(&'a RecipeIngredientTypes),
    Dynamic(&'a OwnedRecipeIngredient),
}

impl GenericIngredient<'_> {
    #[must_use]
    pub fn match_item(&self, item: &Item) -> bool {
        match self {
            Self::Vanilla(v) => v.match_item(item),
            Self::Dynamic(d) => d.match_item(item),
        }
    }
}

pub fn take_n_ingredient(
    inventory: &PlayerInventory,
    ingredient: &GenericIngredient<'_>,
    count: u8,
) -> ItemStack {
    let mut taken = 0u8;
    let mut result: Option<ItemStack> = None;

    let mut main_inventory = inventory
        .main_inventory
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for stack in main_inventory.iter_mut() {
        if !stack.is_empty() && usable_for_crafting(stack) && ingredient.match_item(stack.item) {
            if let Some(existing) = &result
                && !existing.are_items_and_components_equal(stack)
            {
                continue;
            }
            let max_stack = result
                .as_ref()
                .map_or_else(|| stack.get_max_stack_size(), ItemStack::get_max_stack_size);
            let target_count = count.min(max_stack);
            if taken >= target_count {
                break;
            }
            let to_take = (target_count - taken).min(stack.item_count);
            let sub_stack = stack.split(to_take);
            taken += sub_stack.item_count;

            match &mut result {
                None => result = Some(sub_stack),
                Some(r) => r.item_count += sub_stack.item_count,
            }

            if taken >= target_count {
                break;
            }
        }
    }
    result.unwrap_or_else(|| ItemStack::EMPTY.clone())
}

pub fn compute_biggest_craftable(
    ingredients: &[GenericIngredient<'_>],
    inventory: &PlayerInventory,
) -> u8 {
    let mut available: Vec<(&'static Item, u8, u32)> = Vec::new();
    let main_inventory = inventory
        .main_inventory
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for stack in main_inventory.iter() {
        if !stack.is_empty() && usable_for_crafting(stack) {
            let max_stack = stack.get_max_stack_size();
            if let Some(e) = available
                .iter_mut()
                .find(|(i, ms, _)| i.id == stack.item.id && *ms == max_stack)
            {
                e.2 += u32::from(stack.item_count);
            } else {
                available.push((stack.item, max_stack, u32::from(stack.item_count)));
            }
        }
    }

    'outer: for amount in (1u32..=64).rev() {
        let mut budget = available.clone();
        for ing in ingredients {
            let Some(idx) = budget.iter().position(|(item, max_stack, count)| {
                *count >= amount && u32::from(*max_stack) >= amount && ing.match_item(item)
            }) else {
                continue 'outer;
            };
            budget[idx].2 -= amount;
        }
        return amount as u8;
    }
    0
}

/// `Inventory.isUsableForCrafting`: not damaged, enchanted or renamed.
fn usable_for_crafting(stack: &ItemStack) -> bool {
    use pumpkin_data::data_component_impl::{CustomNameImpl, EnchantmentsImpl};
    stack.get_damage() <= 0
        && stack
            .get_data_component::<EnchantmentsImpl>()
            .is_none_or(|e| e.enchantment.is_empty())
        && stack.get_data_component::<CustomNameImpl>().is_none()
}

/// `PlaceRecipeHelper.placeRecipe`: the grid slot of each of `entries`
/// (row by row, `recipe_width` wide), a small recipe centred.
pub fn place_in_grid<T: Copy>(
    grid: (usize, usize),
    recipe: (usize, usize),
    entries: &[T],
) -> Vec<Option<T>> {
    let ((grid_width, grid_height), (recipe_width, recipe_height)) = (grid, recipe);
    let mut slots = vec![None; grid_width * grid_height];
    let mut next = 0;
    let mut grid_index = 0;
    let mut y = 0;
    while y < grid_height {
        let start_y = (grid_height as f32 / 2.0 - recipe_height as f32 / 2.0).floor() as usize;
        if (recipe_height as f32) < grid_height as f32 / 2.0 && start_y > y {
            grid_index += grid_width;
            y += 1;
        }
        for x in 0..grid_width {
            let Some(&entry) = entries.get(next) else {
                return slots;
            };
            let centred = (recipe_width as f32) < grid_width as f32 / 2.0;
            let start_x = (grid_width as f32 / 2.0 - recipe_width as f32 / 2.0).floor() as usize;
            let (width_in_grid, add) = if centred {
                (
                    start_x + recipe_width,
                    start_x <= x && x < start_x + recipe_width,
                )
            } else {
                (recipe_width, x < recipe_width)
            };
            if add {
                next += 1;
                if let Some(slot) = slots.get_mut(grid_index) {
                    *slot = Some(entry);
                }
            } else if width_in_grid == x {
                grid_index += grid_width - x;
                break;
            }
            grid_index += 1;
        }
        y += 1;
    }
    slots
}

#[cfg(test)]
mod tests {
    use super::place_in_grid;

    #[test]
    fn small_recipes_are_centred_and_wide_ones_not_wrapped() {
        // A 1x1 recipe in the 3x3 grid goes in the middle.
        assert_eq!(
            place_in_grid((3, 3), (1, 1), &[7]),
            [None, None, None, None, Some(7), None, None, None, None]
        );
        // A 2x2 recipe fills the top-left of the 3x3 grid, row by row.
        assert_eq!(
            place_in_grid((3, 3), (2, 2), &[1, 2, 3, 4]),
            [
                Some(1),
                Some(2),
                None,
                Some(3),
                Some(4),
                None,
                None,
                None,
                None
            ]
        );
        // A 1x2 stick recipe in the 2x2 grid stays left.
        assert_eq!(
            place_in_grid((2, 2), (1, 2), &[1, 2]),
            [Some(1), None, Some(2), None]
        );
        assert_eq!(place_in_grid((1, 1), (1, 1), &[5]), [Some(5)]);
    }
}
