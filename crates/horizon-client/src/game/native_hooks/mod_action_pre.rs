use super::*;

impl Game<'_> {
    pub(in crate::game) fn native_mod_action_pre(
        &self,
        call: mod_api::__private::ModActionPreCall<'_>,
    ) {
        self.fire_mod_action_pre(call);
    }
}
