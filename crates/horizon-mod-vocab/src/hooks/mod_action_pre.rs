//! A server mod asks listeners whether its proposed action may proceed.

pub trait Hooks {
    /// Runs synchronously before the publisher commits its action. The publisher owns the
    /// topic namespace. The payload is its validated JSON. Listeners have a read-only host
    /// and can cancel the action before the publisher changes player or world state.
    #[hook(
        side = "server",
        host = "read",
        contract = "cancel",
        out = "cancel",
        target = "horizon_client::game::native_hooks::mod_action_pre::Game<'_>::native_mod_action_pre"
    )]
    fn mod_action_pre(topic: &str, payload_json: &str, cancel: &mut bool);
}
