use super::*;

impl Game<'_> {
    pub(in crate::game) fn native_backed_menu_click_pre(
        &self,
        call: mod_api::__private::BackedMenuClickPreCall<'_>,
    ) {
        self.fire_backed_menu_click_pre(call);
    }
}
