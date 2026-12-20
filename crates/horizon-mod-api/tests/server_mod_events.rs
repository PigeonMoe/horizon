//! Dispatch server-only notifications and cancellable actions without opening a world.
#![cfg(feature = "testing")]

use mod_api::{
    __private::{ModActionEditCall, ModActionPreCall},
    Flow, Hooks, Host, ModActionEditEvent, ModActionPreEvent, ModEntry, ServerModEvent,
    dispatch_mod_action_edit, dispatch_mod_action_pre, dispatch_mod_event,
    testing::{FakeHost, with_mods},
};
use std::sync::{Arc, Mutex};

struct Listener(Arc<Mutex<Vec<String>>>);

#[mod_api::__subscriptions]
impl Hooks for Listener {
    fn mod_event(&self, _: &dyn Host, event: &ServerModEvent<'_>) {
        self.0
            .lock()
            .unwrap()
            .push(format!("{} {}", event.topic, event.payload_json));
    }

    fn mod_action_pre(&self, _: &dyn Host, event: &mut ModActionPreEvent<'_>) -> Flow {
        if event.topic == "slimefun:multiblock_interact" && event.payload_json == "false" {
            Flow::Cancel
        } else {
            Flow::Continue
        }
    }

    fn mod_action_edit(&self, _: &dyn Host, event: &mut ModActionEditEvent<'_>) -> Flow {
        assert_eq!(event.topic, "slimefun:guide_open");
        assert_eq!(event.context_json, "{}");
        assert_eq!(event.result_json.as_str(), r#""CHEAT_MODE""#);
        *event.result_json = r#""SURVIVAL_MODE""#.into();
        Flow::Continue
    }
}

#[test]
fn server_listeners_receive_ordered_notices_and_can_cancel_or_edit() {
    let notices = Arc::new(Mutex::new(Vec::new()));
    let listener = ModEntry::new("claims", Box::new(Listener(notices.clone())));
    let host = FakeHost::new();
    with_mods(vec![listener].into(), || {
        dispatch_mod_event(&host, "claims:leave", "1");
        dispatch_mod_event(&host, "claims:enter", "2");
        for (payload, expected) in [("true", false), ("false", true)] {
            let mut cancelled = false;
            dispatch_mod_action_pre(
                &host,
                ModActionPreCall {
                    topic: "slimefun:multiblock_interact",
                    payload_json: payload,
                    cancel: &mut cancelled,
                },
            );
            assert_eq!(cancelled, expected);
        }
        let mut result = r#""CHEAT_MODE""#.to_owned();
        let mut cancelled = false;
        dispatch_mod_action_edit(
            &host,
            ModActionEditCall {
                topic: "slimefun:guide_open",
                context_json: "{}",
                result_json: &mut result,
                cancel: &mut cancelled,
            },
        );
        assert!(!cancelled);
        assert_eq!(result, r#""SURVIVAL_MODE""#);
    });
    with_mods(Vec::<ModEntry>::new().into(), || {
        dispatch_mod_event(&host, "claims:enter", "3");
    });
    assert_eq!(
        *notices.lock().unwrap(),
        ["claims:leave 1", "claims:enter 2"]
    );
}
