use super::Game;

impl Game<'_> {
    /// Collect factories in the shared dependency order, retaining the contributing package.
    pub(in crate::game) fn native_permission_gather_handlers(
        &self,
        call: mod_api::__private::PermissionGatherHandlersCall<'_>,
    ) {
        self.fire_permission_gather_handlers(call);
    }
}
