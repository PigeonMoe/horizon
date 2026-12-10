//! Collect typed permission questions for a logical server start.
pub trait Hooks {
    /// Declare typed permission nodes and their defaults after policy selection,
    /// before the selected handler is constructed and `server_starting` fires.
    #[hook(
        side = "server",
        host = "server_read",
        contract = "collect",
        out = "nodes",
        answered_by = "mod"
    )]
    fn permission_gather_nodes(nodes: &mut Vec<Answered<PermissionNodeRegistration>>);
}
