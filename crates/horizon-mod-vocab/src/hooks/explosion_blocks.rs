//! Explosion block-event declarations for the mod API generator.

pub trait Hooks {
    /// The Paper-style block phase of a server explosion. Entity damage and knockback have
    /// already been resolved. `source_id` is the direct entity kind when `entity_source` is true
    /// and the current source block ID otherwise. `origin` is that source's block position,
    /// and `local_second` is the server's local time of day in seconds.
    /// `blocks` contains the affected positions in event order. Remove positions to spare them,
    /// or cancel to skip block hits and the explosion packet. Clear the list when cancelling
    /// to prevent the separate fire pass. Entity damage has already been applied.
    #[hook(
        side = "server",
        contract = "collect",
        out = "blocks",
        cancellable = true,
        neoforge = "none (the block phase follows ExplosionEvent.Detonate)",
        paper = "EntityExplodeEvent, BlockExplodeEvent",
        target = "horizon_client::game::native_hooks::explosion_blocks::Game<'_>::native_explosion_blocks"
    )]
    fn explosion_blocks(
        dimension: &str,
        source_id: &str,
        entity_source: bool,
        origin: [i32; 3],
        local_second: u32,
        blocks: &mut Vec<[i32; 3]>,
        cancel: &mut bool,
    );
}
