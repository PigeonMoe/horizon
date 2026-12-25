use super::*;

impl Game<'_> {
    pub(in crate::game) fn native_menu_input_pre(
        &mut self,
        call: mod_api::__private::MenuInputPreCall<'_>,
    ) {
        self.fire_menu_input_pre(call);
    }
}
