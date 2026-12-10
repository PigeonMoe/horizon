use super::*;
use mod_api::{
    __private::{PermissionGatherHandlersCall, PermissionGatherNodesCall, ServerPermissions},
    prelude::{PlayersHost, PlayersServerHost},
    *,
};

const NODE: PermissionNode<i64> = PermissionNode::new("loopback.limit");
const REGION: PermissionContextKey<String> = PermissionContextKey::new("region");

#[derive(Default)]
struct World {
    permissions: Option<Box<dyn ServerPermissions>>,
}
impl Host for World {}
mod_api::impl_host_areas!(World, except(players));
impl PlayersHost for World {
    fn player(&self, _: u128) -> Option<PlayerRef> {
        None
    }
}
impl ServerHost for World {}
mod_api::impl_server_host_areas!(World, except(players));
impl PlayersServerHost for World {
    fn permission_value(
        &self,
        node: &PermissionKey,
        target: PermissionTarget,
        contexts: &PermissionContexts,
    ) -> Result<PermissionValue, PermissionQueryError> {
        self.permissions
            .as_ref()
            .unwrap()
            .query(self, node, target, contexts)
    }
}

struct Factory;
impl PermissionPolicyFactory for Factory {
    fn create(
        &self,
        nodes: &[PermissionNodeDescription],
    ) -> Result<Arc<dyn PermissionPolicy>, String> {
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].key, NODE.key());
        assert_eq!(nodes[0].owner, "permission_test");
        assert_eq!(nodes[0].contexts, [REGION.key()]);
        Ok(Arc::new(Policy))
    }
}

struct Policy;
impl PermissionPolicy for Policy {
    fn resolve(
        &self,
        host: &dyn ServerHost,
        node: &PermissionKey,
        player: Option<PlayerRef>,
        uuid: u128,
        contexts: &PermissionContexts,
        default: &dyn PermissionDefault,
    ) -> Result<PermissionValue, String> {
        assert_eq!(node, &NODE.key());
        assert_eq!(player, None);
        match uuid {
            1 => default.resolve(),
            2 => Err("denied by test policy".into()),
            3 => {
                let error = NODE
                    .query(host, PermissionTarget::Uuid(1), contexts)
                    .unwrap_err();
                assert_eq!(error.failure, PermissionQueryFailure::Recursive);
                Ok(PermissionValue::Integer(100))
            }
            _ => Ok(PermissionValue::Integer(80)),
        }
    }
}

pub(super) struct PermissionHooks;
impl PermissionHooks {
    pub(super) fn permission_gather_handlers(
        &self,
        _: &dyn mod_api::ServerHost,
        event: &mut mod_api::PermissionGatherHandlersEvent<'_>,
    ) {
        event.factories.push(PermissionPolicyRegistration {
            id: "loopback.policy".into(),
            factory: Arc::new(Factory),
        });
    }

    pub(super) fn permission_gather_nodes(
        &self,
        _: &dyn mod_api::ServerHost,
        event: &mut mod_api::PermissionGatherNodesEvent<'_>,
    ) {
        event.nodes.push(PermissionNodeRegistration::new(
            &NODE,
            [REGION.key()],
            |_, player, uuid, contexts| {
                assert_eq!(player, None);
                assert_eq!(uuid, 1);
                assert_eq!(contexts.get(&REGION).map(String::as_str), Some("garden"));
                Ok(40)
            },
        ));
    }
}

#[mod_api::__subscriptions]
impl Hooks for PermissionHooks {
    fn permission_gather_handlers(
        &self,
        host: &dyn ServerHost,
        event: &mut PermissionGatherHandlersEvent<'_>,
    ) {
        Self::permission_gather_handlers(self, host, event);
    }
    fn permission_gather_nodes(
        &self,
        host: &dyn ServerHost,
        event: &mut PermissionGatherNodesEvent<'_>,
    ) {
        Self::permission_gather_nodes(self, host, event);
    }
}

fn open(world: &World, id: Option<&str>) -> Result<Box<dyn ServerPermissions>, String> {
    mod_api::__private::permission_service::open_gathered(
        id,
        &|| {
            let mut factories = Vec::new();
            mod_api::dispatch_permission_gather_handlers(
                world,
                PermissionGatherHandlersCall {
                    factories: &mut factories,
                },
            );
            factories
        },
        &|| {
            let mut nodes = Vec::new();
            mod_api::dispatch_permission_gather_nodes(
                world,
                PermissionGatherNodesCall { nodes: &mut nodes },
            );
            nodes
        },
    )
}

#[test]
fn native_and_generated_wasm_permissions_share_lifecycle_and_typed_errors() {
    mod_api::__private::initialize().unwrap();
    let _phase = mod_api::__private::PhaseOwner::scope(mod_api::__private::ModPhase::World);
    for guest in [false, true] {
        let hooks: Box<dyn Hooks> = if guest {
            Box::new(WasmMod {
                group: 0,
                subscribed: &[
                    Some(HookId::PermissionGatherHandlers),
                    Some(HookId::PermissionGatherNodes),
                ],
                listeners: &[],
                corrupt: false,
            })
        } else {
            Box::new(PermissionHooks)
        };
        mod_api::testing::with_dispatch(vec![ModEntry::new("permission_test", hooks)].into(), || {
            let mut world = World::default();
            world.permissions = Some(open(&world, Some("loopback.policy")).unwrap());
            let mut contexts = PermissionContexts::default();
            contexts.insert(&REGION, "garden".into());
            let resolve = |uuid| NODE.query(&world, PermissionTarget::Uuid(uuid), &contexts);
            assert_eq!(resolve(1), Ok(40), "guest {guest}");
            assert_eq!(
                resolve(2).unwrap_err().failure,
                PermissionQueryFailure::Handler("denied by test policy".into()),
            );
            assert_eq!(
                resolve(3).unwrap_err().failure,
                PermissionQueryFailure::Recursive
            );
            assert_eq!(resolve(4), Ok(80));
        });
    }
}

#[test]
fn a_corrupt_wasm_factory_gather_refuses_open() {
    mod_api::__private::initialize().unwrap();
    let _phase = mod_api::__private::PhaseOwner::scope(mod_api::__private::ModPhase::World);
    let guest = WasmMod {
        group: 0,
        subscribed: &[Some(HookId::PermissionGatherHandlers)],
        listeners: &[],
        corrupt: true,
    };
    mod_api::testing::with_dispatch(
        vec![ModEntry::new("permission_test", Box::new(guest))].into(),
        || {
            let error = open(&World::default(), Some("loopback.policy"))
                .err()
                .unwrap();
            assert!(error.contains("FactoryGather"), "{error}");
        },
    );
}
