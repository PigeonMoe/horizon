//! Admission for a player's menu input before handing it to a menu implementation.

pub trait Hooks {
    /// Before a server player acts on the current menu, including a station,
    /// mount, trade, mod menu or inventory (window 0). The player's state is
    /// swapped in. The action is `click`, `drag` (each quick-craft packet),
    /// `button`, `slot_state`, `rename`, `set_beacon`, `select_trade`,
    /// `select_bundle_item`, `place_recipe` or `recipe_transfer`.
    ///
    /// Cancel to discard the input and any partial drag and resynchronize
    /// the menu and cursor. Closing the menu and read-only recipe checks
    /// are always possible. An allowed click still goes through the usual
    /// slot and item rules, including `container_click` where applicable.
    /// Creative slot writes have their own `creative_slot` event.
    #[hook(
        side = "server",
        contract = "cancel",
        out = "cancel",
        cancellable = true,
        neoforge = "none (before a guest's menu input is routed)",
        target = "horizon_client::game::native_hooks::menu_input_pre::Game<'_>::native_menu_input_pre"
    )]
    fn menu_input_pre(player: u128, window: i32, action: &str, cancel: &mut bool);
}
