use super::*;

impl Game<'_> {
    pub(in crate::game) fn native_permission_gather_server_nodes(
        &self,
        nodes: &mut Vec<mod_api::PermissionDeclaration>,
    ) {
        self.fire_permission_gather_server_nodes(nodes);
    }
}
