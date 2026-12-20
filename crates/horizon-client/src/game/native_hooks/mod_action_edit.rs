use super::*;

impl Game<'_> {
    pub(in crate::game) fn native_mod_action_edit(
        &self,
        call: mod_api::__private::ModActionEditCall<'_>,
    ) {
        self.fire_mod_action_edit(call);
    }
}
