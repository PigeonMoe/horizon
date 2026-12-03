use crate::game::{Dim, native_entity_refs::tests::with_game};
use horizon_client::{chunk::Chunk, mobs::Mob};
use horizon_core::geometry::Vec3;
use mod_api::{EntityJoinLevelEvent, Flow, Hooks, LivingConversionPreEvent, ModEntry, ServerHost};
use std::sync::Arc;

const DENIED_SPAWN: u32 = 61;
const DENIED_TRANSFORM: u32 = 62;
const ALLOWED: u32 = 63;

struct PondProtection;

#[mod_api::__subscriptions]
impl Hooks for PondProtection {
    fn living_conversion_pre(
        &self,
        _: &mut dyn ServerHost,
        event: &mut LivingConversionPreEvent<'_>,
    ) -> Flow {
        if event.entity == DENIED_TRANSFORM {
            Flow::Cancel
        } else {
            Flow::Continue
        }
    }

    fn entity_join_level(
        &self,
        _: &mut dyn ServerHost,
        event: &mut EntityJoinLevelEvent<'_>,
    ) -> Flow {
        if event.kind == "minecraft:frog" && event.pos[0] < 5.0 {
            Flow::Cancel
        } else {
            Flow::Continue
        }
    }
}

/// Paper discards the tadpole once the conversion was accepted, even when
/// the frog's spawn is denied. Canceling the transform itself resets its age.
#[test]
#[ignore = "daily"]
fn tadpole_metamorphosis_distinguishes_transform_and_spawn_denials() {
    let mods = vec![ModEntry::new("pond-protection", Box::new(PondProtection))].into();
    mod_platform::testing::with_mods(mods, || {
        with_game(|game| {
            let save = tempfile::tempdir().unwrap();
            game.world_root = save.path().to_path_buf();
            game.enter_level(Dim::Overworld).unwrap();
            game.options.dedicated = Some(Vec::new());
            game.world
                .chunks
                .insert((0, 0), Arc::new(Chunk::empty(0, 0)));
            assert!(game.entity_ticking_area()(2, 0));
            let kind = game.res.mob_types().get("minecraft:tadpole").unwrap();
            for (id, x) in [
                (DENIED_SPAWN, 2.5),
                (DENIED_TRANSFORM, 6.5),
                (ALLOWED, 10.5),
            ] {
                let mut tadpole = Mob::new(id, kind.clone(), Vec3::new(x, 80.0, 0.5), 0.0);
                tadpole.extra.age = 23_999;
                tadpole.no_ai = true;
                tadpole.no_gravity = true;
                game.mobs.push(tadpole);
            }
            game.next_entity = ALLOWED;
            game.native_joins_flush(false, 0);
            game.audio.capture = Some(Vec::new());
            game.tick_creature_entities().unwrap();

            assert!(
                game.mobs
                    .iter()
                    .all(|mob| mob.id != DENIED_SPAWN || mob.removed)
            );
            let survivor = game
                .mobs
                .iter()
                .find(|mob| mob.id == DENIED_TRANSFORM)
                .unwrap();
            assert!(!survivor.removed);
            assert_eq!(survivor.extra.age, 0);
            assert!(game.mobs.iter().all(|mob| mob.id != ALLOWED || mob.removed));
            let frogs: Vec<_> = game
                .mobs
                .iter()
                .filter(|mob| !mob.removed && mob.kind.id == "minecraft:frog")
                .map(|mob| mob.position.x)
                .collect();
            assert_eq!(frogs, [10.5]);

            game.tick_creature_entities().unwrap();
            let sounds = game.audio.capture.take().unwrap();
            assert_eq!(
                sounds
                    .iter()
                    .filter(|sound| sound.event == "minecraft:entity.tadpole.grow_up")
                    .count(),
                3,
                "each outcome plays the growth sound once"
            );
        });
    });
}
