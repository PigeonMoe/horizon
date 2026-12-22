//! Native menu bindings. Held and mod containers, shared block inventories,
//! entity handlers and mod slots use the storage's transaction journal.
//! Decorations preserve the mod's display stack without exposing an item.
use crate::{
    BlockEntityRef, BlockKey, Capability, ENTITY_ITEMS, EntityRef, Hand, ITEM_ITEMS, ITEMS,
    ItemPlace, ItemResource, LevelRef, PlaceProvider, PlayerRef, ResourceHandler, ServerHost,
    Transaction,
};
use std::sync::Arc;

/// The underlying storage of a [`MenuSlotPlace`]: a held container's slot, an entity's item
/// handler slot, or a mod place's container slot. Used directly by [`MenuSlotPlace::Result`] to
/// declare a take-only result slot over any of those storage kinds without nesting.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, horizon_mod_api_macros::Wire)]
pub enum MenuSlotStorage {
    /// Slot `slot` of the container inside the stack the menu's player holds in `hand`.
    HeldItem {
        /// The hand holding the container.
        hand: Hand,
        /// The slot's index in the container.
        slot: usize,
    },
    /// Slot `slot` of `entity`'s [`ENTITY_ITEMS`] handler.
    EntityItems {
        /// The entity holding the inventory.
        entity: EntityRef,
        /// The slot's index in the handler.
        slot: usize,
    },
    /// Slot `slot` of the container inside the stack at [`ItemPlace::Mod`].
    ModItem {
        /// The place provider's registered name.
        provider: &'static str,
        /// The provider's own key for the place.
        key: u64,
        /// The slot's index in the container.
        slot: usize,
    },
    /// A display or button slot supplied by the mod. It does not accept inventory moves.
    Decoration,
    /// A slot of the current block entity's unsided [`ITEMS`] capability. This binds to a
    /// block entity generation, so replacing it at the same position closes the menu.
    BlockEntityItems {
        /// The block entity holding the inventory.
        entity: BlockEntityRef,
        /// The slot in its item handler.
        slot: usize,
        /// False for slots that the player can extract from but cannot fill, such as outputs.
        allow_insert: bool,
    },
    /// A slot of a block capability without a block entity. The provider must stop resolving
    /// when its inventory is gone. The owning mod invalidates viewers if an identical carrier
    /// and its inventory are both replaced before the menu is checked again.
    BlockItems {
        /// The inventory's level.
        level: LevelRef,
        /// The block providing the inventory.
        pos: [i32; 3],
        /// The carrier block's identity. Properties may change while the menu is open.
        expected_block: BlockKey,
        /// The slot in its item handler.
        slot: usize,
        /// Whether players can place items in the slot through this menu.
        allow_insert: bool,
    },
    /// A slot of a registered mod place provider. Other viewers can show the same storage.
    /// Disabled providers or keys that no longer resolve close the menu.
    ModSlot {
        /// Name passed to `Registrar::place_provider`.
        provider: &'static str,
        /// The provider's own key for this slot.
        key: u64,
    },
}

/// The storage one container slot of a mod menu opened with no block shows
/// ([`MenuSlotBacking::Place`](crate::MenuSlotBacking::Place)).
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, horizon_mod_api_macros::Wire)]
pub enum MenuSlotPlace {
    /// Slot `slot` of the container inside the stack the menu's player holds in `hand`, through
    /// that stack's [`ITEM_ITEMS`] handler: a backpack's contents (`StackCopySlot`). The menu
    /// closes once the hand holds no such container, and the player's inventory
    /// slot that holds it takes no click while the menu is open, so the stack can't go into
    /// itself. The stack is bound when the slots are backed: the menu closes, before the next
    /// click or at the next change notice, once that inventory slot no longer holds it (another
    /// stack put in its place, the selected hotbar slot changed).
    HeldItem {
        /// The hand holding the container.
        hand: Hand,
        /// The slot's index in the container.
        slot: usize,
    },
    /// Slot `slot` of `entity`'s [`ENTITY_ITEMS`] handler, as a mod's provider answers it for that
    /// entity (`ResourceHandlerSlot`). The menu closes once the entity is gone, found before the
    /// next click or at the next change notice.
    EntityItems {
        /// The entity holding the inventory.
        entity: EntityRef,
        /// The slot's index in the handler.
        slot: usize,
    },
    /// Slot `slot` of the container inside the stack at the mod place
    /// [`ItemPlace::Mod { provider, key }`](ItemPlace::Mod), through that stack's [`ITEM_ITEMS`]
    /// handler: a backpack worn in an accessory slot (`StackCopySlot` over a mod's
    /// `ItemAccess`). The stack is bound when the slots are backed, as [`HeldItem`](Self::HeldItem)'s:
    /// the menu closes, before the next click or at the next change notice, once the place holds
    /// no container or another stack. A click that would take the stack out of its place (the
    /// place is one of the menu's slots, such as a provider that keeps it in the player's
    /// inventory) is undone whole, so the stack can't go into itself.
    ModItem {
        /// The place provider's registered name.
        provider: &'static str,
        /// The provider's own key for the place.
        key: u64,
        /// The slot's index in the container.
        slot: usize,
    },
    /// A take-only result slot backed by `MenuSlotStorage`: players can take or shift-click
    /// items out of it, but cannot place or swap items into it, and quick-move from the player's
    /// inventory skips it. Changes to a result slot do not trigger `menu_slot_changed`.
    Result(MenuSlotStorage),
    /// A display or button slot supplied by the mod. It does not accept inventory moves.
    Decoration,
    /// A slot of the current block entity's unsided [`ITEMS`] capability. This binds to a
    /// block entity generation, so replacing it at the same position closes the menu.
    BlockEntityItems {
        /// The block entity holding the inventory.
        entity: BlockEntityRef,
        /// The slot in its item handler.
        slot: usize,
        /// False for slots that the player can extract from but cannot fill, such as outputs.
        allow_insert: bool,
    },
    /// A slot of a block capability without a block entity. The provider must stop resolving
    /// when its inventory is gone. The owning mod invalidates viewers if an identical carrier
    /// and its inventory are both replaced before the menu is checked again.
    BlockItems {
        /// The inventory's level.
        level: LevelRef,
        /// The block providing the inventory.
        pos: [i32; 3],
        /// The carrier block's identity. Properties may change while the menu is open.
        expected_block: BlockKey,
        /// The slot in its item handler.
        slot: usize,
        /// Whether players can place items in the slot through this menu.
        allow_insert: bool,
    },
    /// A slot of a registered mod place provider. Other viewers can show the same storage.
    /// Disabled providers or keys that no longer resolve close the menu.
    ModSlot {
        /// Name passed to `Registrar::place_provider`.
        provider: &'static str,
        /// The provider's own key for this slot.
        key: u64,
    },
}

/// Why [`PlayerRef::back_mod_menu_slots`] backed nothing; the menu and its slots stay as they
/// were.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, horizon_mod_api_macros::Wire)]
pub enum MenuSlotBackRefusal {
    /// The player is not online here (also a host with no game behind it), or `window` is not
    /// the menu they have open.
    NoPlayerOrWindow,
    /// The open window already has a vanilla inventory or another kind of
    /// backing and cannot be bound to a mod's storage.
    UnsupportedMenu,
    /// More places than the menu has container slots.
    TooManyPlaces,
    /// `places[index]` names no storage now (no container in that hand or at that mod place,
    /// the entity gone or without an item handler, a slot past the handler's size).
    PlaceUnresolved {
        /// The place's index in `places`.
        index: usize,
    },
}

impl crate::NoBackend for MenuSlotBackRefusal {
    /// No game behind the host: no player is online there.
    fn no_backend() -> Self {
        Self::NoPlayerOrWindow
    }
}

impl MenuSlotPlace {
    /// Marks this place as a take-only result slot (`MenuSlotPlace::Result`).
    pub const fn into_result(self) -> Self {
        Self::Result(self.storage())
    }

    /// Whether this place is a take-only result slot.
    pub const fn is_result(self) -> bool {
        matches!(self, Self::Result(_))
    }

    /// The underlying storage backing this slot, unwrapping [`Self::Result`] if present.
    pub const fn storage(self) -> MenuSlotStorage {
        match self {
            Self::HeldItem { hand, slot } => MenuSlotStorage::HeldItem { hand, slot },
            Self::EntityItems { entity, slot } => MenuSlotStorage::EntityItems { entity, slot },
            Self::ModItem {
                provider,
                key,
                slot,
            } => MenuSlotStorage::ModItem {
                provider,
                key,
                slot,
            },
            Self::Result(storage) => storage,
            Self::Decoration => MenuSlotStorage::Decoration,
            Self::BlockEntityItems {
                entity,
                slot,
                allow_insert,
            } => MenuSlotStorage::BlockEntityItems {
                entity,
                slot,
                allow_insert,
            },
            Self::BlockItems {
                level,
                pos,
                expected_block,
                slot,
                allow_insert,
            } => MenuSlotStorage::BlockItems {
                level,
                pos,
                expected_block,
                slot,
                allow_insert,
            },
            Self::ModSlot { provider, key } => MenuSlotStorage::ModSlot { provider, key },
        }
    }

    /// The handler this place reads and writes, and the index in it, for the menu of `player`;
    /// None once it no longer resolves. It builds no [`ItemPlace`] on the way.
    pub(crate) fn handler(
        self,
        host: &mut dyn ServerHost,
        player: PlayerRef,
    ) -> Option<(Capability<dyn ResourceHandler<ItemResource>>, usize)> {
        match self.storage() {
            MenuSlotStorage::HeldItem { hand, slot } => {
                // The inventory slot holding the hand's stack (`forPlayerSlot`), not the hand
                // as an interaction reaches it (`forPlayerInteraction`): a creative player's
                // hand would keep the old stack and take the rewritten one as another.
                let index = match hand {
                    Hand::Off => -106,
                    _ => i32::try_from(player.selected_slot(host)?).ok()?,
                };
                let held = ItemPlace::PlayerSlot {
                    player: player.uuid(),
                    slot: index,
                };
                Some((held.capability(host, &ITEM_ITEMS)?, slot))
            }
            MenuSlotStorage::EntityItems { entity, slot } => {
                Some((entity.capability(host, &ENTITY_ITEMS, ())?, slot))
            }
            MenuSlotStorage::ModItem {
                provider,
                key,
                slot,
            } => {
                let place = ItemPlace::Mod { provider, key };
                Some((place.capability(host, &ITEM_ITEMS)?, slot))
            }
            MenuSlotStorage::Decoration => None,
            MenuSlotStorage::BlockEntityItems { entity, slot, .. } => {
                let level = entity.level;
                let pos = entity.position;
                if host.block_entity(level, pos) != Some(entity)
                    || player.entity().level(host) != Some(level)
                {
                    return None;
                }
                Some((level.capability(host, &ITEMS, pos, None)?, slot))
            }
            MenuSlotStorage::BlockItems {
                level,
                pos,
                expected_block,
                slot,
                ..
            } => {
                if player.entity().level(host) != Some(level)
                    || level.block_state(host, pos)?.block() != expected_block
                {
                    return None;
                }
                Some((level.capability(host, &ITEMS, pos, None)?, slot))
            }
            MenuSlotStorage::ModSlot { provider, key } => {
                let (provider, owner) = host.capability_providers().place_provider(provider)?;
                let _scope = crate::mark_mod(owner, "menu_slot_exists");
                if !provider.menu_slot_exists(host, key) {
                    return None;
                }
                Some((
                    Capability {
                        handler: Box::new(ModMenuSlot { provider, key }),
                        owner: Some(owner),
                    },
                    0,
                ))
            }
        }
    }

    /// A display/button slot has its own icon and never stores an item.
    pub const fn is_decoration(self) -> bool {
        matches!(self.storage(), MenuSlotStorage::Decoration)
    }

    /// Whether the menu accepts insertion through this backing, before handler filters.
    pub const fn allows_insertion(self) -> bool {
        !self.is_result()
            && !matches!(
                self.storage(),
                MenuSlotStorage::Decoration
                    | MenuSlotStorage::BlockEntityItems {
                        allow_insert: false,
                        ..
                    }
                    | MenuSlotStorage::BlockItems {
                        allow_insert: false,
                        ..
                    }
            )
    }

    /// Whether this place still names storage, for the menu of `player`: false closes the menu.
    pub fn resolves(self, host: &mut dyn ServerHost, player: PlayerRef) -> bool {
        self.is_decoration()
            || self
                .handler(host, player)
                .is_some_and(|(handler, slot)| handler.with_handler(|h| slot < h.size(host)))
    }

    /// Storage-side limit for a proposed insertion. A drag needs the set of
    /// accepting slots before dividing the stack, without doing trial writes.
    pub fn insertion_limit(
        self,
        host: &mut dyn ServerHost,
        player: PlayerRef,
        item: &ItemResource,
    ) -> u32 {
        if !self.allows_insertion() {
            return 0;
        }
        let Some((handler, slot)) = self.handler(host, player) else {
            return 0;
        };
        handler.with_handler(|h| {
            if slot < h.size(host) && h.is_valid(host, slot, item) {
                h.capacity(host, slot, item)
            } else {
                0
            }
        })
    }
}

struct ModMenuSlot {
    provider: Arc<dyn PlaceProvider>,
    key: u64,
}

impl ResourceHandler<ItemResource> for ModMenuSlot {
    fn size(&self, _: &mut dyn ServerHost) -> usize {
        1
    }

    fn resource(&self, host: &mut dyn ServerHost, _: usize) -> Option<ItemResource> {
        Some(ItemResource::of(&self.provider.stack(host, self.key)?))
    }

    fn amount(&self, host: &mut dyn ServerHost, _: usize) -> u32 {
        self.provider
            .stack(host, self.key)
            .map_or(0, |stack| stack.count())
    }

    fn capacity(&self, host: &mut dyn ServerHost, _: usize, resource: &ItemResource) -> u32 {
        self.provider.menu_slot_capacity(host, self.key, resource)
    }

    fn insert(
        &self,
        host: &mut dyn ServerHost,
        tx: &Transaction,
        _: usize,
        resource: &ItemResource,
        amount: u32,
    ) -> u32 {
        self.provider.insert(host, tx, self.key, resource, amount)
    }

    fn extract(
        &self,
        host: &mut dyn ServerHost,
        tx: &Transaction,
        _: usize,
        resource: &ItemResource,
        amount: u32,
    ) -> u32 {
        self.provider.extract(host, tx, self.key, resource, amount)
    }
}
