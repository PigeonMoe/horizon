//! Selected answers lent to a single action when its world is borrowed.
//! Never store an answer on a player or share it across independent actions.
use mod_api::{PermissionError, PermissionNode, PermissionRead};
use std::sync::Arc;

type Answer = Result<PermissionRead, PermissionError>;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LevelPermissions(Option<Arc<Captured>>);

#[derive(Debug, PartialEq)]
struct Captured {
    uuid: u128,
    answers: Vec<(PermissionNode, Answer)>,
}

impl LevelPermissions {
    pub fn capture(
        uuid: u128,
        nodes: &[PermissionNode],
        mut query: impl FnMut(&PermissionNode) -> Answer,
    ) -> Self {
        if nodes.is_empty() {
            return Self::default();
        }
        let answers = nodes
            .iter()
            .map(|node| (node.clone(), query(node)))
            .collect();
        Self(Some(Arc::new(Captured { uuid, answers })))
    }

    pub fn read(&self, node: &PermissionNode, uuid: u128) -> Answer {
        let snapshot = self
            .0
            .as_ref()
            .filter(|s| s.uuid == uuid)
            .ok_or(PermissionError::NotInitialized)?;
        snapshot
            .answers
            .iter()
            .find(|(key, _)| key == node)
            .ok_or(PermissionError::Unregistered)?
            .1
            .clone()
    }
}
