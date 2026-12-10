//! Collect policy constructors for a logical server start.
pub trait Hooks {
    /// Contribute policy constructors after the levels load. The server selects one
    /// registered policy before it collects permission nodes.
    #[hook(
        side = "server",
        host = "server_read",
        contract = "collect",
        out = "factories",
        answered_by = "mod"
    )]
    fn permission_gather_handlers(factories: &mut Vec<Answered<PermissionPolicyRegistration>>);
}
