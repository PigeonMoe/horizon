use super::*;

impl Game<'_> {
    pub(in crate::game) fn native_permission_gather_level_nodes(
        &self,
        nodes: &mut Vec<mod_api::PermissionNode>,
    ) {
        self.fire_permission_gather_level_nodes(nodes);
    }
}
