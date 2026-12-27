mod api {
    pub(super) use super::super::BlockEntityRef;

    pub enum FurnaceProcessStage {
        Progress { elapsed: i32, total: i32 },
    }
}

#[test]
fn furnace_listeners_apply_progress_changes_to_the_same_cooking_operation() {
    use generated::mod_api::FurnaceProcessStage;
    struct Multiplier;
    #[mod_api::__subscriptions]
    impl Hooks for Multiplier {
        fn furnace_process(&self, _: &dyn Host, event: &mut FurnaceProcessEvent<'_>) {
            assert_eq!(event.game_time, 42);
            let FurnaceProcessStage::Progress { elapsed, total } = event.stage;
            *elapsed = (*elapsed * 2).min(*total - 1);
        }
    }
    install(
        vec![
            ModEntry::new("first", Box::new(Multiplier)),
            ModEntry::new("second", Box::new(Multiplier)),
        ]
        .into(),
    );
    let mut stage = FurnaceProcessStage::Progress {
        elapsed: 4,
        total: 12,
    };
    dispatch_furnace_process(&TestHost, BlockEntityRef, 42, &mut stage);
    let FurnaceProcessStage::Progress { elapsed, total } = stage;
    assert_eq!((elapsed, total), (11, 12));
}
