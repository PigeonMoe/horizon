//! Synchronous changes to the proposed result of another server mod's action.

pub trait Hooks {
    /// The publisher owns the topic and supplies immutable context. Replace `*event.result_json`
    /// to pass an updated proposal to the next listener in priority order. The publisher receives
    /// the final result only when it is valid JSON, fits in 64 KiB and the action is not cancelled.
    #[hook(
        side = "server",
        host = "read",
        contract = "cancel",
        out = "cancel",
        target = "horizon_client::game::native_hooks::mod_action_edit::Game<'_>::native_mod_action_edit"
    )]
    fn mod_action_edit(
        topic: &str,
        context_json: &str,
        result_json: &mut String,
        cancel: &mut bool,
    );
}
