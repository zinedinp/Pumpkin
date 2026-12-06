#[allow(clippy::wildcard_imports)]
use super::*;

use crate::net::java::recipe_helper::GenericIngredient;
use pumpkin_data::recipes::{
    CookingRecipeType, CraftingRecipeTypes, RECIPES_COOKING, RECIPES_CRAFTING,
};
use pumpkin_data::screen::WindowType;
use pumpkin_inventory::crafting::recipe_provider::RecipeProvider;
use pumpkin_protocol::codec::recipe::{DynamicRecipe, OwnedCookingRecipeType, OwnedCraftingRecipe};
use pumpkin_protocol::java::client::play::GhostRecipe;

/// A recipe by the display id `CRecipeBookAdd` gave it.
enum BookRecipe<'a> {
    Crafting(&'a CraftingRecipeTypes),
    Cooking(&'a CookingRecipeType),
    DynamicCrafting(&'a OwnedCraftingRecipe),
    DynamicCooking(&'a OwnedCookingRecipeType),
}

impl<'a> BookRecipe<'a> {
    /// The recipe `CRecipeBookAdd` numbered `id`: crafting recipes but the
    /// special ones, cooking recipes, then the dynamic crafting and cooking ones.
    fn of_display_id(id: usize, dynamic: &'a [DynamicRecipe]) -> Option<Self> {
        let crafting = RECIPES_CRAFTING.iter().filter(|r| {
            !matches!(
                r,
                CraftingRecipeTypes::CraftingSpecial(_)
                    | CraftingRecipeTypes::CraftingDecoratedPot { .. }
            )
        });
        let crafting_count = crafting.clone().count();
        if id < crafting_count {
            return crafting.clone().nth(id).map(Self::Crafting);
        }
        let id = id - crafting_count;
        if let Some(cooking) = RECIPES_COOKING.get(id) {
            return Some(Self::Cooking(cooking));
        }
        dynamic
            .iter()
            .filter_map(|recipe| match recipe {
                DynamicRecipe::Crafting(r) => Some(Self::DynamicCrafting(r)),
                DynamicRecipe::Cooking(r) => Some(Self::DynamicCooking(r)),
                _ => None,
            })
            .nth(id - RECIPES_COOKING.len())
    }

    const fn ghost(&self) -> GhostRecipe<'a> {
        match *self {
            Self::Crafting(r) => GhostRecipe::Crafting(r),
            Self::Cooking(r) => GhostRecipe::Cooking(r),
            Self::DynamicCrafting(r) => GhostRecipe::DynamicCrafting(r),
            Self::DynamicCooking(r) => GhostRecipe::DynamicCooking(r),
        }
    }

    /// The window types the recipe is placed in.
    fn fits_window(&self, window: Option<WindowType>) -> bool {
        let furnace = |r: &str| match window {
            Some(WindowType::Furnace) => r == "smelting",
            Some(WindowType::BlastFurnace) => r == "blasting",
            Some(WindowType::Smoker) => r == "smoking",
            _ => false,
        };
        match self {
            Self::Crafting(_) | Self::DynamicCrafting(_) => {
                matches!(window, None | Some(WindowType::Crafting))
            }
            Self::Cooking(r) => furnace(match r {
                CookingRecipeType::Smelting(_) => "smelting",
                CookingRecipeType::Blasting(_) => "blasting",
                CookingRecipeType::Smoking(_) => "smoking",
                CookingRecipeType::CampfireCooking(_) => "campfire",
            }),
            Self::DynamicCooking(r) => furnace(match r {
                OwnedCookingRecipeType::Smelting(_) => "smelting",
                OwnedCookingRecipeType::Blasting(_) => "blasting",
                OwnedCookingRecipeType::Smoking(_) => "smoking",
                OwnedCookingRecipeType::CampfireCooking(_) => "campfire",
            }),
        }
    }

    /// `PlaceRecipeHelper`: the ingredient of each grid slot, `None` when
    /// the recipe doesn't fit the `width` x `height` grid.
    fn grid_slots(
        &self,
        width: usize,
        height: usize,
    ) -> Option<Vec<Option<GenericIngredient<'a>>>> {
        let shaped = |pattern: Vec<Vec<Option<GenericIngredient<'a>>>>| {
            let (w, h) = (pattern.first().map_or(0, Vec::len), pattern.len());
            (w <= width && h <= height).then(|| {
                let cells: Vec<_> = pattern.into_iter().flatten().collect();
                crate::net::java::recipe_helper::place_in_grid((width, height), (w, h), &cells)
                    .into_iter()
                    .map(Option::flatten)
                    .collect()
            })
        };
        let shapeless = |ingredients: Vec<GenericIngredient<'a>>| {
            (ingredients.len() <= width * height).then(|| {
                crate::net::java::recipe_helper::place_in_grid(
                    (width, height),
                    (width, height),
                    &ingredients,
                )
            })
        };
        match *self {
            Self::Crafting(CraftingRecipeTypes::CraftingShaped { pattern, key, .. }) => shaped(
                pattern
                    .iter()
                    .map(|row| {
                        row.chars()
                            .map(|c| {
                                key.iter()
                                    .find(|(k, _)| *k == c)
                                    .map(|(_, v)| GenericIngredient::Vanilla(v))
                            })
                            .collect()
                    })
                    .collect(),
            ),
            Self::Crafting(CraftingRecipeTypes::CraftingShapeless { ingredients, .. }) => {
                shapeless(ingredients.iter().map(GenericIngredient::Vanilla).collect())
            }
            Self::Crafting(CraftingRecipeTypes::CraftingTransmute {
                input, material, ..
            }) => shapeless(vec![
                GenericIngredient::Vanilla(input),
                GenericIngredient::Vanilla(material),
            ]),
            Self::Crafting(_) => None,
            Self::DynamicCrafting(OwnedCraftingRecipe::Shaped { pattern, key, .. }) => shaped(
                pattern
                    .iter()
                    .map(|row| {
                        row.chars()
                            .map(|c| {
                                key.iter()
                                    .find(|(k, _)| *k == c)
                                    .map(|(_, v)| GenericIngredient::Dynamic(v))
                            })
                            .collect()
                    })
                    .collect(),
            ),
            Self::DynamicCrafting(OwnedCraftingRecipe::Shapeless { ingredients, .. }) => {
                shapeless(ingredients.iter().map(GenericIngredient::Dynamic).collect())
            }
            Self::Cooking(r) => {
                let (CookingRecipeType::Smelting(c)
                | CookingRecipeType::Blasting(c)
                | CookingRecipeType::Smoking(c)
                | CookingRecipeType::CampfireCooking(c)) = r;
                Some(vec![Some(GenericIngredient::Vanilla(&c.ingredient))])
            }
            Self::DynamicCooking(r) => {
                let (OwnedCookingRecipeType::Smelting(c)
                | OwnedCookingRecipeType::Blasting(c)
                | OwnedCookingRecipeType::Smoking(c)
                | OwnedCookingRecipeType::CampfireCooking(c)) = r;
                Some(vec![Some(GenericIngredient::Dynamic(&c.ingredient))])
            }
        }
    }
}

impl JavaClient {
    /// `ServerGamePacketListenerImpl.handlePlaceRecipe` with `ServerPlaceRecipe`:
    /// fills the grid from the inventory, or shows the recipe as a ghost
    /// when its ingredients are missing.
    #[allow(clippy::too_many_lines)]
    pub fn handle_place_recipe(
        &self,
        server: &Arc<Server>,
        player: &Arc<Player>,
        packet: &SPlaceRecipe,
    ) {
        use crate::net::java::recipe_helper::{compute_biggest_craftable, take_n_ingredient};
        use pumpkin_protocol::java::client::play::CPlaceGhostRecipeDisplay;

        let use_max = packet.use_max_items;
        let mut click_event = crate::plugin::api::events::player::player_recipe_book_click::PlayerRecipeBookClickEvent::new(
            player.clone(),
            format!("display_{}", packet.recipe_display_id.0),
            use_max,
        );
        click_event = server.plugin_manager.fire_blocking(server, click_event);
        if click_event.cancelled {
            return;
        }

        let Ok(target_id) = usize::try_from(packet.recipe_display_id.0) else {
            return;
        };
        let dynamic_recipes = server.recipe_manager.get_dynamic_recipes();
        let Some(recipe) = BookRecipe::of_display_id(target_id, &dynamic_recipes) else {
            return;
        };

        let screen_handler_arc = player
            .current_screen_handler
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let (sync_id, window_type, grid, crafting_inv) = {
            let handler = screen_handler_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let window = handler.window_type();
            let (grid, first) = match window {
                Some(WindowType::Crafting) => ((3, 3), 1),
                None => ((2, 2), 1),
                Some(WindowType::Furnace | WindowType::BlastFurnace | WindowType::Smoker) => {
                    ((1, 1), 0)
                }
                _ => return,
            };
            (
                handler.sync_id(),
                window,
                grid,
                handler.get_behaviour().slots[first].get_inventory(),
            )
        };
        // Only the open menu, and only recipes it makes.
        if i16::from(packet.container_id) != i16::from(sync_id) || !recipe.fits_window(window_type)
        {
            return;
        }
        let Some(ingredient_slots) = recipe.grid_slots(grid.0, grid.1) else {
            return;
        };
        let grid_size = ingredient_slots.len();

        // Whether this recipe is placed already: one more of each goes in.
        let recipe_matches = ingredient_slots.iter().enumerate().all(|(idx, ing)| {
            let stack = crafting_inv.get_stack(idx);
            match ing {
                None => stack.is_empty(),
                Some(ingredient) => !stack.is_empty() && ingredient.match_item(stack.item),
            }
        });
        let current_min = ingredient_slots
            .iter()
            .enumerate()
            .filter(|(_, ing)| ing.is_some())
            .map(|(idx, _)| crafting_inv.get_stack(idx).item_count)
            .filter(|&count| count > 0)
            .min();

        // `clearGrid`: what lies in the grid goes back first.
        for i in 0..grid_size {
            let stack = crafting_inv.remove_stack(i);
            if !stack.is_empty() {
                player.inventory.offer(stack, false, player.as_ref());
            }
        }

        let active: Vec<GenericIngredient<'_>> =
            ingredient_slots.iter().flatten().copied().collect();
        let biggest = compute_biggest_craftable(&active, &player.inventory);
        let send_updates = || {
            screen_handler_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .send_content_updates();
        };
        if biggest == 0 {
            // `PostPlaceAction.PLACE_GHOST_RECIPE`.
            send_updates();
            self.try_send_packet(&CPlaceGhostRecipeDisplay {
                window_id: sync_id,
                recipe: recipe.ghost(),
            });
            return;
        }
        let amount = if use_max {
            biggest
        } else if recipe_matches {
            current_min
                .map_or(1, |min| min.saturating_add(1))
                .min(biggest)
        } else {
            1
        };

        for (idx, ing) in ingredient_slots.iter().enumerate() {
            let Some(ingredient) = ing else { continue };
            let taken = take_n_ingredient(&player.inventory, ingredient, amount);
            if !taken.is_empty() {
                crafting_inv.set_stack(idx, taken);
            }
        }
        send_updates();
    }
}
