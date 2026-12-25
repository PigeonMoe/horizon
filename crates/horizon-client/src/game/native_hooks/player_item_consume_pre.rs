use super::*;
use crate::game::api_values::TryIntoApi;

impl Game<'_> {
    pub(in crate::game) fn native_player_item_consume_pre(
        &mut self,
        call: mod_api::__private::PlayerItemConsumePreCall<'_>,
    ) {
        self.fire_player_item_consume_pre(call);
    }

    pub(in crate::game) fn consumption_refused(&mut self, stack: &ItemStack) -> bool {
        if !self.native_authoritative()
            || !mod_api::__private::listened(mod_api::HookId::PlayerItemConsumePre)
        {
            return false;
        }
        let Some(player) = self.native_acting_player() else {
            return false;
        };
        let Ok(snapshot) = stack.try_into_api() else {
            return true;
        };
        let slot = self.held_slot();
        let using = self.using;
        let mut cancel = false;
        self.native_player_item_consume_pre(mod_api::__private::PlayerItemConsumePreCall {
            player,
            hand: self.hand,
            stack: &snapshot,
            cancel: &mut cancel,
        });
        // A listener may release the use, swap slots or replace the stack.
        // Never apply the old effects to, or shrink, its replacement.
        cancel || self.using != using || self.held_slot() != slot || self.held() != Some(stack)
    }
}
