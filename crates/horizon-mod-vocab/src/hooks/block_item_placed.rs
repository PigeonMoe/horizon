//! Global notification after a block item successfully places its primary block.

pub trait Hooks {
    /// A block item placed its primary block at `pos` in `dimension`. The
    /// placement state, stack block-entity data and any companion blocks have
    /// been applied. `stack` is the original item before consumption, including
    /// its components. `placer` is the player, or None for a dispenser.
    /// This global notice follows the item's `on_block_placed_by` notice at
    /// the same placement site. Failed and canceled placements do not fire it.
    #[hook(
        side = "server",
        contract = "listen",
        neoforge = "none (global post-placement notification)",
        target = "horizon_client::game::native_hooks::on_block_placed_by::Game<'_>::native_block_item_placed"
    )]
    fn block_item_placed(
        stack: &ItemStack,
        placer: Option<PlayerRef>,
        pos: [i32; 3],
        state: BlockState,
        dimension: &str,
        face: BlockFace,
        click: [f64; 3],
    );
}
