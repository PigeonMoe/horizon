//! Notifications exchanged by mods on one authoritative server.

pub trait Hooks {
    /// A mod published a notification to its own namespaced `topic`. The `payload_json`
    /// contains the exact JSON the mod submitted. A ready server delivers events from
    /// `notify_mod_events` immediately, in batch order. It delivers queued events from
    /// `publish_mod_event` in FIFO order at the end of its ticks.
    #[hook(
        side = "server",
        contract = "listen",
        host = "read",
        shared_event = "ServerModEvent"
    )]
    fn mod_event();
}
