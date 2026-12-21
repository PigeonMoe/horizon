use super::*;

impl Game<'_> {
    pub(in crate::game) fn native_explosion_blocks(
        &mut self,
        call: mod_api::__private::ExplosionBlocksCall<'_>,
    ) {
        self.fire_explosion_blocks(call);
    }
}
