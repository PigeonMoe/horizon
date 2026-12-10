use super::Game;

impl Game<'_> {
    /// Collect nodes in the shared dependency order, retaining the contributing package.
    pub(in crate::game) fn native_permission_gather_nodes(
        &self,
        call: mod_api::__private::PermissionGatherNodesCall<'_>,
    ) {
        self.fire_permission_gather_nodes(call);
    }
}
