#[allow(clippy::wildcard_imports)]
use super::*;

impl JavaClient {
    pub fn handle_recipe_book_change_settings(
        &self,
        server: &Arc<Server>,
        player: &Arc<Player>,
        packet: &SRecipeBookChangeSettings,
    ) {
        let event = crate::plugin::api::events::player::player_recipe_book_settings_change::PlayerRecipeBookSettingsChangeEvent::new(
            player.clone(),
            format!("{:?}", packet.book_type),
            packet.is_open,
            packet.is_filtering,
        );
        server.plugin_manager.fire_blocking(server, event);
        // `RecipeBookSettings.setOpen` / `setFiltering`, kept for the next join.
        let Ok(book @ 0..4) = u8::try_from(packet.book_type.0) else {
            return;
        };
        let (open, filtering) = (1u8 << (2 * book), 1u8 << (2 * book + 1));
        let _ = player.recipe_book_settings.fetch_update(
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
            |bits| {
                let bits = if packet.is_open {
                    bits | open
                } else {
                    bits & !open
                };
                Some(if packet.is_filtering {
                    bits | filtering
                } else {
                    bits & !filtering
                })
            },
        );
    }
}
