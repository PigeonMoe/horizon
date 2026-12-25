//! A player's final decision to eat or drink.

pub trait Hooks {
    /// The server is about to consume the current stack in this player's hand.
    /// Runs once before hunger, effects, statistics, cooldowns, remainders and
    /// the completion packet. Includes instant consumption and an item whose
    /// use was run out early by a tick listener. Does not run for mobs, a
    /// release, client prediction or a non-consumable such as a spyglass.
    ///
    /// Cancel to end the use without consuming anything. The ordinary
    /// `living_entity_use_item_finish` notification is not sent for a veto.
    /// A listener's edits to the held stack are preserved and also invalidate
    /// the pending consumption.
    #[hook(
        side = "server",
        contract = "cancel",
        out = "cancel",
        cancellable = true,
        neoforge = "none (before player consumption)",
        paper = "PlayerItemConsumeEvent",
        target = "horizon_client::game::native_hooks::player_item_consume_pre::Game<'_>::native_player_item_consume_pre"
    )]
    fn player_item_consume_pre(player: PlayerRef, hand: Hand, stack: &ItemStack, cancel: &mut bool);
}
