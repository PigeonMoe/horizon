//! Logical server lifetime and host access for the platform permission service.
use super::Game;
use horizon_client::Result;
use mod_api::{
    __private::{PermissionGatherHandlersCall, PermissionGatherNodesCall},
    PermissionContexts, PermissionKey, PermissionQueryError, PermissionQueryFailure,
    PermissionTarget, PermissionValue,
};
use std::{io::ErrorKind, path::Path};

impl Game<'_> {
    pub(super) fn server_levels_loaded(&mut self, dedicated: bool, settings: &Path) -> Result<()> {
        self.open_server_permissions(settings)?;
        self.native_server_starting(dedicated);
        Ok(())
    }

    fn open_server_permissions(&mut self, settings: &Path) -> Result<()> {
        if self.permission_service.is_some() {
            return Err("permission service is already open".into());
        }
        let Ok(platform) = horizon_engine_slots::platform() else {
            return Ok(());
        };
        let configured = permission_handler(settings)?;
        let service = (platform.open_permissions)(
            configured.as_deref(),
            &|| {
                let mut factories = Vec::new();
                self.native_permission_gather_handlers(PermissionGatherHandlersCall {
                    factories: &mut factories,
                });
                factories
            },
            &|| {
                let mut nodes = Vec::new();
                self.native_permission_gather_nodes(PermissionGatherNodesCall {
                    nodes: &mut nodes,
                });
                nodes
            },
        )?;
        self.permission_service = Some(service);
        Ok(())
    }

    pub(super) fn permission_value(
        &self,
        node: &PermissionKey,
        target: PermissionTarget,
        contexts: &PermissionContexts,
    ) -> std::result::Result<PermissionValue, PermissionQueryError> {
        let service = self
            .permission_service
            .as_ref()
            .ok_or_else(|| PermissionQueryError {
                node: node.clone(),
                handler: None,
                failure: PermissionQueryFailure::Unavailable,
            })?;
        service.query(self, node, target, contexts)
    }
}

fn permission_handler(settings: &Path) -> Result<Option<String>> {
    let text = match std::fs::read_to_string(settings) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let config = text.parse::<toml::Table>()?;
    let Some(section) = config.get("permissions") else {
        return Ok(None);
    };
    let section = section.as_table().ok_or("permissions must be a table")?;
    match section.get("handler") {
        Some(handler) => handler
            .as_str()
            .filter(|id| !id.is_empty())
            .map(|id| Some(id.to_owned()))
            .ok_or_else(|| "permissions.handler must be a nonempty string".into()),
        None => Ok(None),
    }
}
