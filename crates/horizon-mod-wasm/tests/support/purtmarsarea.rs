//! Run a real packaged guest against the same in-memory file service as the
//! bulk-file fixture. The harness child owns the files for its entire lifetime.
use super::bulk_files;
#[path = "purtmarsarea/level_permissions.rs"]
mod level_permissions;
use mod_api::{
    __private::{
        DeviceBreakPreCall, DevicePlacementPreCall, EntityItemPlacePreCall, ExplosionBlocksCall,
        RiddenVehicleMovePreCall, parts_installation,
    },
    prelude::*,
    testing::FakeHost,
    *,
};

const PLAYER: u128 = 3;
const OLD_CLAIM: &str = "schema: 2
areas:
  00000000-0000-0000-0000-000000000001:
    world: world
    owner-uuid: 00000000-0000-0000-0000-000000000002
    owner-name: Owner
    volumes:
    - {x: -16, y: 64, z: 0, rx: 8, ry: 8, rz: 8, core: '0'}
    flags: {build: false, explosion: false, move: false, item-drop: false, leash: false, damage-animals: false, pvp: false, redstone: false}
";

#[derive(Default)]
struct AreaHost {
    game: FakeHost,
    files: bulk_files::World,
    admin: bool,
    bypass: bool,
    policy_failed: bool,
    transitions: Vec<Vec<(String, serde_json::Value)>>,
    titles: Vec<String>,
}

impl Host for AreaHost {
    fn backend(&self) -> Option<BackendRef<'_>> {
        Some(parts_installation::backend_ref(self))
    }
}
impl ServerHost for AreaHost {
    fn backend_mut(&mut self) -> Option<BackendMutRef<'_>> {
        Some(parts_installation::backend_mut_ref(self))
    }
}
impl Backend for AreaHost {}
impl BackendMut for AreaHost {}
impl PlayersClientBackend for AreaHost {}
impl PlayersClientBackendMut for AreaHost {}
mod_api::impl_backend_mut_areas!(AreaHost, except(players));
mod_api::impl_host_areas!(
    AreaHost,
    except(
        block_entities,
        block_states,
        config,
        entities,
        items,
        players
    )
);
mod_api::impl_server_host_areas!(
    AreaHost,
    except(boss_bars, config, mod_state, players, services)
);
mod_api::impl_backend_areas!(AreaHost, except(block_states, entities, levels, players));

// Slimefun checks the carrier and block entity for each position left in
// the explosion list, including positions outside the protected claim.
impl LevelsClientBackend for AreaHost {}
impl LevelsBackend for AreaHost {
    fn level_block(&self, level: LevelRef, pos: [i32; 3]) -> Option<BlockKey> {
        LevelsBackend::level_block(&self.game, level, pos)
    }
}

impl EntitiesHost for AreaHost {
    fn level(&self, dimension: &str) -> Option<LevelRef> {
        self.game.level(dimension)
    }
}

impl BlockEntitiesHost for AreaHost {
    fn block_entity(&self, level: LevelRef, pos: [i32; 3]) -> Option<BlockEntityRef> {
        self.game.block_entity(level, pos)
    }
}

impl ConfigHost for AreaHost {
    fn data_files(&self) -> &'static dyn ConfigFiles {
        self.files.data_files()
    }
}
impl ConfigServerHost for AreaHost {
    fn server_monotonic_millis(&self) -> u64 {
        5_000
    }
}

impl ItemsHost for AreaHost {
    fn item_key(&self, id: &Identifier) -> Option<ItemKey> {
        self.game.item_key(id)
    }
}
impl BlockStatesHost for AreaHost {
    fn block_state_id(&self, id: &str) -> Option<BlockState> {
        let block = mod_api::__private::block_key(id)?;
        Some(BlockStateRecord::new(block, 0).into())
    }
}
impl BlockStatesBackend for AreaHost {
    fn block_state_blocks_motion(&self, _: BlockState) -> Option<bool> {
        Some(true)
    }
    fn block_state_is_fallable(&self, _: BlockState) -> Option<bool> {
        Some(false)
    }
}

// Slimefun publishes its registry and removes any stale progress bars at startup.
impl ModStateServerHost for AreaHost {
    fn publish_mod_event(&mut self, _: &str, _: &str) -> bool {
        true
    }
    fn notify_mod_events(&mut self, topics: &[&str], payloads: &[&str]) -> bool {
        assert_eq!(topics.len(), payloads.len());
        self.transitions.push(
            topics
                .iter()
                .zip(payloads)
                .map(|(&topic, payload)| (topic.to_owned(), serde_json::from_str(payload).unwrap()))
                .collect(),
        );
        true
    }
}
impl BossBarsServerHost for AreaHost {
    fn boss_bars(&self) -> Vec<BossBarRef> {
        vec![]
    }
}

impl ServicesServerHost for AreaHost {
    fn commands(&mut self) -> &mut dyn Commands {
        self
    }
    fn levels(&self) -> &dyn Levels {
        self
    }
    fn players(&self) -> &dyn Players {
        self
    }
}
impl Players for AreaHost {
    fn server_players(&self) -> Vec<PlayerRef> {
        self.game.players.server_players()
    }
    fn player_by_name(&self, name: &str) -> Option<PlayerRef> {
        self.server_players().into_iter().find(|&player| {
            self.player_name(player)
                .is_some_and(|player_name| player_name.eq_ignore_ascii_case(name))
        })
    }
}
impl Levels for AreaHost {
    fn list_levels(&self) -> Vec<LevelRef> {
        Vec::new()
    }
}
impl Commands for AreaHost {
    fn feedback(&mut self, line: Text) -> Result<(), TextFormError> {
        self.game.commands.feedback(line)
    }
    fn refresh_commands(&mut self) {}
}
impl PlayersHost for AreaHost {
    fn player(&self, uuid: u128) -> Option<PlayerRef> {
        self.game.player(uuid)
    }
    fn permission_query_shared(
        &self,
        node: &PermissionNode,
        uuid: u128,
        contexts: &[PermissionContext],
    ) -> Result<PermissionRead, PermissionError> {
        assert_eq!(node.name, "purtmarsarea.bypass");
        assert!(contexts.is_empty());
        self.permission_query_read(node, uuid, contexts)
    }
}
impl EntitiesBackend for AreaHost {
    fn entity_position(&self, _: EntityRef) -> Option<[f64; 3]> {
        Some([-16.0, 64.0, 0.0])
    }
    fn entity_block_position(&self, entity: EntityRef) -> Option<[i32; 3]> {
        self.entity_position(entity)
            .map(|pos| pos.map(|v| v.floor() as i32))
    }
}
impl PlayersBackend for AreaHost {
    fn player_dimension(&self, player: PlayerRef) -> Option<Identifier> {
        self.game.player_dimension(player)
    }
    fn player_name(&self, player: PlayerRef) -> Option<String> {
        self.game.player_name(player)
    }
    fn player_permission_level(&self, _: PlayerRef) -> Option<u8> {
        Some(0)
    }
}
impl PlayersBackendMut for AreaHost {
    fn player_tell(&mut self, player: PlayerRef, _: Text) -> Result<bool, TextFormError> {
        assert_eq!(player.uuid(), PLAYER);
        Ok(true)
    }
    fn player_title_times(&mut self, _: PlayerRef, _: i32, _: i32, _: i32) -> bool {
        true
    }
    fn player_subtitle(&mut self, _: PlayerRef, _: Text) -> Result<bool, TextFormError> {
        Ok(true)
    }
    fn player_title(&mut self, _: PlayerRef, title: Text) -> Result<bool, TextFormError> {
        self.titles.push(title.plain());
        Ok(true)
    }
}
impl PlayersServerHost for AreaHost {
    fn permission_query_read(
        &self,
        node: &PermissionNode,
        player: u128,
        _: &[PermissionContext],
    ) -> Result<PermissionRead, PermissionError> {
        assert_eq!(player, PLAYER);
        let granted = match node.name.as_str() {
            "purtmarsarea.command.admin" => self.admin,
            "purtmarsarea.bypass" if self.policy_failed => {
                return Err(PermissionError::HandlerFailed);
            }
            "purtmarsarea.bypass" => self.bypass,
            name => panic!("unexpected permission {name}"),
        };
        Ok(PermissionRead {
            value: PermissionValue::Boolean(granted),
            builtin: false,
        })
    }
}

impl AreaHost {
    fn shared_permissions(&mut self) {
        const DIM: &str = "minecraft:overworld";
        const INSIDE: [f64; 3] = [-9.5, 65., 0.5];
        const BLOCK: [i32; 3] = [-10, 65, 0];
        let attacker = mod_api::entity::health::DamagePlayer {
            uuid: PLAYER,
            name: "Visitor".into(),
            permission: 4,
            dimension: DIM.into(),
            position: INSIDE,
        };
        // No ticks or player reloads between policy changes. An explicit denial
        // or an unavailable policy must beat both operator and admin status.
        for (grant, failed, denied) in [
            (false, false, true),
            (true, false, false),
            (false, false, true),
            (true, true, true),
        ] {
            self.bypass = grant;
            self.policy_failed = failed;
            let check = |label: &str, dispatch: &dyn Fn(&mut bool)| {
                let mut cancel = false;
                dispatch(&mut cancel);
                assert_eq!(cancel, denied, "{label}, bypass={grant}, failed={failed}");
            };
            check("entity placement", &|cancel| {
                mod_api::dispatch_entity_item_place_pre(
                    self,
                    EntityItemPlacePreCall {
                        dimension: DIM,
                        kind: "minecraft:armor_stand",
                        position: INSIDE,
                        player: PLAYER,
                        cancel,
                    },
                )
            });
            check("leash removal", &|cancel| {
                mod_api::dispatch_player_leash_change_pre(
                    self, PLAYER, 81, DIM, INSIDE, false, cancel,
                )
            });
            check("harmful potion on animal", &|cancel| {
                mod_api::dispatch_player_harmful_potion_target(
                    self,
                    PLAYER,
                    DIM,
                    81,
                    "minecraft:cow",
                    INSIDE,
                    cancel,
                )
            });
            check("vehicle damage", &|cancel| {
                mod_api::dispatch_vehicle_damage_pre(
                    self,
                    82,
                    "minecraft:minecart",
                    DIM,
                    INSIDE,
                    Some(&attacker),
                    cancel,
                )
            });

            let mut pvp = false;
            mod_api::dispatch_player_harmful_potion_target(
                self,
                PLAYER,
                DIM,
                83,
                "minecraft:player",
                INSIDE,
                &mut pvp,
            );
            assert!(pvp, "area PvP applies even with bypass");

            // A device may run after its owner disconnects. The saved UUID
            // must still reach the provider even without an online handle.
            let online = std::mem::take(&mut self.game.players);
            assert!(self.player(PLAYER).is_none());
            check("offline device placement", &|cancel| {
                mod_api::dispatch_device_placement_pre(
                    self,
                    DevicePlacementPreCall {
                        owner: PLAYER,
                        operator: true,
                        dimension: DIM,
                        pos: BLOCK,
                        cancel,
                    },
                )
            });
            check("offline device break", &|cancel| {
                mod_api::dispatch_device_break_pre(
                    self,
                    DeviceBreakPreCall {
                        owner: PLAYER,
                        operator: true,
                        dimension: DIM,
                        pos: BLOCK,
                        cancel,
                    },
                )
            });
            self.game.players = online;
        }
        self.bypass = false;
        self.policy_failed = false;
        println!(
            "PurtmarsArea passed shared permission checks for six hooks, grant, revocation, provider failure and PvP"
        );
    }

    fn drop_denied(&mut self, x: f64) -> bool {
        let mut cancel = false;
        mod_api::dispatch_player_drop_pre(
            self,
            PLAYER,
            "minecraft:overworld",
            [x, 65.25, 0.5],
            &mut cancel,
        );
        cancel
    }

    fn ride_into_claim(&self) -> (bool, bool) {
        let mut cancel = false;
        let mut rollback = false;
        mod_api::dispatch_ridden_vehicle_move_pre(
            self,
            RiddenVehicleMovePreCall {
                player: PLAYER,
                vehicle: 99,
                dimension: "minecraft:overworld",
                from: [-7., 64., 0.],
                to: [-8., 64., 0.],
                guest_driver: None,
                driver_move_from: None,
                paper_rollback: &mut rollback,
                cancel: &mut cancel,
            },
        );
        (cancel, rollback)
    }

    fn command(&mut self, root: &str, verb: &str, expected: &str) {
        self.run(root, verb, vec![], expected);
    }

    fn run(&mut self, root: &str, verb: &str, args: Vec<CommandArgument>, expected: &str) {
        let source = CommandSource::Player {
            player: self.player(PLAYER).unwrap(),
            permission: PermissionLevel::All,
        };
        let command = CommandInvocation::new(
            vec![root.into(), verb.into()],
            args,
            DimensionKey::OVERWORLD,
            [0.0; 3],
        );
        let mut ran = false;
        mod_api::dispatch_run_mod_command(self, &source, &command, &mut ran);
        assert!(ran, "missing {root} {verb}");
        let feedback = std::mem::take(&mut self.game.commands.feedback);
        assert_eq!(feedback.len(), 1, "{root} {verb}");
        let line = feedback[0].plain();
        assert!(line.contains(expected), "{root} {verb}: {line}");
    }

    fn blast(&mut self, positions: &[[i32; 3]], protected: bool) {
        let mut blocks = positions.to_vec();
        let mut cancel = false;
        mod_api::dispatch_explosion_blocks(
            self,
            ExplosionBlocksCall {
                dimension: "minecraft:overworld",
                source_id: "minecraft:tnt",
                entity_source: true,
                origin: [0, 64, 0],
                local_second: 3600,
                blocks: &mut blocks,
                cancel: &mut cancel,
            },
        );
        assert_eq!(cancel, protected, "{positions:?}");
        assert_eq!(blocks, if protected { &[][..] } else { positions });
    }
}

// Keep older packages testable on the same engine. Unversioned development
// builds exercise all the current checks.
fn package_revision() -> u32 {
    let root = std::path::PathBuf::from(std::env::var_os("HORIZON_SLIMEFUN_TEST_ROOT").unwrap());
    let path = root
        .join(horizon_mod_package::mod_list::DIR)
        .join("purtmarsarea.hmod");
    let version = horizon_mod_package::Package::read(&path)
        .unwrap()
        .manifest
        .version;
    version
        .strip_prefix("2.1.1-horizon.")
        .and_then(|n| n.parse::<u32>().ok())
        .unwrap_or(u32::MAX)
}

pub(super) fn check() {
    let mut host = AreaHost::default();
    let revision = package_revision();
    let permission_reads = revision >= 36;
    // Block state arguments sent back by a guest are validated against the
    // installed registry. Only one state per test block is needed.
    mod_api::__private::resolve_block_keys(
        ["minecraft:white_stained_glass", level_permissions::PLATE],
        |_| {
            horizon_mod_runtime::block_definitions::BlockDefinition::new(
                &[&std::collections::BTreeMap::new()],
                0,
            )
            .map_err(|error| format!("{error:?}"))
        },
    )
    .unwrap();
    let mut registered = vec![];
    mod_api::dispatch_register_commands(&mut host, &mut registered);
    for root in ["purtmarsarea", "pa", "area"] {
        for verb in ["status", "reload", "menu", "travel", "import"] {
            let usage = format!("{root} {verb}");
            assert_eq!(
                registered.iter().filter(|cmd| cmd.usage == usage).count(),
                1,
                "{usage}"
            );
        }
    }
    let mut recipes = vec![];
    mod_api::dispatch_data_pack_files(&mut host, &mut recipes);
    let (_, json) = recipes
        .iter()
        .find(|(name, _)| name == "recipe/purtmarsarea:starter_core")
        .unwrap();
    let recipe: serde_json::Value = serde_json::from_slice(json).unwrap();
    assert_eq!(
        recipe["result"]["components"]["minecraft:custom_data"]["PublicBukkitValues"]["purtmarsarea:core"],
        "starter"
    );

    let files = host.data_files();
    let areas = ConfigPath::new("areas.yml").unwrap();
    let config = ConfigPath::new("config.yml").unwrap();
    files.write(&areas, OLD_CLAIM.as_bytes()).unwrap();
    let verified = ConfigPath::new("verified-players.json").unwrap();
    files
        .write(
            &verified,
            br#"{"offline":["00000000-0000-0000-0000-000000000004","Offline"]}"#,
        )
        .unwrap();
    let mut nodes = vec![];
    mod_api::dispatch_permission_gather_server_nodes(&host, &mut nodes);
    for name in ["command.admin", "bypass", "create", "bypass.world"] {
        let key = format!("purtmarsarea.{name}");
        assert_eq!(
            nodes.iter().filter(|d| d.node.name == key).count(),
            1,
            "{key}"
        );
    }
    if permission_reads {
        let mut level_nodes = vec![];
        mod_api::dispatch_permission_gather_level_nodes(&host, &mut level_nodes);
        assert_eq!(
            level_nodes,
            [PermissionNode::new(
                "purtmarsarea.bypass",
                PermissionValueType::Boolean
            )]
        );
    }
    mod_api::dispatch_server_started(&mut host, true);
    assert!(!files.read(&config).unwrap().is_empty());
    host.game.join(PLAYER, 3).name = "Visitor".into();
    host.command("pa", "status", "需要管理员权限");
    host.admin = true;
    host.command("area", "status", "领地 1 | 正常");
    // A live admin grant does not bypass movement protection. Both the guest
    // cancellation and the Paper rollback flag must cross the WASM boundary.
    assert_eq!(host.ride_into_claim(), (true, true));
    // Both the drop key and a backed menu throw use the spawn position.
    // The negative fractional coordinate belongs to the inclusive boundary.
    assert!(host.drop_denied(-7.5));
    assert!(!host.drop_denied(-7.0));
    host.bypass = true;
    assert!(!host.drop_denied(-7.5));
    assert_eq!(host.ride_into_claim(), (false, false));
    host.bypass = false;
    assert!(host.drop_denied(-7.5));
    assert_eq!(host.ride_into_claim(), (true, true));

    println!("PurtmarsArea PASSED manual drop boundary and bypass checks");

    if revision >= 37 {
        for (bypass, dimension, denied) in [
            (false, "minecraft:overworld", true),
            (false, "minecraft:the_nether", false),
            (true, "minecraft:overworld", false),
            (false, "minecraft:overworld", true),
        ] {
            host.bypass = bypass;
            let mut cancel = false;
            let mut landing = [-7.5, 64.0, 0.0];
            mod_api::dispatch_spread_players_teleport(
                &mut host,
                dimension,
                3,
                Some(PLAYER),
                [0.0, 64.0, 0.0],
                &mut landing,
                &mut cancel,
            );
            assert_eq!(cancel, denied, "{dimension}, bypass={bypass}");
            assert_eq!(landing, [-7.5, 64.0, 0.0]);
        }
        println!("PurtmarsArea passed spreadplayers dimension, boundary and bypass checks");
    }

    if permission_reads {
        host.shared_permissions();
        level_permissions::check(host.block_state_id(level_permissions::PLATE).unwrap());
    }

    // Inclusive Paper radius. A single hit vetoes the whole batch, including
    // the separate fire pass, but protection must stop at the exact boundary.
    let outside = [-7, 64, 0];
    let edge = [-8, 64, 0];
    host.blast(&[outside], false);
    host.blast(&[outside, edge], true);
    host.command("purtmarsarea", "save", "领地数据已保存");
    assert_eq!(
        files
            .read(&ConfigPath::new("areas.yml.bak").unwrap())
            .unwrap(),
        OLD_CLAIM.as_bytes()
    );
    let saved = files.read(&areas).unwrap();
    assert!(saved.starts_with(b"schema: 3"));
    // The verified cache is imported once. The offline member must still be
    // addressable by name on a fresh start without the migration file.
    files.delete(&verified).unwrap();
    mod_api::dispatch_server_stopping(&mut host, true);
    mod_api::dispatch_server_started(&mut host, true);
    host.command("pa", "status", "领地 1 | 正常");
    assert!(host.drop_denied(-7.5));
    host.blast(&[edge], true);
    host.blast(&[outside], false);

    // A broken reload must protect even the wilderness and preserve the file.
    let broken = b"schema: 3\nareas: [invalid]";
    files.write(&areas, broken).unwrap();
    host.command("pa", "reload", "保护锁定");
    host.blast(&[outside], true);
    assert_eq!(files.read(&areas).unwrap(), broken);
    files.write(&areas, &saved).unwrap();
    host.command("pa", "reload", "配置与领地数据已载入");
    host.blast(&[outside], false);
    host.blast(&[edge], true);

    let legacy = ConfigPath::new("legacy-save/world.yml").unwrap();
    let record = b"32,64,0: {owner: Owner, size: {x: 8, y: 8, z: 8}, index: 0}\n";
    files.write(&legacy, record).unwrap();
    host.command("pa", "import", "旧数据已导入");
    assert_eq!(files.read(&legacy).unwrap(), record);
    host.command("pa", "reload", "配置与领地数据已载入");
    host.command("pa", "status", "领地 2 | 正常");
    host.blast(&[[33, 64, 0]], true);
    let member = || {
        vec![CommandArgument::new(
            "member".into(),
            CommandArgumentValue::Custom {
                kind: "purtmarsarea:completion_word".into(),
                value: "OFFLINE".into(),
            },
        )]
    };
    host.run("pa", "add", member(), "成员已更新");
    let updated = String::from_utf8(files.read(&areas).unwrap()).unwrap();
    assert!(updated.contains("00000000-0000-0000-0000-000000000004"));
    host.command("pa", "reload", "配置与领地数据已载入");
    host.run("pa", "add", member(), "已是领地主人或成员");
    mod_api::dispatch_player_position_committed(
        &mut host,
        PLAYER,
        "minecraft:overworld",
        [-16., 64., 0.],
        "minecraft:overworld",
        [32., 64., 0.],
    );
    assert_eq!(host.titles, ["私人领地"]);
    let [batch] = host.transitions.as_slice() else {
        panic!("expected both notifications in one batch");
    };
    let [(leave, departed), (enter, arrived)] = batch.as_slice() else {
        panic!("missing one side of the claim transition");
    };
    assert_eq!(leave, "purtmarsarea:area_leave");
    assert_eq!(enter, "purtmarsarea:area_enter");
    assert_eq!(departed["player"]["name"], "Visitor");
    assert_eq!(
        departed["area"]["id"],
        "00000000-0000-0000-0000-000000000001"
    );
    assert_ne!(departed["area"]["id"], arrived["area"]["id"]);
    assert_eq!(arrived["area"]["world"], "world");
    println!(
        "PurtmarsArea passed recipe, permission, command, protection, YAML migration, reload and transition checks"
    );
}
