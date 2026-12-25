//! Exercise an action's permission snapshot through a level or landing hook.
//! Neither reader has access to the server host or its mutable permission policy.
use super::PLAYER;
use mod_api::{
    __private::{BlockGrowthCandidatePreCall, BlockTriggerEntityPreCall, PlayerBlockIgnitePreCall},
    BlockPos, BlockState, LevelDimension, LevelHost, LevelRandomHost, LoopReader, LoopSide,
    OwningLoop, PermissionError, PermissionNode, PermissionRead, PermissionValue,
    PermissionValueType,
    entity::health::DamagePlayer,
};

pub(super) const PLATE: &str = "minecraft:oak_pressure_plate";
const POS: [i32; 3] = [-10, 65, 0];
const WORLD: &str = "minecraft:overworld";

struct Level {
    plate: BlockState,
    answer: Result<bool, PermissionError>,
}

impl LevelRandomHost for Level {}
impl LevelHost for Level {
    fn permission_query_snapshot(
        &self,
        node: &PermissionNode,
        uuid: u128,
    ) -> Result<PermissionRead, PermissionError> {
        assert_eq!(uuid, PLAYER);
        assert_eq!(node.name, "purtmarsarea.bypass");
        assert_eq!(node.value_type, PermissionValueType::Boolean);
        self.answer.map(|granted| PermissionRead {
            value: PermissionValue::Boolean(granted),
            builtin: false,
        })
    }

    fn block_state(&self, pos: [i32; 3]) -> Option<BlockState> {
        (pos == POS).then_some(self.plate)
    }

    fn state_block(&self, state: BlockState) -> Option<&str> {
        (state == self.plate).then_some(PLATE)
    }
}

struct EmptyReader;
impl LoopReader for EmptyReader {
    fn registry(&self, _: &str) -> Option<std::sync::Arc<[String]>> {
        None
    }
    fn setting(&self, _: &str, _: &str) -> Option<String> {
        None
    }
}

pub(super) fn check(plate: BlockState) {
    let player = DamagePlayer {
        uuid: PLAYER,
        name: "Visitor".into(),
        permission: 4,
        dimension: WORLD.into(),
        position: [-9.5, 65., 0.5],
    };
    let pos = BlockPos::new(POS[0], POS[1], POS[2]);
    for answer in [
        Ok(false),
        Ok(true),
        Ok(false),
        Err(PermissionError::HandlerFailed),
    ] {
        let mut level = Level { plate, answer };
        let denied = answer != Ok(true);
        for (kind, expected) in [("minecraft:cow", denied), ("minecraft:player", true)] {
            let mut cancel = false;
            mod_api::dispatch_entity_damage_target_pre(
                &mut level,
                WORLD,
                kind,
                player.position,
                true,
                Some(&player),
                &mut cancel,
            );
            assert_eq!(cancel, expected, "damage to {kind}, snapshot={answer:?}");
        }

        let mut cancel = false;
        mod_api::dispatch_block_trigger_entity_pre(
            &level,
            BlockTriggerEntityPreCall {
                dimension: LevelDimension::Overworld,
                pos,
                entity: 3,
                player: Some(PLAYER),
                name: &player.name,
                permission_level: 4,
                cancel: &mut cancel,
            },
        );
        assert_eq!(cancel, denied, "pressure plate, snapshot={answer:?}");

        let mut cancel = false;
        mod_api::dispatch_block_growth_candidate_pre(
            &level,
            BlockGrowthCandidatePreCall {
                dimension: LevelDimension::Overworld,
                origin: pos,
                pos,
                structure: false,
                fertilized: true,
                player: Some(PLAYER),
                name: &player.name,
                permission_level: 4,
                cancel: &mut cancel,
            },
        );
        assert_eq!(cancel, denied, "bone meal, snapshot={answer:?}");

        let mut cancel = false;
        mod_api::dispatch_player_block_ignite_pre(
            &level,
            PlayerBlockIgnitePreCall {
                dimension: LevelDimension::Overworld,
                pos,
                cause: "flint_and_steel",
                player: PLAYER,
                name: &player.name,
                permission_level: 4,
                cancel: &mut cancel,
            },
        );
        assert_eq!(cancel, denied, "player ignition, snapshot={answer:?}");

        let mut cancel = false;
        let lookup = |node: &PermissionNode, uuid| level.permission_query_snapshot(node, uuid);
        let landing =
            OwningLoop::new(LoopSide::Server, &EmptyReader).with_permission_reader(&lookup);
        mod_api::dispatch_farmland_trample_pre(
            &landing,
            WORLD,
            POS,
            Some(PLAYER),
            &player.name,
            4,
            &mut cancel,
        );
        assert_eq!(cancel, denied, "farmland, snapshot={answer:?}");
    }
    println!(
        "PurtmarsArea passed five snapshot permission hooks, grant, revocation, provider failure and PvP"
    );
}
