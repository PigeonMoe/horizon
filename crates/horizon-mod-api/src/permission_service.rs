//! Collection, activation and dispatch for one logical server's named permissions.
use crate::{
    PermissionContexts, PermissionKey, PermissionNode, PermissionQueryError,
    PermissionQueryFailure as QueryFailure, PermissionTarget, PermissionValue, PermissionValueType,
    PlayerRef, ServerHost,
};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    panic::{AssertUnwindSafe, catch_unwind},
};

/// Handler ID reserved for the built-in policy.
pub const DEFAULT_HANDLER_ID: &str = "default";

/// A query and the read-only host of the server answering it.
// no wire: borrows the logical server's live read-only host.
pub struct PermissionQuery<'a> {
    pub host: &'a dyn ServerHost,
    pub player: Option<PlayerRef>,
    pub uuid: u128,
    pub contexts: &'a PermissionContexts,
}

type Answer = Result<PermissionValue, String>;
type DefaultResolver = dyn for<'a> Fn(&PermissionQuery<'a>) -> Answer + Send + Sync;
type Factory =
    dyn FnOnce(&PermissionNodeRegistry) -> Result<Box<dyn PermissionHandler>, String> + Send;

/// The single policy selected for a logical server.
pub trait PermissionHandler: Send + Sync {
    fn resolve(&self, node: &PermissionDefinition, query: &PermissionQuery<'_>) -> Answer;
}

struct DefaultHandler;

impl PermissionHandler for DefaultHandler {
    fn resolve(&self, node: &PermissionDefinition, query: &PermissionQuery<'_>) -> Answer {
        node.resolve_default(query)
    }
}

/// A node definition from the server's validated set.
// no wire: owns a platform callback, while the wire carries its declaration and resource.
pub struct PermissionDefinition {
    owner: String,
    key: PermissionKey,
    contexts: BTreeSet<PermissionKey>,
    default: Box<DefaultResolver>,
}

impl PermissionDefinition {
    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub fn key(&self) -> &PermissionKey {
        &self.key
    }

    pub fn context_keys(&self) -> impl Iterator<Item = &PermissionKey> {
        self.contexts.iter()
    }

    /// The selected policy may explicitly call the node's mod-written resolver.
    pub fn resolve_default(&self, query: &PermissionQuery<'_>) -> Answer {
        (self.default)(query)
    }
}

/// The first failed registration poisons collection, even if the contributor ignores it.
fn retain_error(result: &Result<(), StartupError>, error: &mut Option<StartupError>) {
    if let Err(failed) = result {
        error.get_or_insert_with(|| failed.clone());
    }
}

/// Writable only during the server's factory gather.
// no wire: owns live callbacks scoped to platform collection.
pub struct PermissionFactoryRegistry {
    factories: BTreeMap<String, FactoryDefinition>,
    error: Option<StartupError>,
}

struct FactoryDefinition {
    owner: String,
    build: Box<Factory>,
}

impl PermissionFactoryRegistry {
    fn new() -> Self {
        let mut registry = Self {
            factories: BTreeMap::new(),
            error: None,
        };
        registry.factories.insert(
            DEFAULT_HANDLER_ID.into(),
            FactoryDefinition {
                owner: "horizon".into(),
                build: Box::new(|_| Ok(Box::new(DefaultHandler))),
            },
        );
        registry
    }

    pub fn register(
        &mut self,
        owner: &str,
        id: &str,
        build: impl FnOnce(&PermissionNodeRegistry) -> Result<Box<dyn PermissionHandler>, String>
        + Send
        + 'static,
    ) -> Result<(), StartupError> {
        let result = match self.factories.entry(id.to_owned()) {
            _ if id.is_empty() => Err(StartupError::InvalidFactoryId {
                owner: owner.to_owned(),
            }),
            Entry::Occupied(existing) => Err(StartupError::DuplicateFactory {
                id: id.to_owned(),
                first: existing.get().owner.clone(),
                second: owner.to_owned(),
            }),
            Entry::Vacant(entry) => {
                entry.insert(FactoryDefinition {
                    owner: owner.to_owned(),
                    build: Box::new(build),
                });
                Ok(())
            }
        };
        retain_error(&result, &mut self.error);
        result
    }
}

/// Nodes gathered for one start. A selected factory receives the complete set immutably.
#[derive(Default)]
// no wire: owns live node callbacks scoped to platform collection.
pub struct PermissionNodeRegistry {
    nodes: BTreeMap<PermissionKey, PermissionDefinition>,
    error: Option<StartupError>,
}

impl PermissionNodeRegistry {
    pub fn definitions(&self) -> impl Iterator<Item = &PermissionDefinition> {
        self.nodes.values()
    }

    pub fn register<T: PermissionValueType>(
        &mut self,
        owner: &str,
        node: &PermissionNode<T>,
        contexts: impl IntoIterator<Item = PermissionKey>,
        resolve: impl for<'a> Fn(&PermissionQuery<'a>) -> Result<T, String> + Send + Sync + 'static,
    ) -> Result<(), StartupError> {
        self.register_wire(owner, node.key(), contexts, move |query| {
            resolve(query).map(T::into_permission_value)
        })
    }

    /// Registration after decoding typed declarations from a mod boundary.
    pub fn register_wire(
        &mut self,
        owner: &str,
        key: PermissionKey,
        contexts: impl IntoIterator<Item = PermissionKey>,
        resolve: impl for<'a> Fn(&PermissionQuery<'a>) -> Answer + Send + Sync + 'static,
    ) -> Result<(), StartupError> {
        let valid = !key.name.split('.').any(str::is_empty)
            && !key
                .name
                .chars()
                .any(|c| c.is_control() || c.is_whitespace());
        let result = match self.nodes.entry(key.clone()) {
            _ if !valid => Err(StartupError::InvalidNode {
                key,
                owner: owner.to_owned(),
            }),
            Entry::Occupied(existing) => Err(StartupError::DuplicateNode {
                key,
                first: existing.get().owner.clone(),
                second: owner.to_owned(),
            }),
            Entry::Vacant(entry) => {
                entry.insert(PermissionDefinition {
                    owner: owner.to_owned(),
                    key,
                    contexts: contexts.into_iter().collect(),
                    default: Box::new(resolve),
                });
                Ok(())
            }
        };
        retain_error(&result, &mut self.error);
        result
    }
}

/// Why no new service was published.
#[derive(Clone, Debug, PartialEq, Eq)]
// no wire: the platform reports initialization failures in server startup diagnostics.
pub enum StartupError {
    AlreadyOpen,
    InvalidFactoryId {
        owner: String,
    },
    DuplicateFactory {
        id: String,
        first: String,
        second: String,
    },
    InvalidNode {
        key: PermissionKey,
        owner: String,
    },
    DuplicateNode {
        key: PermissionKey,
        first: String,
        second: String,
    },
    FactoryGather(String),
    NodeGather(String),
    Factory {
        id: String,
        owner: String,
        reason: String,
    },
}

/// Selection details to use for the logical server's startup diagnostic.
#[derive(Debug, PartialEq, Eq)]
// no wire: platform startup diagnostic after selecting a handler.
pub struct PermissionSelection {
    pub handler: String,
    pub missing: Option<String>,
}

struct ActivePermissions {
    registry: PermissionNodeRegistry,
    handler: Box<dyn PermissionHandler>,
    id: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Resolution {
    #[default]
    Idle,
    Running,
    Recursive,
}

/// The state belongs to one logical server. No declaration survives a close.
#[derive(Default)]
// no wire: logical server state owning live callbacks and the query guard.
pub struct PermissionService {
    active: Option<ActivePermissions>,
    resolution: Cell<Resolution>,
}

impl PermissionService {
    /// Gather factories, choose one, gather nodes, and publish only after construction.
    pub fn open(
        &mut self,
        configured: Option<&str>,
        gather_factories: impl FnOnce(&mut PermissionFactoryRegistry) -> Result<(), String>,
        gather_nodes: impl FnOnce(&mut PermissionNodeRegistry) -> Result<(), String>,
    ) -> Result<PermissionSelection, StartupError> {
        if self.active.is_some() {
            return Err(StartupError::AlreadyOpen);
        }
        let mut factories = PermissionFactoryRegistry::new();
        let gathered = invoke(|| gather_factories(&mut factories));
        if let Some(error) = factories.error {
            return Err(error);
        }
        gathered.map_err(StartupError::FactoryGather)?;

        let wanted = configured.unwrap_or(DEFAULT_HANDLER_ID);
        let (id, missing) = if factories.factories.contains_key(wanted) {
            (wanted, None)
        } else {
            (DEFAULT_HANDLER_ID, Some(wanted.to_owned()))
        };
        let factory = factories.factories.remove(id).expect("built-in factory");
        let mut registry = PermissionNodeRegistry::default();
        let gathered = invoke(|| gather_nodes(&mut registry));
        if let Some(error) = registry.error {
            return Err(error);
        }
        gathered.map_err(StartupError::NodeGather)?;
        let handler =
            invoke(|| (factory.build)(&registry)).map_err(|reason| StartupError::Factory {
                id: id.to_owned(),
                owner: factory.owner,
                reason,
            })?;

        self.active = Some(ActivePermissions {
            registry,
            handler,
            id: id.to_owned(),
        });
        Ok(PermissionSelection {
            handler: id.to_owned(),
            missing,
        })
    }

    /// Discard all the service's declarations and its active policy.
    pub fn close(&mut self) {
        self.active = None;
    }

    /// Resolve the caller's declared type with the active policy.
    pub fn query<T: PermissionValueType>(
        &self,
        host: &dyn ServerHost,
        node: &PermissionNode<T>,
        target: PermissionTarget,
        contexts: &PermissionContexts,
    ) -> Result<T, PermissionQueryError> {
        let key = node.key();
        self.query_wire(host, &key, target, contexts)
            .and_then(|value| {
                T::take_permission_value(value)
                    .map_err(|kind| self.error(&key, QueryFailure::InvalidValue(kind)))
            })
    }

    /// Shared dispatch for a query decoded from a mod boundary.
    pub fn query_wire(
        &self,
        host: &dyn ServerHost,
        key: &PermissionKey,
        target: PermissionTarget,
        contexts: &PermissionContexts,
    ) -> Result<PermissionValue, PermissionQueryError> {
        if self.resolution.get() != Resolution::Idle {
            self.resolution.set(Resolution::Recursive);
            return Err(self.error(key, QueryFailure::Recursive));
        }

        let active = self
            .active
            .as_ref()
            .ok_or_else(|| self.error(key, QueryFailure::Unavailable))?;
        let node = active
            .registry
            .nodes
            .get(key)
            .ok_or_else(|| self.error(key, QueryFailure::Unregistered))?;
        self.resolution.set(Resolution::Running);
        let _reset = ResetResolution(&self.resolution);

        let answer = Self::resolve(active, node, host, target, contexts);
        if self.resolution.get() == Resolution::Recursive {
            return Err(self.error(key, QueryFailure::Recursive));
        }
        answer.map_err(|failure| self.error(key, failure))
    }

    fn resolve(
        active: &ActivePermissions,
        node: &PermissionDefinition,
        host: &dyn ServerHost,
        target: PermissionTarget,
        contexts: &PermissionContexts,
    ) -> Result<PermissionValue, QueryFailure> {
        let (uuid, player) = match target {
            PermissionTarget::Online(handle) => {
                let uuid = handle.uuid();
                if host.player(uuid) != Some(handle) {
                    return Err(QueryFailure::WrongServerPlayer);
                }
                (uuid, Some(handle))
            }
            PermissionTarget::Uuid(uuid) => (uuid, host.player(uuid)),
        };
        let contexts = contexts
            .declared(node.context_keys())
            .map_err(QueryFailure::InvalidContext)?;
        let query = PermissionQuery {
            host,
            player,
            uuid,
            contexts: &contexts,
        };
        let answer =
            invoke(|| active.handler.resolve(node, &query)).map_err(QueryFailure::Handler)?;
        if answer.kind() != node.key.kind {
            return Err(QueryFailure::InvalidValue(answer.kind()));
        }
        Ok(answer)
    }

    fn error(&self, key: &PermissionKey, failure: QueryFailure) -> PermissionQueryError {
        PermissionQueryError {
            node: key.clone(),
            handler: self.active.as_ref().map(|active| active.id.clone()),
            failure,
        }
    }
}

struct ResetResolution<'a>(&'a Cell<Resolution>);

impl Drop for ResetResolution<'_> {
    fn drop(&mut self) {
        self.0.set(Resolution::Idle);
    }
}

fn invoke<T>(f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Err("permission callback panicked".into()))
}

#[cfg(test)]
#[path = "permission_service/tests.rs"]
mod tests;

/// Adapt lifecycle gather callbacks and resource-based mod handlers to the permission core.
pub fn open_gathered(
    configured: Option<&str>,
    gather_factories: &dyn Fn() -> Vec<crate::Answered<crate::PermissionPolicyRegistration>>,
    gather_nodes: &dyn Fn() -> Vec<crate::Answered<crate::PermissionNodeRegistration>>,
) -> Result<Box<dyn crate::__private::ServerPermissions>, String> {
    let mut service = PermissionService::default();
    let selection = service
        .open(
            configured,
            |registry| {
                for contribution in gather_factories() {
                    let owner = contribution.mod_id;
                    let registration = contribution.answer;
                    registry
                        .register(owner, &registration.id, move |nodes| {
                            let descriptions = nodes
                                .definitions()
                                .map(|node| crate::PermissionNodeDescription {
                                    owner: node.owner().to_owned(),
                                    key: node.key().clone(),
                                    contexts: node.context_keys().cloned().collect(),
                                })
                                .collect::<Vec<_>>();
                            let _scope = permission_callback(owner, "permission_policy_create");
                            Ok(Box::new(PolicyResource {
                                owner,
                                handler: registration.factory.create(&descriptions)?,
                            }))
                        })
                        .map_err(|error| format!("{error:?}"))?;
                }
                Ok(())
            },
            |registry| {
                for contribution in gather_nodes() {
                    let owner = contribution.mod_id;
                    let registration = contribution.answer;
                    registry
                        .register_wire(
                            owner,
                            registration.key,
                            registration.contexts,
                            move |query| {
                                let _scope =
                                    permission_callback(owner, "permission_default_resolve");
                                registration.default.resolve(
                                    query.host,
                                    query.player,
                                    query.uuid,
                                    query.contexts,
                                )
                            },
                        )
                        .map_err(|error| format!("{error:?}"))?;
                }
                Ok(())
            },
        )
        .map_err(|error| format!("permission registration failed: {error:?}"))?;
    if let Some(missing) = selection.missing {
        log::warn!(
            "Unknown permission policy {missing:?}; using {:?}",
            selection.handler
        );
    }
    Ok(Box::new(service))
}

impl crate::__private::ServerPermissions for PermissionService {
    fn query(
        &self,
        host: &dyn ServerHost,
        node: &PermissionKey,
        target: PermissionTarget,
        contexts: &PermissionContexts,
    ) -> Result<PermissionValue, PermissionQueryError> {
        self.query_wire(host, node, target, contexts)
    }
}

struct PolicyResource {
    owner: &'static str,
    handler: std::sync::Arc<dyn crate::PermissionPolicy>,
}

impl PermissionHandler for PolicyResource {
    fn resolve(&self, node: &PermissionDefinition, query: &PermissionQuery<'_>) -> Answer {
        let _scope = permission_callback(self.owner, "permission_policy_resolve");
        self.handler.resolve(
            query.host,
            node.key(),
            query.player,
            query.uuid,
            query.contexts,
            &ScopedDefault { node, query },
        )
    }
}

struct ScopedDefault<'a> {
    node: &'a PermissionDefinition,
    query: &'a PermissionQuery<'a>,
}

impl crate::PermissionDefault for ScopedDefault<'_> {
    fn resolve(&self) -> Answer {
        self.node.resolve_default(self.query)
    }
}

fn permission_callback(id: &'static str, hook: &'static str) -> crate::content::crash::ModGuard {
    crate::content::crash::enter_native_mod(crate::content::crash::ModCall {
        id,
        hook,
        part: None,
    })
}
