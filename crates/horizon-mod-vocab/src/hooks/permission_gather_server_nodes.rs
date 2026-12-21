//! Server-aware and wire-safe permission declaration.
pub trait Hooks {
    /// Declare typed nodes, including configured and per-world names, during
    /// the server's regular permission gather. Runs once per logical server.
    #[hook(
        side = "server",
        host = "server_read",
        contract = "collect",
        out = "nodes",
        target = "horizon_client::game::native_hooks::permission_gather_server_nodes::Game<'_>::native_permission_gather_server_nodes"
    )]
    fn permission_gather_server_nodes();
}
