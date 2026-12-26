//! Checks for the occupied slot a player directly clicks in a backed mod menu.

pub trait Hooks {
    /// Before a pickup (mode 0) or shift click (mode 1) on an occupied slot in a
    /// mod menu backed by storage. `slot` is the menu index, including the player's
    /// inventory after the top rows. `stack` comes from the actual storage, not
    /// the cursor or the client's prediction. Cancel to keep both inventories and
    /// the cursor unchanged and resend the menu. Empty slots, drag targets and
    /// indirect destinations are still subject to their own insertion rules.
    /// Other click modes handled by the mod still go to `menu_clicked`.
    #[hook(
        side = "server",
        host = "read",
        contract = "cancel",
        out = "cancel",
        paper = "InventoryClickEvent",
        cancellable = true,
        target = "horizon_client::game::native_hooks::backed_menu_click_pre::Game<'_>::native_backed_menu_click_pre"
    )]
    fn backed_menu_click_pre(
        player: u128,
        window: i32,
        slot: i32,
        button: i32,
        mode: i32,
        stack: &ItemStack,
        cancel: &mut bool,
    );
}
