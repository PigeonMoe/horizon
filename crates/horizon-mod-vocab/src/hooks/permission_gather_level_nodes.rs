//! Select permission questions needed by level-only actions.
pub trait Hooks {
    /// Request already declared nodes for action-scoped, context-free reads
    /// in level, damage and landing hooks. The server gathers names once,
    /// then resolves them for the responsible player before lending the world.
    /// This does not declare nodes or grant a default on lookup failure.
    #[hook(
        side = "server",
        host = "server_read",
        contract = "collect",
        out = "nodes",
        target = "horizon_client::game::native_hooks::permission_gather_level_nodes::Game<'_>::native_permission_gather_level_nodes"
    )]
    fn permission_gather_level_nodes();
}
