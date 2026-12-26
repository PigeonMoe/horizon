//! Mod menu slots backed by storage that is not a block entity (arismoko/horizon#3385):
//! NeoForge 26.3's `StackCopySlot` and `ResourceHandlerSlot`. A mod opens its menu with
//! `player_open_mod_menu` (arismoko/horizon#3384) and backs its container slots with
//! `player_back_mod_menu_slots`. The guest's `native_menu` then mirrors those places, so the
//! client sees ordinary synced slots, and pickups, shift-clicks and drags go through the
//! places' own handlers in one transaction. Nothing runs per tick: the mirror is refreshed after
//! each click on the menu and at each change notice (an `ItemPlace` write to the backing
//! player's places, queued as `NativeMenuEvent::PlacesChanged` and taken after the write), and
//! only slots whose stack changed are written. A menu no mod backed never reaches this module's
//! work: `GuestMenus::slot_places` stays `None` and every path below returns first.
use super::Game;
use super::api_values::TryIntoEngine;
use super::native_menus::native_menu_inventory_slot;
use horizon_client::items::ItemStack;
use horizon_client::lan::{
    guest::Guest,
    menu::{NativeMenuEvent, Slots},
};
use mod_api::__private::game::*;
use mod_api::{
    Hand, HookId, HostTransaction, ItemPlace, MenuRef, MenuSlotBackRefusal, MenuSlotChange,
    MenuSlotContext, MenuSlotPlace, MenuSlotStorage, MenuSlotWrite, ServerHost, Transaction,
};

/// The places backing one guest's open mod menu.
pub(in crate::game) struct MenuSlotPlaces {
    /// The menu's window id: the places end with that window.
    window: i32,
    /// What container slot `n` shows; slots past these stay the mods' own.
    places: Vec<MenuSlotPlace>,
    /// Whether container slot `n` is take-only (`MenuSlotPlace::Result` or `ModMenuType::results`).
    take_only: Vec<bool>,
    /// Direct clicks on these result slots require an empty cursor.
    empty_cursor_outputs: Vec<usize>,
    /// Last observed stacks for backed slots, used to diff non-result input changes for
    /// `menu_slot_changed`.
    last_stacks: Vec<Option<mod_api::ItemStack>>,
    /// Whether `last_stacks` has been initialized from the backing storage.
    initialized: bool,
    /// The hotbar slot holding a main-hand `HeldItem` place's stack, which takes no click.
    locked: Option<usize>,
    /// The stacks the `HeldItem` places were bound to when the slots were backed, by hand (main,
    /// off): the inventory slot holding it and the stack without its contents
    /// ([`held_identity`]). Another stack there, or another hotbar slot selected, closes the menu.
    held: [Option<(usize, ItemStack)>; 2],
    /// The stacks the `ModItem` places were bound to when the slots were backed, by place:
    /// their provider, key and the stack without its contents ([`place_identity`]). Another
    /// stack there closes the menu, and a click that changes it is undone.
    mod_bound: Vec<(&'static str, u64, mod_api::ItemStack)>,
    /// A change notice is queued; further writes queue none until it is taken.
    noticed: bool,
    /// The selection belongs to this binding, even if a new menu reuses its window id.
    drag: Option<PlaceDrag>,
}

struct PlaceDrag {
    kind: u8,
    carried: mod_api::ItemStack,
    slots: Vec<DragSlot>,
}

#[derive(PartialEq)]
struct DragSlot {
    slot: usize,
    have: u32,
    limit: u32,
}

impl MenuSlotPlaces {
    pub(in crate::game) fn drag_slots(&self, window: i32) -> impl Iterator<Item = usize> + '_ {
        self.drag
            .iter()
            .filter(move |_| self.window == window)
            .flat_map(|drag| drag.slots.iter().map(|s| s.slot))
    }

    pub(in crate::game) fn reset_drag(&mut self, window: i32) {
        if self.window == window {
            self.drag = None;
        }
    }
}

#[cfg(test)]
impl MenuSlotPlaces {
    /// A backing with no held or mod bindings, for snapshot tests.
    pub(super) fn for_test(window: i32, places: Vec<MenuSlotPlace>) -> Self {
        let take_only = places.iter().map(|p| !p.allows_insertion()).collect();
        let last_stacks = vec![None; places.len()];
        Self {
            window,
            places,
            take_only,
            empty_cursor_outputs: Vec::new(),
            last_stacks,
            initialized: false,
            locked: None,
            held: [None, None],
            mod_bound: Vec::new(),
            noticed: false,
            drag: None,
        }
    }
}

/// A held container's identity: the stack without the contents its `ITEM_ITEMS` handler
/// writes (`minecraft:container`, `minecraft:bundle_contents`), so writes through the menu
/// keep it and another stack put in its place does not.
fn held_identity(stack: &ItemStack) -> ItemStack {
    let mut stack = stack.clone();
    if let Some(data) = stack.extra.as_mut().map(std::sync::Arc::make_mut) {
        data.container.clear();
        data.bundle_contents.clear();
    }
    stack.tidy();
    stack
}

/// [`held_identity`] for a stack at a mod place, as the mod API reads it.
fn place_identity(stack: &mod_api::ItemStack) -> mod_api::ItemStack {
    let mut identity = stack.clone();
    let bare = mod_api::ItemStack::of(stack.item());
    for id in ["minecraft:container", "minecraft:bundle_contents"] {
        identity.copy_component_from(&bare, id);
    }
    identity
}

/// Whether each mod place in `bound` still holds the stack it was bound to, its contents aside.
fn mod_places_bound(
    host: &mut dyn ServerHost,
    bound: &[(&'static str, u64, mod_api::ItemStack)],
) -> bool {
    bound.iter().all(|&(provider, key, ref identity)| {
        let place = ItemPlace::Mod { provider, key };
        place
            .stack(host)
            .is_some_and(|stack| place_identity(&stack) == *identity)
    })
}

/// The inventory slot holding `hand`'s stack (the selected hotbar slot, or the offhand's 40) and
/// that stack, of the hands `inventory`, `offhand` and `selected`: a guest's record, or the
/// level's during that player's turn.
fn held_in<'a>(
    inventory: &'a [Option<ItemStack>],
    offhand: Option<&'a ItemStack>,
    selected: usize,
    hand: Hand,
) -> (usize, Option<&'a ItemStack>) {
    match hand {
        Hand::Off => (40, offhand),
        _ => (selected, inventory.get(selected).and_then(Option::as_ref)),
    }
}

/// [`held_in`] of `guest`'s record.
fn held_by(guest: &Guest, hand: Hand) -> (usize, Option<&ItemStack>) {
    held_in(
        &guest.inventory,
        guest.offhand.as_ref(),
        guest.selected,
        hand,
    )
}

/// Puts `new` in `entry`, a connection's backing, and says whether to queue a change notice for
/// it: when it waits for one (`noticed`) and `entry` was not already waiting for one on that
/// window, which looks at the new backing too.
fn replace_backing(entry: &mut Option<MenuSlotPlaces>, new: Option<MenuSlotPlaces>) -> bool {
    let notice = new.as_ref().is_some_and(|new| {
        new.noticed
            && !entry
                .as_ref()
                .is_some_and(|old| old.window == new.window && old.noticed)
    });
    *entry = new;
    notice
}

impl Game<'_> {
    /// `player_back_mod_menu_slots`: backs `window`'s first container slots with `places`. An
    /// empty list takes the backing away; a slot no longer backed is emptied, so the copy it
    /// showed never becomes the menu's own storage. The player may be the one whose turn it is
    /// (a mod backs its menu where it opens it: `use_item`, `native_menu_clicked`, the player's
    /// tick): their hands are then the level's, their open menu stays in their record, and the
    /// mirror's first fill waits for a change notice, taken after the turn.
    pub(super) fn player_back_mod_menu_slots(
        &mut self,
        player: mod_api::PlayerRef,
        window: i32,
        places: Vec<MenuSlotPlace>,
    ) -> Result<(), MenuSlotBackRefusal> {
        self.player_back_mod_menu_slots_with_empty_cursor(player, window, places, Vec::new())
    }

    pub(super) fn player_back_mod_menu_slots_with_empty_cursor(
        &mut self,
        player: mod_api::PlayerRef,
        window: i32,
        places: Vec<MenuSlotPlace>,
        outputs: Vec<usize>,
    ) -> Result<(), MenuSlotBackRefusal> {
        let uuid = player.uuid();
        let guest = self
            .online_player_record(player)
            .ok_or(MenuSlotBackRefusal::NoPlayerOrWindow)?;
        let generation = guest.menu_generation;
        // During the player's own turn their hands are swapped into the level in place, and
        // their record holds what the turn swapped out.
        let acting = self.lan_acting_uuid == Some(uuid) && !self.lan_acting_fake;
        // The stacks the held places are bound to, as they are now.
        let mut held = [None, None];
        for place in &places {
            if let MenuSlotStorage::HeldItem { hand, .. } = place.storage() {
                let (index, stack) = if acting {
                    held_in(&self.inventory, self.offhand.as_ref(), self.selected, hand)
                } else {
                    held_by(guest, hand)
                };
                held[usize::from(hand == Hand::Off)] = stack.map(|s| (index, held_identity(s)));
            }
        }
        let selected = if acting {
            self.selected
        } else {
            guest.selected
        };
        let conn = self
            .native_conn(uuid)
            .ok_or(MenuSlotBackRefusal::NoPlayerOrWindow)?;
        let (size, slots, mod_type) = self
            .lan
            .as_ref()
            .and_then(|lan| lan.hub.guest(conn)?.menu.as_ref())
            .filter(|open| open.window == window)
            .map(|open| (open.size, open.slots, open.mod_type))
            .ok_or(MenuSlotBackRefusal::NoPlayerOrWindow)?;
        // Only a blockless mod menu's slots are the game's to show (`Slots::Native`); a block's
        // or an entity's menu reads its own storage, which a backing would not replace.
        if slots != Slots::Native {
            return Err(MenuSlotBackRefusal::UnsupportedMenu);
        }
        // The menu as mods read it. During the player's turn `menu` refuses them (their state
        // is swapped out), so the record's open menu above stands for it.
        let menu = if acting {
            None
        } else {
            Some(
                self.menu(uuid, window)
                    .ok_or(MenuSlotBackRefusal::NoPlayerOrWindow)?,
            )
        };
        if places.len() > size {
            return Err(MenuSlotBackRefusal::TooManyPlaces);
        }
        if outputs.len() > places.len() {
            return Err(MenuSlotBackRefusal::TooManyPlaces);
        }
        for &index in &outputs {
            if places
                .get(index)
                .is_none_or(|p| p.is_decoration() || p.allows_insertion())
            {
                return Err(MenuSlotBackRefusal::PlaceUnresolved { index });
            }
        }
        let host: &mut dyn ServerHost = self;
        if let Some(index) = places
            .iter()
            .position(|place| !place.resolves(host, player))
        {
            return Err(MenuSlotBackRefusal::PlaceUnresolved { index });
        }
        // The stacks the mod places are bound to, as they are now.
        let mut mod_bound = Vec::new();
        for place in &places {
            if let MenuSlotStorage::ModItem { provider, key, .. } = place.storage()
                && !mod_bound
                    .iter()
                    .any(|(p, k, _)| (*p, *k) == (provider, key))
                && let Some(stack) = (ItemPlace::Mod { provider, key }).stack(host)
            {
                mod_bound.push((provider, key, place_identity(&stack)));
            }
        }
        let locked = places
            .iter()
            .any(|place| {
                matches!(
                    place.storage(),
                    MenuSlotStorage::HeldItem {
                        hand: Hand::Main,
                        ..
                    }
                )
            })
            .then_some(selected);
        let take_only: Vec<bool> = places
            .iter()
            .enumerate()
            .map(|(n, place)| {
                !place.allows_insertion() || mod_type.is_some_and(|m| m.results.contains(&n))
            })
            .collect();
        let Some(lan) = self.lan.as_mut() else {
            return Err(MenuSlotBackRefusal::NoPlayerOrWindow);
        };
        // A provider can close a window while its capability resolves. Never
        // install a stale binding on a replacement with the same window id.
        if !lan.hub.guest(conn).is_some_and(|guest| {
            guest.menu_generation == generation
                && guest.menu.as_ref().is_some_and(|open| {
                    open.window == window && open.slots == Slots::Native && open.size == size
                })
        }) {
            return Err(MenuSlotBackRefusal::NoPlayerOrWindow);
        }
        let count = places.len();
        let entry = &mut lan.menus.entry(conn).or_default().slot_places;
        // A mirror no longer backed by storage must not become a second
        // copy of the item. A decoration already on screen keeps its icon.
        let clear = entry
            .as_ref()
            .filter(|old| old.window == window)
            .into_iter()
            .flat_map(|old| &old.places)
            .enumerate()
            .filter_map(|(n, prior)| {
                (!prior.is_decoration() && places.get(n).is_none_or(|p| p.is_decoration()))
                    .then_some(n)
            })
            .collect::<Vec<_>>();
        // During the turn the mirror can't be read, so its first fill is a change notice, taken
        // after the turn (`run_native_menu_events`) with nobody swapped in.
        let defer = count > 0 && menu.is_none();
        let new = (count > 0).then_some(MenuSlotPlaces {
            window,
            places,
            take_only,
            empty_cursor_outputs: outputs,
            last_stacks: vec![None; count],
            initialized: false,
            locked,
            held,
            mod_bound,
            noticed: defer,
            drag: None,
        });
        if replace_backing(entry, new) {
            lan.hub
                .native_menu_events
                .push(NativeMenuEvent::PlacesChanged { uuid, window });
        }
        if let Some(index) = lan.hub.guests.connection_index(conn)
            && let Some(shown) = lan.hub.guests.native_menu_mut(index)
        {
            for n in &clear {
                if let Some(slot) = shown.get_mut(*n) {
                    *slot = None;
                }
            }
        }
        if count > 0
            && let Some(menu) = menu
        {
            self.refresh_menu_places(conn, uuid, menu);
        }
        if !clear.is_empty()
            && !acting
            && let Some(lan) = self.lan.as_mut()
        {
            lan.hub.resend_menu(conn, window, &self.world);
        }
        Ok(())
    }

    /// What container slot `n` of `conn`'s menu `window` shows, when a mod backed it.
    pub(super) fn native_menu_place(
        &self,
        conn: u32,
        window: i32,
        n: usize,
    ) -> Option<MenuSlotPlace> {
        let backed = self.lan.as_ref()?.menus.get(&conn)?.slot_places.as_ref()?;
        (backed.window == window).then_some(())?;
        backed.places.get(n).copied()
    }

    /// Whether `menu`'s slot `slot` is take-only in its backing: a `MenuSlotPlace::Result`
    /// or a slot `ModMenuType::results` declares, as clicks and the slot-change diff treat
    /// it. False when no mod backed the menu.
    pub(super) fn menu_slot_take_only(&self, menu: MenuRef, slot: usize) -> bool {
        let Some(conn) = self.native_conn(menu.fields().player.uuid()) else {
            return false;
        };
        let Some(backed) = self
            .lan
            .as_ref()
            .and_then(|lan| lan.menus.get(&conn))
            .and_then(|m| m.slot_places.as_ref())
        else {
            return false;
        };
        backed.window == menu.fields().window
            && backed.take_only.get(slot).copied().unwrap_or(false)
    }

    /// Snapshot of `conn`'s backed places and locked hotbar slot for `window`.
    pub(super) fn menu_places_snapshot(
        &self,
        conn: u32,
        window: i32,
    ) -> (Vec<MenuSlotPlace>, Option<usize>) {
        self.lan
            .as_ref()
            .and_then(|lan| lan.menus.get(&conn)?.slot_places.as_ref())
            .filter(|backed| backed.window == window)
            .map_or_else(
                || (Vec::new(), None),
                |backed| (backed.places.clone(), backed.locked),
            )
    }

    /// Whether the held items bound to `conn`'s backed menu places are still in place.
    pub(super) fn menu_places_held_bound(&self, conn: u32, uuid: u128) -> bool {
        let Some(player) = self.player(uuid) else {
            return false;
        };
        self.held_places_bound(conn, player)
    }

    /// Recheck and refresh any backed places on `window` before reading or placing.
    /// Returns false if a backed place stopped resolving or unbound (and closes the menu).
    pub(super) fn recheck_and_refresh_menu_places(
        &mut self,
        conn: u32,
        uuid: u128,
        window: i32,
    ) -> bool {
        if self.menu_places_of(conn).is_none_or(|(w, ..)| w != window) {
            return true;
        }
        let Some(menu) = self.menu(uuid, window) else {
            return false;
        };
        self.refresh_menu_places(conn, uuid, menu)
    }

    /// Re-read physical storage after callbacks; the guest mirror can lag a change notice.
    pub(super) fn menu_places_still_valid(
        &mut self,
        before: &super::native_book_scope::MenuSnapshot,
    ) -> bool {
        use super::api_values::TryIntoApi;
        let Some((window, count, _)) = self.menu_places_of(before.conn) else {
            return true;
        };
        if window != before.window {
            return true;
        }
        let Some(menu) = self.menu(before.uuid, window) else {
            return false;
        };
        let player = menu.fields().player;
        self.places_bound(before.conn, player)
            && (0..count).all(|slot| {
                let Some(place) = self.native_menu_place(before.conn, window, slot) else {
                    return false;
                };
                if !place.resolves(self, player) {
                    return false;
                }
                if place.is_decoration() || before.hidden.contains(&slot) {
                    return true;
                }
                let Some(shown) = self
                    .lan
                    .as_ref()
                    .and_then(|host| host.hub.guest(before.conn)?.native_menu.get(slot))
                else {
                    return false;
                };
                let Ok(expected) = shown.try_into_api() else {
                    return false;
                };
                ItemPlace::MenuSlot { menu, slot }.stack(self) == expected
            })
    }

    /// Write `target` through the backed `MenuSlotPlace` for `slot` of `window`, inside
    /// a nested transaction. Returns false if the slot's backing refuses the write.
    pub(super) fn write_menu_place_slot(
        &mut self,
        uuid: u128,
        window: i32,
        slot: usize,
        target: Option<&ItemStack>,
    ) -> bool {
        use super::api_values::TryIntoApi;
        let Some(menu) = self.menu(uuid, window) else {
            return false;
        };
        let target_api = match target {
            Some(stack) => match stack.try_into_api() {
                Ok(api) => Some(api),
                Err(_) => return false,
            },
            None => None,
        };
        let place = ItemPlace::MenuSlot { menu, slot };
        let host: &mut dyn ServerHost = self;
        host.transaction(|host, tx| {
            if let Some(here) = place.resource(host) {
                let have = place.amount(host);
                if have > 0 && place.extract(host, tx, &here, have) != have {
                    return Err(());
                }
            }
            if let Some(ref api) = target_api {
                let want = api.count();
                let resource = mod_api::ItemResource::of(api);
                if want > 0 && place.insert(host, tx, &resource, want) != want {
                    return Err(());
                }
            }
            Ok(())
        })
        .is_ok()
    }

    /// The backing of `conn`'s menu: its window, how many slots and the locked hotbar slot.
    fn menu_places_of(&self, conn: u32) -> Option<(i32, usize, Option<usize>)> {
        let backed = self.lan.as_ref()?.menus.get(&conn)?.slot_places.as_ref()?;
        Some((backed.window, backed.places.len(), backed.locked))
    }

    fn forget_menu_places(&mut self, conn: u32) {
        if let Some(menus) = self.lan.as_mut().and_then(|lan| lan.menus.get_mut(&conn)) {
            menus.slot_places = None;
        }
    }

    /// Whether the stacks `conn`'s held places were bound to are still where they were: the same
    /// inventory slot (the same hotbar slot selected) holding the same stack, its contents aside.
    fn held_places_bound(&self, conn: u32, player: mod_api::PlayerRef) -> bool {
        let Some(backed) = self
            .lan
            .as_ref()
            .and_then(|lan| lan.menus.get(&conn)?.slot_places.as_ref())
        else {
            return true;
        };
        if backed.held.iter().all(Option::is_none) {
            return true;
        }
        let Some(guest) = self.online_player_record(player) else {
            return false;
        };
        [Hand::Main, Hand::Off]
            .into_iter()
            .zip(&backed.held)
            .all(|(hand, bound)| {
                let Some((index, identity)) = bound else {
                    return true;
                };
                let (now, stack) = held_by(guest, hand);
                now == *index && stack.is_some_and(|stack| held_identity(stack) == *identity)
            })
    }

    /// The stacks `conn`'s mod places were bound to.
    fn mod_bound_of(&self, conn: u32) -> Vec<(&'static str, u64, mod_api::ItemStack)> {
        self.lan
            .as_ref()
            .and_then(|lan| lan.menus.get(&conn)?.slot_places.as_ref())
            .map_or_else(Vec::new, |backed| backed.mod_bound.clone())
    }

    /// Whether the stacks `conn`'s held and mod places were bound to are still where they were.
    fn places_bound(&mut self, conn: u32, player: mod_api::PlayerRef) -> bool {
        let bound = self.mod_bound_of(conn);
        self.held_places_bound(conn, player) && mod_places_bound(self, &bound)
    }

    /// Copies each place's stack into the guest's `native_menu` where it changed, which the next
    /// container sync sends, and initializes the notification baseline on first fill;
    /// closes the menu, as a gone block entity's, once a place stops resolving or a held place's
    /// stack is no longer the bound one. False when it closed or was not open.
    fn refresh_menu_places(&mut self, conn: u32, uuid: u128, menu: MenuRef) -> bool {
        let Some((window, count, _)) = self.menu_places_of(conn) else {
            return false;
        };
        let player = menu.fields().player;
        let mut open = self.places_bound(conn, player);
        let initialize = self
            .lan
            .as_ref()
            .and_then(|lan| lan.menus.get(&conn)?.slot_places.as_ref())
            .is_some_and(|backed| !backed.initialized);
        let mut observed = initialize.then(|| Vec::with_capacity(count));
        let hidden = self
            .lan
            .as_ref()
            .and_then(|lan| lan.hub.guest(conn)?.menu.as_ref())
            .filter(|open| open.window == window)
            .map(|open| open.hidden.clone())
            .unwrap_or_default();
        for n in 0..count {
            let Some(place) = self.native_menu_place(conn, window, n) else {
                break;
            };
            let host: &mut dyn ServerHost = self;
            if !open || !place.resolves(host, player) {
                open = false;
                break;
            }
            if place.is_decoration() && !hidden.contains(&n) {
                if let Some(stacks) = &mut observed {
                    stacks.push(None);
                }
                continue;
            }
            let api_stack = ItemPlace::MenuSlot { menu, slot: n }.stack(host);
            if hidden.contains(&n) {
                if let Some(stacks) = &mut observed {
                    stacks.push(api_stack);
                }
                if let Some(lan) = self.lan.as_mut()
                    && let Some(index) = lan.hub.guests.connection_index(conn)
                    && let Some(shown) = lan
                        .hub
                        .guests
                        .native_menu_mut(index)
                        .and_then(|m| m.get_mut(n))
                {
                    *shown = None;
                }
                continue;
            }
            let stack = api_stack
                .as_ref()
                .and_then(|stack| stack.try_into_engine(self.items()).ok());
            if let Some(stacks) = &mut observed {
                stacks.push(api_stack);
            }
            let Some(lan) = self.lan.as_mut() else {
                return false;
            };
            let guests = &mut lan.hub.guests;
            let Some(index) = guests.connection_index(conn) else {
                return false;
            };
            if let Some(shown) = guests.native_menu_mut(index).and_then(|m| m.get_mut(n))
                && *shown != stack
            {
                *shown = stack;
            }
        }
        if !open {
            self.forget_menu_places(conn);
            self.close_menu(uuid);
            return false;
        }
        if let Some(backed) = self
            .lan
            .as_mut()
            .and_then(|lan| lan.menus.get_mut(&conn)?.slot_places.as_mut())
            .filter(|backed| backed.window == window)
        {
            if let Some(stacks) = observed {
                backed.last_stacks = stacks;
            }
            backed.initialized = true;
        }
        true
    }

    /// Reads the current mod-API stacks for backed slots `0..count` of `menu`.
    /// Refresh shared inventories immediately before the level sends menu changes.
    pub(super) fn refresh_shared_menus(&mut self) {
        let Some(lan) = self.lan.as_ref() else {
            return;
        };
        let bound: Vec<_> = lan
            .menus
            .iter()
            .filter_map(|(conn, menus)| {
                let backing = menus.slot_places.as_ref().filter(|backing| {
                    backing.places.iter().any(|place| {
                        matches!(
                            place.storage(),
                            MenuSlotStorage::BlockEntityItems { .. }
                                | MenuSlotStorage::BlockItems { .. }
                                | MenuSlotStorage::ModSlot { .. }
                        )
                    })
                })?;
                let guest = lan.hub.guest(*conn)?;
                (guest.dimension == self.dim.id()).then_some((*conn, guest.uuid, backing.window))
            })
            .collect();
        for (conn, uuid, window) in bound {
            if let Some(menu) = self.menu(uuid, window) {
                self.refresh_menu_places(conn, uuid, menu);
            }
        }
    }

    fn read_backed_stacks(
        &mut self,
        menu: MenuRef,
        count: usize,
    ) -> Vec<Option<mod_api::ItemStack>> {
        let host: &mut dyn ServerHost = self;
        (0..count)
            .map(|slot| ItemPlace::MenuSlot { menu, slot }.stack(host))
            .collect()
    }

    /// One batch per root commit, before any storage becomes final. A queued mirror
    /// update may cover several commits, so it cannot serve as the notification boundary.
    pub(in crate::game) fn prepare_menu_changes(
        &mut self,
        tx: &Transaction,
    ) -> Option<Vec<(u32, MenuRef, usize)>> {
        if !mod_api::__private::has_part_hook(HookId::MenuSlotChanged) {
            return Some(Vec::new());
        }
        let Some(lan) = &self.lan else {
            return Some(Vec::new());
        };
        let mut menus: Vec<_> = lan
            .menus
            .iter()
            .filter_map(|(&conn, state)| {
                let backed = state.slot_places.as_ref()?;
                let guest = lan.hub.guest(conn)?;
                let open = guest.menu.as_ref()?;
                (backed.initialized
                    && backed.window == open.window
                    && mod_api::__private::menu_listens(HookId::MenuSlotChanged, &open.registry_id))
                .then_some((conn, guest.uuid, open.window, open.size, backed.places.len()))
            })
            .collect();
        menus.sort_unstable_by_key(|&(conn, ..)| conn);
        let mut accepted = Vec::new();
        for (conn, uuid, window, size, count) in menus {
            let Some(menu) = self.menu(uuid, window) else {
                continue;
            };
            if !self.places_bound(conn, menu.fields().player) {
                continue;
            }
            let mut main = self.read_backed_stacks(menu, count);
            let backed = self.lan.as_ref()?.menus.get(&conn)?.slot_places.as_ref()?;
            let changes = diff_input_changes(&backed.last_stacks, &main, &backed.take_only);
            if changes.is_empty() {
                continue;
            }
            main.extend((count..size).map(|slot| ItemPlace::MenuSlot { menu, slot }.stack(self)));
            let open = self.lan.as_ref()?.hub.guest(conn)?.menu.as_ref()?;
            let pos = open.pos.map(|(x, y, z)| [x, y, z]);
            let context = MenuSlotContext::new(Some(uuid), pos, vec![main]);
            let mut writes = Vec::new();
            self.native_menu_slot_changed(mod_api::__private::MenuSlotChangedCall {
                menu: &open.registry_id,
                changes: &changes,
                context: &context,
                writes: &mut writes,
            });
            if !self.apply_menu_slot_writes(menu, count, tx, &writes) {
                return None;
            }
            accepted.push((conn, menu, count));
        }
        Some(accepted)
    }

    pub(in crate::game) fn acknowledge_menu_changes(
        &mut self,
        accepted: Vec<(u32, MenuRef, usize)>,
    ) {
        // A later rejection rolls back earlier menus too. Acknowledge only after all
        // listeners succeed, including any input replacements they requested.
        for (conn, menu, count) in accepted {
            let stacks = self.read_backed_stacks(menu, count);
            if let Some(backed) = self
                .lan
                .as_mut()
                .and_then(|lan| lan.menus.get_mut(&conn)?.slot_places.as_mut())
            {
                backed.last_stacks = stacks;
            }
            self.queue_menu_refresh(conn, menu.fields().player.uuid());
        }
    }

    /// Validates and applies `writes` to backed slots `0..count` inside `tx`. Returns `false` if
    /// any write targets an out-of-range slot, carries a zero-count or unconvertible stack, or is
    /// refused/partially applied by the backing storage.
    fn apply_menu_slot_writes(
        &mut self,
        menu: MenuRef,
        count: usize,
        tx: &Transaction,
        writes: &[MenuSlotWrite],
    ) -> bool {
        for write in writes {
            if write.slot >= count {
                return false;
            }
            if let Some(ref stack) = write.stack
                && (stack.count() == 0 || stack.try_into_engine(self.items()).is_err())
            {
                return false;
            }
            let Some(mod_api::MenuSlotBacking::Place(place)) = self.menu_slot_backing(menu, write.slot)
            else {
                return false;
            };
            if !replace_menu_storage(self, tx, menu.fields().player, place, write.stack.as_ref()) {
                return false;
            }
        }
        true
    }

    /// The storage-change notice: an `ItemPlace` write to `place`, if it affects an open backed
    /// menu's storage (a player's hand, inventory, or menu slots, an entity's inventory or
    /// equipment backing an `EntityItems` slot, or a mod place backing a `ModItem` slot), queues
    /// one look at each affected menu's places for after the write
    /// (`NativeMenuEvent::PlacesChanged`). Any other write, and every write while no menu is
    /// backed, returns at the first checks.
    pub(super) fn notice_menu_place_write(&mut self, place: &ItemPlace) {
        if self
            .lan
            .as_ref()
            .is_none_or(|lan| lan.menus.values().all(|m| m.slot_places.is_none()))
        {
            return;
        }
        let root = unwrap_item_place_root(place);
        match root {
            ItemPlace::PlayerHand { player, .. } | ItemPlace::PlayerSlot { player, .. } => {
                if let Some(conn) = self.native_conn(*player) {
                    self.queue_menu_refresh(conn, *player);
                }
            }
            ItemPlace::MenuSlot { menu, .. } => {
                let uuid = menu.fields().player.uuid();
                if let Some(conn) = self.native_conn(uuid) {
                    self.queue_menu_refresh(conn, uuid);
                }
            }
            ItemPlace::EntitySlot { .. }
            | ItemPlace::Equipment { .. }
            | ItemPlace::Mod { .. } => {
                let Some(lan) = self.lan.as_ref() else {
                    return;
                };
                let mut affected: Vec<(u32, u128)> = lan
                    .menus
                    .iter()
                    .filter_map(|(&conn, state)| {
                        let backed = state.slot_places.as_ref()?;
                        if backed.noticed || !place_matches_backing(root, &backed.places) {
                            return None;
                        }
                        let guest = lan.hub.guest(conn)?;
                        Some((conn, guest.uuid))
                    })
                    .collect();
                affected.sort_unstable_by_key(|&(conn, _)| conn);
                for (conn, uuid) in affected {
                    self.queue_menu_refresh(conn, uuid);
                }
            }
            _ => {}
        }
    }

    fn queue_menu_refresh(&mut self, conn: u32, uuid: u128) {
        let Some(lan) = self.lan.as_mut() else {
            return;
        };
        let Some(backed) = lan
            .menus
            .get_mut(&conn)
            .and_then(|m| m.slot_places.as_mut())
            .filter(|backed| !backed.noticed)
        else {
            return;
        };
        backed.noticed = true;
        let window = backed.window;
        lan.hub
            .native_menu_events
            .push(NativeMenuEvent::PlacesChanged { uuid, window });
    }

    /// A queued change refreshes only the client mirror, never the transaction baseline.
    pub(super) fn menu_places_changed(&mut self, uuid: u128, window: i32) {
        let Some(conn) = self.native_conn(uuid) else {
            return;
        };
        let Some((backed_window, _, _)) = self.menu_places_of(conn) else {
            return;
        };
        if let Some(backed) = self
            .lan
            .as_mut()
            .and_then(|lan| lan.menus.get_mut(&conn)?.slot_places.as_mut())
        {
            backed.noticed = false;
        }
        if backed_window != window {
            return;
        }
        let Some(menu) = self.menu(uuid, window) else {
            self.forget_menu_places(conn);
            return;
        };
        self.refresh_menu_places(conn, uuid, menu);
    }

    /// The menu `window` closed (`NativeMenuEvent::Closed`): its places end with it. Its
    /// mirrored slots went with the menu (`native_menu` is cleared on close).
    pub(super) fn menu_places_closed(&mut self, uuid: u128, window: i32) {
        if let Some(conn) = self.native_conn(uuid)
            && self.menu_places_of(conn).is_some_and(|(w, ..)| w == window)
        {
            self.forget_menu_places(conn);
        }
    }

    /// QUICK_CRAFT packets select storage only. The release does all actual
    /// writes together, after checking the cursor and selected slots again.
    fn drag_menu_places(
        &mut self,
        conn: u32,
        menu: MenuRef,
        drag: Option<PlaceDrag>,
        slot: i32,
        button: i32,
        locked: Option<usize>,
    ) -> Option<PlaceDrag> {
        let owner = menu.fields().player.uuid();
        let guest = self.lan.as_ref()?.hub.guest(conn)?;
        let kind = u8::try_from(button).ok()? >> 2;
        if guest.spectator()
            || kind > 2
            || (kind == 2 && !guest.creative())
            || self.player_frozen_handover(owner).is_some()
        {
            return None;
        }
        let carried = menu.carried(self)??;
        let stage = button & 3;
        if stage == 0 {
            return (slot == -999 && drag.is_none()).then_some(PlaceDrag {
                kind,
                carried,
                slots: Vec::new(),
            });
        }
        let mut drag = drag.filter(|d| d.kind == kind && d.carried == carried)?;
        let resource = mod_api::ItemResource::of(&carried);
        if stage == 1 {
            let slot = usize::try_from(slot).ok()?;
            if !drag.slots.iter().any(|s| s.slot == slot)
                && let Some(target) = drag_slot(self, menu, slot, locked, &resource)
            {
                drag.slots.push(target);
            }
            return Some(drag);
        }
        let count = drag.slots.len();
        if stage != 2
            || slot != -999
            || count == 0
            || (kind != 2 && count > carried.count() as usize)
            || (kind == 2 && count == 1)
        {
            return None;
        }
        let bound = self.mod_bound_of(conn);
        let host: &mut dyn ServerHost = self;
        let _ = host.transaction(|host, tx| {
            let cursor = menu.cursor();
            let mut left = carried.count();
            for target in drag.slots {
                let DragSlot { slot, have, limit } = target;
                if drag_slot(host, menu, slot, locked, &resource) != Some(target) {
                    return Err(());
                }
                let total = horizon_client::menu::quick_craft_count(
                    kind,
                    carried.count(),
                    count,
                    have,
                    limit,
                    limit,
                );
                let add = total.saturating_sub(have);
                if add == 0 {
                    continue;
                }
                let place = ItemPlace::MenuSlot { menu, slot };
                if place.insert(host, tx, &resource, add) != add
                    || place.stack(host) != resource.to_stack(total)
                {
                    return Err(());
                }
                left = left.saturating_sub(add);
            }
            let spent = carried.count() - left;
            if cursor.stack(host).as_ref() != Some(&carried)
                || (spent > 0 && cursor.extract(host, tx, &resource, spent) != spent)
                || cursor.stack(host) != resource.to_stack(left)
                || host.menu(owner, menu.fields().window) != Some(menu)
                || host.player_frozen_handover(owner).is_some()
                || !mod_places_bound(host, &bound)
            {
                return Err(());
            }
            Ok(())
        });
        None
    }

    /// A click on a backed menu (`PICKUP`, `QUICK_MOVE` and `QUICK_CRAFT`),
    /// done through the places' handlers in one transaction; true when it was answered here,
    /// false to leave it to the mods (`native_menu_clicked`): a click in a menu no mod backed,
    /// on a container slot past the places, outside the menu, or of another kind. Before any
    /// click on a backed menu every place must still resolve and a held or mod place's stack
    /// must still be the bound one; else the menu closes and the click does nothing.
    pub(super) fn place_menu_click(
        &mut self,
        uuid: u128,
        window: i32,
        slot: i32,
        button: i32,
        mode: i32,
    ) -> bool {
        let Some(conn) = self.native_conn(uuid) else {
            return false;
        };
        let Some(open) = self
            .lan
            .as_ref()
            .and_then(|lan| lan.hub.guest(conn)?.menu.as_ref())
            .filter(|open| open.window == window)
        else {
            return false;
        };
        let size = open.size;
        let hidden = usize::try_from(slot).is_ok_and(|at| at < size && open.hidden.contains(&at));
        let Some((backed_window, count, locked)) = self.menu_places_of(conn) else {
            return hidden;
        };
        if backed_window != window {
            return false;
        }
        let Some(menu) = self.menu(uuid, window) else {
            return false;
        };
        let player = menu.fields().player;
        let places: Vec<_> = (0..count)
            .filter_map(|n| self.native_menu_place(conn, window, n))
            .collect();
        let take_only = self
            .lan
            .as_ref()
            .and_then(|lan| lan.menus.get(&conn)?.slot_places.as_ref())
            .map_or_else(Vec::new, |backed| backed.take_only.clone());
        if !self.places_bound(conn, player)
            || !places.into_iter().all(|place| place.resolves(self, player))
        {
            self.forget_menu_places(conn);
            self.close_menu(uuid);
            return true;
        }
        // Start and release have slot -999. A drag never fires a mod button,
        // and the first non-drag click only cancels it, as in Menu::click.
        let drag = self
            .lan
            .as_mut()
            .and_then(|lan| lan.menus.get_mut(&conn)?.slot_places.as_mut())
            .and_then(|backed| backed.drag.take());
        if mode == 5 {
            let next = self.drag_menu_places(conn, menu, drag, slot, button, locked);
            if let Some(next) = next {
                if let Some(backed) = self
                    .lan
                    .as_mut()
                    .and_then(|lan| lan.menus.get_mut(&conn)?.slot_places.as_mut())
                    .filter(|backed| backed.window == window)
                {
                    backed.drag = Some(next);
                }
            } else if self.refresh_menu_places(conn, uuid, menu)
                && let Some(lan) = self.lan.as_mut()
            {
                lan.hub.resend_menu(conn, window, &self.world);
            }
            return true;
        }
        if drag.is_some() {
            return true;
        }
        let Ok(at) = usize::try_from(slot) else {
            return false;
        };
        if hidden {
            return true;
        }
        if at < count
            && self
                .native_menu_place(conn, window, at)
                .is_some_and(|place| place.is_decoration())
        {
            // Let the mod receive the button click, without a storage transaction.
            return false;
        }
        // A direct hotkey or collect click would otherwise fall through to the mod.
        // Use the server's actual cursor even if the API cannot map a removed item.
        let blocked = at < count
            && self
                .lan
                .as_ref()
                .and_then(|lan| lan.menus.get(&conn)?.slot_places.as_ref())
                .is_some_and(|backed| {
                    backed.window == window && backed.empty_cursor_outputs.contains(&at)
                })
            && !matches!(self.menu_carried(menu), Some(None));
        let pickup = mode == 0 && matches!(button, 0 | 1);
        if !blocked && (!(pickup || mode == 1) || (count..size).contains(&at) || at >= size + 36) {
            return false;
        }
        let inventory = native_menu_inventory_slot(size, slot);
        // The held backpack's own slot takes no click, so it can't go into itself; a click that
        // takes a mod place's backpack out of its place is undone, for the same reason.
        let mut refused = blocked || (inventory.is_some() && inventory == locked);
        if !refused
            && mod_api::__private::listened(HookId::BackedMenuClickPre)
            && let Some(stack) = (ItemPlace::MenuSlot { menu, slot: at }).stack(self)
        {
            self.native_backed_menu_click_pre(mod_api::__private::BackedMenuClickPreCall {
                player: uuid,
                window,
                slot,
                button,
                mode,
                stack: &stack,
                cancel: &mut refused,
            });
        }
        if !refused {
            let bound = self.mod_bound_of(conn);
            let seal = self.transaction_open();
            if pickup {
                let is_result = at < count && take_only.get(at).copied().unwrap_or(false);
                click_pickup(self, menu, at, button == 1, is_result);
            } else {
                click_quick_move(self, menu, at, size, count, &take_only);
            }
            let commit = mod_places_bound(self, &bound);
            self.transaction_close(&seal, commit);
        }
        if self.refresh_menu_places(conn, uuid, menu)
            && let Some(lan) = self.lan.as_mut()
        {
            lan.hub.resend_menu(conn, window, &self.world);
        }
        true
    }
}

/// A slot must satisfy the menu rules and the actual backing handler. A
/// decoration, locked hand or filtered stack never counts towards the split.
fn drag_slot(
    host: &mut dyn ServerHost,
    menu: MenuRef,
    slot: usize,
    locked: Option<usize>,
    resource: &mod_api::ItemResource,
) -> Option<DragSlot> {
    let mut limit = menu.slot_holds(host, slot, resource.as_stack())?;
    match menu.slot_backing(host, slot)? {
        mod_api::MenuSlotBacking::Place(place) if limit > 0 => {
            limit = limit.min(place.insertion_limit(host, menu.fields().player, resource));
        }
        mod_api::MenuSlotBacking::Player(i) if i < 36 && Some(i) != locked => {}
        _ => return None,
    }
    let shown = menu.slot(host, slot)?;
    if limit == 0 || (ItemPlace::MenuSlot { menu, slot }).stack(host) != shown {
        return None;
    }
    let have = match shown {
        Some(s) if resource.matches(&s) && s.count() <= limit => s.count(),
        None => 0,
        _ => return None,
    };
    Some(DragSlot { slot, have, limit })
}

/// Unwraps container nesting and access-mode wrappers to the underlying storage root.
pub(super) fn unwrap_item_place_root(mut place: &ItemPlace) -> &ItemPlace {
    loop {
        match place {
            ItemPlace::Nested { parent, .. }
            | ItemPlace::Strict(parent)
            | ItemPlace::OneByOne(parent)
            | ItemPlace::InfiniteMaterials { inner: parent, .. } => place = &**parent,
            _ => return place,
        }
    }
}

/// Whether a root `ItemPlace` write affects any of `places` via shared entity or mod storage.
pub(super) fn place_matches_backing(root: &ItemPlace, places: &[MenuSlotPlace]) -> bool {
    match root {
        ItemPlace::EntitySlot { entity, .. } | ItemPlace::Equipment { entity, .. } => {
            places.iter().any(|place| {
                matches!(
                    place.storage(),
                    MenuSlotStorage::EntityItems { entity: e, .. } if e.id() == *entity
                )
            })
        }
        ItemPlace::Mod { provider, key } => places.iter().any(|place| {
            matches!(
                place.storage(),
                MenuSlotStorage::ModItem { provider: p, key: k, .. }
                    | MenuSlotStorage::ModSlot { provider: p, key: k }
                    if p == *provider && k == *key
            )
        }),
        _ => false,
    }
}

/// Diffs `before` and `after` backed slots, skipping take-only result slots, in ascending slot
/// order.
pub(super) fn diff_input_changes(
    before: &[Option<mod_api::ItemStack>],
    after: &[Option<mod_api::ItemStack>],
    take_only: &[bool],
) -> Vec<MenuSlotChange> {
    let mut changes = Vec::new();
    for (slot, ((old, new), &is_result)) in before
        .iter()
        .zip(after.iter())
        .zip(take_only.iter())
        .enumerate()
    {
        if !is_result && old != new {
            changes.push(MenuSlotChange::new(slot, old.clone(), new.clone()));
        }
    }
    changes
}

/// `PICKUP` on menu slot `at`: an empty cursor takes all (or half, `right`) of the slot; a
/// full one puts all (or one) in, or swaps with a slot of another item. A `take_only` result slot
/// refuses placements and swaps, allowing only takes onto an empty or matching cursor. All or
/// nothing.
fn click_pickup(game: &mut Game<'_>, menu: MenuRef, at: usize, right: bool, take_only: bool) {
    // PlayerCursor.insert may put excess items in the inventory or drop them.
    // Slot.tryRemove refuses a result altogether if the whole stack will not fit.
    let Some(carried) = game.menu_carried(menu) else {
        return;
    };
    let room = carried.as_ref().filter(|_| take_only).map_or(0, |stack| {
        game.containers()
            .max_stack(stack)
            .saturating_sub(stack.count)
    });
    let host: &mut dyn ServerHost = game;
    let cursor = menu.cursor();
    let at = ItemPlace::MenuSlot { menu, slot: at };
    let _ = host.transaction(|host, tx| {
        let Some(held) = cursor.resource(host) else {
            if carried.is_some() {
                return Err(());
            }
            let Some(here) = at.resource(host) else {
                return Ok(());
            };
            let have = at.amount(host);
            let want = if right { have.div_ceil(2) } else { have };
            let out = at.extract(host, tx, &here, want);
            return match cursor.insert(host, tx, &here, out) == out && cursor.amount(host) == out {
                true => Ok(()),
                false => Err(()),
            };
        };
        if take_only {
            // Take-only result slots refuse placement and swaps; taking onto a matching cursor
            // stack is allowed when it fits, matching vanilla `AbstractContainerMenu.doClick`.
            if at.resource(host).as_ref() == Some(&held) {
                let have = at.amount(host);
                if have > room {
                    return Ok(());
                }
                let before = cursor.amount(host);
                if cursor.insert(host, tx, &held, have) != have
                    || cursor.amount(host) != before + have
                    || at.extract(host, tx, &held, have) != have
                {
                    return Err(());
                }
            }
            return Ok(());
        }
        let carried = cursor.amount(host);
        let put = at.insert(host, tx, &held, if right { 1 } else { carried });
        if put > 0 {
            return match cursor.extract(host, tx, &held, put) == put {
                true => Ok(()),
                false => Err(()),
            };
        }
        let Some(here) = at.resource(host).filter(|here| *here != held) else {
            return Ok(());
        };
        let have = at.amount(host);
        let swapped = at.extract(host, tx, &here, have) == have
            && cursor.extract(host, tx, &held, carried) == carried
            && at.insert(host, tx, &held, carried) == carried
            && cursor.insert(host, tx, &here, have) == have
            && cursor.amount(host) == have;
        match swapped {
            true => Ok(()),
            false => Err(()),
        }
    });
}

/// `QUICK_MOVE` on menu slot `at` of a menu of `size` container slots, `count` of them backed
/// (`ChestMenu.quickMoveStack`): a container slot's stack (including a take-only result slot) goes
/// to the inventory, hotbar end first; an inventory slot's into non-result backed slots in order.
/// Onto matching stacks first, then into empty slots (`moveItemStackTo`), all or nothing.
fn click_quick_move(
    host: &mut dyn ServerHost,
    menu: MenuRef,
    at: usize,
    size: usize,
    count: usize,
    take_only: &[bool],
) {
    let from = ItemPlace::MenuSlot { menu, slot: at };
    let Some(resource) = from.resource(host) else {
        return;
    };
    let (first, len, reverse) = match at < size {
        true => (size, 36, true),
        false => (0, count, false),
    };
    let _ = host.transaction(|host, tx| {
        let mut left = from.amount(host);
        for merge in [true, false] {
            for i in 0..len {
                if left == 0 {
                    return Ok(());
                }
                let slot = if reverse {
                    first + len - 1 - i
                } else {
                    first + i
                };
                if !reverse && take_only.get(slot).copied().unwrap_or(false) {
                    continue;
                }
                let to = ItemPlace::MenuSlot { menu, slot };
                match to.resource(host) {
                    Some(here) if merge && here == resource => {}
                    None if !merge => {}
                    _ => continue,
                }
                let moved = to.insert(host, tx, &resource, left);
                if moved > 0 {
                    if from.extract(host, tx, &resource, moved) != moved {
                        return Err(());
                    }
                    left -= moved;
                }
            }
        }
        Ok(())
    });
}

#[cfg(test)]
pub(super) mod tests {
    pub(in crate::game) use super::super::native_entity_refs::tests::with_game as with_base_game;
    use super::super::native_item_places::tests::{guest, open_to_lan};
    use super::*;
    use crate::game::api_values::TryIntoApi;
    use horizon_client::items::ItemStack;
    use horizon_client::lan::menu::Slots;
    use mod_api::{MenuReplace, MenuSlotBacking};

    struct Backpack;
    #[mod_api::__subscriptions]
    impl mod_api::Hooks for Backpack {
        fn register(&self, r: &mut dyn mod_api::Registrar, _: &mod_api::RegistrationContext) {
            let item = r.item_key("minecraft:shulker_box");
            r.item_container(&item, |_: &dyn mod_api::Host| Some(BOX_SIZE.get()));
            r.place_provider(BACK, std::sync::Arc::new(BackSlot));
        }
    }

    std::thread_local! {
        /// The box's slots, which a test shrinks (a mod's container sized by its own state).
        pub(in crate::game) static BOX_SIZE: std::cell::Cell<u32> = const { std::cell::Cell::new(27) };
    }

    /// An accessory mod's back slots ([`ItemPlace::Mod`]): back slot `key` is kept in the
    /// player's inventory slot 20 + `key`, which the menu also shows.
    const BACK: &str = "backpack_fixture:back";
    fn back_slot(key: u64) -> ItemPlace {
        ItemPlace::PlayerSlot {
            player: 123,
            slot: 20 + key as i32,
        }
    }
    struct BackSlot;
    impl mod_api::PlaceProvider for BackSlot {
        fn stack(&self, host: &mut dyn ServerHost, key: u64) -> Option<mod_api::ItemStack> {
            back_slot(key).stack(host)
        }
        fn insert(
            &self,
            host: &mut dyn ServerHost,
            tx: &mod_api::Transaction,
            key: u64,
            resource: &mod_api::ItemResource,
            amount: u32,
        ) -> u32 {
            back_slot(key).insert(host, tx, resource, amount)
        }
        fn extract(
            &self,
            host: &mut dyn ServerHost,
            tx: &mod_api::Transaction,
            key: u64,
            resource: &mod_api::ItemResource,
            amount: u32,
        ) -> u32 {
            back_slot(key).extract(host, tx, resource, amount)
        }
    }

    fn with_game(test: impl FnOnce(&mut Game<'_>)) {
        let mods: mod_api::Mods = vec![mod_api::ModEntry::new(
            "backpack_fixture",
            Box::new(Backpack),
        )]
        .into();
        crate::game::api_values::install_parts(&mods).unwrap();
        mod_platform::testing::with_mods(mods, || with_base_game(test));
    }

    /// Guest 1 (UUID 123) holding a shulker box in hotbar slot 0 with 64 stone in inventory
    /// slot 9, and a 27-slot mod chest menu open: its window.
    pub(in crate::game) fn backpack_menu(game: &mut Game<'_>) -> i32 {
        open_to_lan(game);
        let mut player = guest(1);
        player.selected = 0;
        player.inventory[0] = Some(ItemStack::new("minecraft:shulker_box", 1));
        player.inventory[9] = Some(ItemStack::new("minecraft:stone", 64));
        game.lan.as_mut().unwrap().hub.guests.push(player);
        let host: &mut dyn ServerHost = game;
        host.open_menu(
            123,
            3,
            mod_api::Text::literal("pack"),
            Vec::new(),
            MenuReplace::CloseFirst,
        )
        .unwrap()
        .unwrap()
    }

    pub(in crate::game) fn held_slot(n: usize) -> ItemPlace {
        ItemPlace::Nested {
            parent: Box::new(ItemPlace::PlayerHand {
                player: 123,
                hand: Hand::Main,
            }),
            slot: n,
        }
    }

    #[test]
    #[ignore = "daily"]
    fn a_backed_menu_commits_its_last_click_before_a_close_in_the_same_batch() {
        use horizon_client::lan::guest::InboxItem;
        use horizon_protocol::packets::play::{ContainerClick, ContainerClose, Serverbound};

        with_game(|game| {
            let window = backpack_menu(game);
            let player = game.menu(123, window).unwrap().fields().player;
            game.player_back_mod_menu_slots(player, window, held_places(Hand::Main, 0..27))
                .unwrap();
            let click = |slot| {
                Serverbound::ContainerClick(ContainerClick {
                    container: window,
                    state: 0,
                    slot,
                    button: 0,
                    input: 0,
                    changed: Vec::new(),
                    carried: None,
                })
            };
            edit_guest(game, |guest| {
                guest.load_timeout = 0;
                guest.inbox.extend(
                    [
                        click(27),
                        click(0),
                        Serverbound::ContainerClose(ContainerClose { container: window }),
                    ]
                    .into_iter()
                    .map(|packet| InboxItem::Packet(packet, None)),
                );
            });

            game.tick_lan_packets();

            let guest = game.lan.as_ref().unwrap().hub.guest(1).unwrap();
            assert!(
                guest.inbox.is_empty(),
                "both clicks and the close drained in one tick"
            );
            let host: &mut dyn ServerHost = game;
            assert!(host.menu(123, window).is_none());
            assert_eq!(held_slot(0).amount(host), 64);
            let guest = game.lan.as_ref().unwrap().hub.guest(1).unwrap();
            assert!(guest.inventory[9].is_none());
            assert!(guest.carried.is_none());
        });
    }

    #[test]
    #[ignore = "daily"]
    fn an_unmapped_cursor_does_not_redirect_an_input_pickup_to_inventory() {
        with_game(|game| {
            let window = backpack_menu(game);
            let menu = game.menu(123, window).unwrap();
            game.player_back_mod_menu_slots(
                menu.fields().player,
                window,
                held_places(Hand::Main, 0..1),
            )
            .unwrap();
            assert!(game.place_menu_click(123, window, 27, 0, 0));
            assert!(game.place_menu_click(123, window, 0, 0, 0));
            edit_guest(game, |guest| {
                guest.carried = Some(ItemStack::new("missing:item", 1));
            });
            for button in [0, 1] {
                assert!(game.place_menu_click(123, window, 0, button, 0));
                assert_eq!(held_slot(0).amount(game), 64);
                let guest = game.lan.as_ref().unwrap().hub.guest(1).unwrap();
                assert_eq!(guest.inventory.iter().flatten().count(), 1);
                assert_eq!(guest.carried, Some(ItemStack::new("missing:item", 1)));
            }
        });
    }

    #[test]
    #[ignore = "daily"]
    fn empty_cursor_results_gate_direct_clicks_but_keep_normal_takes() {
        with_game(|game| {
            let window = backpack_menu(game);
            let menu = game.menu(123, window).unwrap();
            let mut places = held_places(Hand::Main, 0..3);
            game.player_back_mod_menu_slots(menu.fields().player, window, places.clone())
                .unwrap();
            // Put five stone in the output, keeping an identical stack on the cursor.
            assert!(game.place_menu_click(123, window, 27, 0, 0));
            for _ in 0..5 {
                assert!(game.place_menu_click(123, window, 2, 1, 0));
            }
            places[2] = places[2].into_result();
            game.player_back_mod_menu_slots_with_empty_cursor(
                menu.fields().player,
                window,
                places,
                vec![2],
            )
            .unwrap();
            for (mode, button) in [(0, 0), (0, 1), (1, 0), (1, 1), (2, 0), (2, 40), (6, 0)] {
                // Even clicks normally dispatched to the mod must stop here.
                assert!(game.place_menu_click(123, window, 2, button, mode));
                assert_eq!(held_slot(2).amount(game), 5, "mode {mode} button {button}");
                assert_eq!(menu.cursor().amount(game), 59);
            }
            // Unmapped stacks are not empty just because the API cannot expose them.
            edit_guest(game, |guest| {
                guest.carried = Some(ItemStack::new("missing:item", 1));
            });
            assert!(game.place_menu_click(123, window, 2, 0, 1));
            assert_eq!(held_slot(2).amount(game), 5);
            assert_eq!(
                game.menu_carried(menu),
                Some(Some(ItemStack::new("missing:item", 1)))
            );
            edit_guest(game, |guest| guest.carried = None);
            assert!(!game.place_menu_click(123, window, 2, 40, 2));
            assert!(game.place_menu_click(123, window, 2, 1, 0));
            assert_eq!(menu.cursor().amount(game), 3);
            assert_eq!(held_slot(2).amount(game), 2);
            assert!(game.place_menu_click(123, window, 0, 0, 0));
            assert_eq!(held_slot(0).amount(game), 3);
            assert!(game.place_menu_click(123, window, 2, 0, 1));
            assert_eq!(held_slot(2).amount(game), 0);
            assert_eq!(menu.cursor().amount(game), 0);
            let guest = game.lan.as_ref().unwrap().hub.guest(1).unwrap();
            assert_eq!(
                guest
                    .inventory
                    .iter()
                    .flatten()
                    .filter(|s| &*s.item == "minecraft:stone")
                    .map(|s| s.count)
                    .sum::<u32>(),
                2
            );
        });
    }

    #[test]
    #[ignore = "daily"]
    fn empty_cursor_policy_is_atomic_and_lasts_one_binding() {
        with_game(|game| {
            let window = backpack_menu(game);
            let menu = game.menu(123, window).unwrap();
            let player = menu.fields().player;
            let mut places = held_places(Hand::Main, 0..3);
            places[1] = MenuSlotPlace::Decoration;
            places[2] = places[2].into_result();
            game.player_back_mod_menu_slots_with_empty_cursor(
                player,
                window,
                places.clone(),
                vec![2],
            )
            .unwrap();
            assert!(game.place_menu_click(123, window, 27, 0, 0));
            for index in [0, 1, 3] {
                assert_eq!(
                    game.player_back_mod_menu_slots_with_empty_cursor(
                        player,
                        window,
                        places.clone(),
                        vec![index]
                    ),
                    Err(MenuSlotBackRefusal::PlaceUnresolved { index })
                );
                assert!(game.place_menu_click(123, window, 2, 40, 2));
                assert!(!game.place_menu_click(123, window, 1, 40, 2));
            }
            game.player_back_mod_menu_slots(player, window, places)
                .unwrap();
            assert!(!game.place_menu_click(123, window, 2, 40, 2));
            assert_eq!(menu.cursor().amount(game), 64);
        });
    }

    #[test]
    #[ignore = "daily"]
    fn ordinary_result_pickup_never_spills_past_the_cursor() {
        with_game(|game| {
            let window = backpack_menu(game);
            let menu = game.menu(123, window).unwrap();
            let mut places = held_places(Hand::Main, 0..2);
            game.player_back_mod_menu_slots(menu.fields().player, window, places.clone())
                .unwrap();
            assert!(game.place_menu_click(123, window, 27, 0, 0));
            for _ in 0..4 {
                assert!(game.place_menu_click(123, window, 1, 1, 0));
            }
            places[1] = places[1].into_result();
            game.player_back_mod_menu_slots(menu.fields().player, window, places)
                .unwrap();
            edit_guest(game, |guest| {
                guest.carried = Some(ItemStack::new("minecraft:stone", 63));
            });
            for button in [0, 1] {
                assert!(game.place_menu_click(123, window, 1, button, 0));
                assert_eq!(held_slot(1).amount(game), 4);
                assert_eq!(menu.cursor().amount(game), 63);
                let guest = game.lan.as_ref().unwrap().hub.guest(1).unwrap();
                assert_eq!(guest.inventory.iter().flatten().count(), 1);
            }
            edit_guest(game, |guest| {
                guest.carried = Some(ItemStack::new("minecraft:stone", 60));
            });
            assert!(game.place_menu_click(123, window, 1, 0, 0));
            assert_eq!(held_slot(1).amount(game), 0);
            assert_eq!(menu.cursor().amount(game), 64);
        });
    }

    #[test]
    #[ignore = "daily"]
    fn a_drag_splits_between_backpack_and_inventory_without_touching_buttons_or_results() {
        use horizon_client::lan::guest::InboxItem;
        use horizon_protocol::packets::play::{ContainerClick, Serverbound};

        with_game(|game| {
            let window = backpack_menu(game);
            let menu = game.menu(123, window).unwrap();
            let mut places = held_places(Hand::Main, 0..27);
            places[2] = MenuSlotPlace::Decoration;
            places[3] = places[3].into_result();
            game.player_back_mod_menu_slots(menu.fields().player, window, places)
                .unwrap();
            edit_guest(game, |guest| {
                guest.load_timeout = 0;
                guest.game_mode = 0;
                guest.inventory[9] = Some(ItemStack::new("minecraft:stone", 11));
            });
            let packets = |game: &mut Game<'_>, clicks: &[(i16, i8, i32)]| {
                edit_guest(game, |guest| {
                    for &(slot, button, input) in clicks {
                        let packet = Serverbound::ContainerClick(ContainerClick {
                            container: window,
                            state: 0,
                            slot,
                            button,
                            input,
                            changed: Vec::new(),
                            carried: None,
                        });
                        guest.inbox.push_back(InboxItem::Packet(packet, None));
                    }
                });
                // Each batch is a new game tick, with its own packet drain.
                game.level_pass.packets_drained = false;
                game.tick_lan_packets();
                let guest = game
                    .lan
                    .as_ref()
                    .unwrap()
                    .hub
                    .guest(1)
                    .expect("guest still placed");
                assert!(guest.inbox.is_empty(), "a pending packet remains");
                assert_eq!(game.menu(123, window), Some(menu), "window disappeared");
            };
            // Select the same slot twice, a button, an output and the held box.
            // Only two real backpack slots and one inventory slot participate.
            packets(game, &[(27, 0, 0), (-999, 0, 5), (0, 1, 5), (1, 1, 5)]);
            assert_eq!(held_slot(0).amount(game), 0);
            assert_eq!(menu.cursor().amount(game), 11);
            packets(
                game,
                &[
                    (0, 1, 5),
                    (2, 1, 5),
                    (3, 1, 5),
                    (54, 1, 5),
                    (28, 1, 5),
                    (-999, 2, 5),
                ],
            );
            let player_slot = ItemPlace::MenuSlot { menu, slot: 28 };
            assert_eq!(held_slot(0).amount(game), 3);
            assert_eq!(held_slot(1).amount(game), 3);
            assert_eq!(player_slot.amount(game), 3);
            assert_eq!(held_slot(2).amount(game) + held_slot(3).amount(game), 0);
            assert_eq!(menu.cursor().amount(game), 2);
            // A stray outside pickup cancels a drag without dropping the cursor.
            packets(game, &[(-999, 0, 5), (0, 1, 5), (-999, 0, 0), (-999, 2, 5)]);
            assert_eq!(held_slot(0).amount(game), 3);
            assert_eq!(menu.cursor().amount(game), 2);
            packets(game, &[(-999, 4, 5), (1, 5, 5), (28, 5, 5), (-999, 6, 5)]);
            assert_eq!(held_slot(1).amount(game), 4);
            assert_eq!(player_slot.amount(game), 4);
            assert_eq!(menu.cursor().amount(game), 0);
        });
    }

    #[test]
    #[ignore = "daily"]
    fn a_drag_rolls_back_changed_slots_and_checks_creative_and_window_state() {
        with_game(|game| {
            let window = backpack_menu(game);
            let menu = game.menu(123, window).unwrap();
            let bind = |game: &mut Game<'_>| {
                game.player_back_mod_menu_slots(
                    menu.fields().player,
                    window,
                    held_places(Hand::Main, 0..27),
                )
                .unwrap();
            };
            bind(game);
            edit_guest(game, |guest| {
                guest.game_mode = 0;
                guest.carried = Some(ItemStack::new("minecraft:stone", 9));
            });
            let select = |game: &mut Game<'_>, kind| {
                for (slot, stage) in [(-999, 0), (0, 1), (28, 1)] {
                    assert!(game.place_menu_click(123, window, slot, kind * 4 + stage, 5));
                }
            };
            let release = |game: &mut Game<'_>, kind| {
                assert!(game.place_menu_click(123, window, -999, kind * 4 + 2, 5));
            };
            select(game, 0);
            edit_guest(game, |g| {
                g.inventory[10] = Some(ItemStack::new("minecraft:dirt", 1))
            });
            release(game, 0);
            assert_eq!(held_slot(0).amount(game), 0);
            assert_eq!(menu.cursor().amount(game), 9);
            assert_eq!(
                game.lan.as_ref().unwrap().hub.guest(1).unwrap().inventory[10],
                Some(ItemStack::new("minecraft:dirt", 1))
            );
            edit_guest(game, |g| g.inventory[10] = None);
            select(game, 0);
            bind(game);
            release(game, 0);
            select(game, 0);
            assert!(game.place_menu_click(123, window, -999, 0, 6));
            release(game, 0);
            select(game, 2);
            release(game, 2);
            assert_eq!(held_slot(0).amount(game), 0);
            assert_eq!(menu.cursor().amount(game), 9);
            edit_guest(game, |g| g.game_mode = 1);
            select(game, 2);
            release(game, 2);
            assert_eq!(held_slot(0).amount(game), 64);
            assert_eq!(ItemPlace::MenuSlot { menu, slot: 28 }.amount(game), 64);
            assert_eq!(menu.cursor().amount(game), 0);
        });
    }

    #[test]
    #[ignore = "daily"]
    fn a_mod_slot_is_shared_by_two_views_and_refuses_a_stale_second_take() {
        use super::super::native_guest_turn_tests::with_guests;
        use mod_api::{AttachmentCodec, AttachmentType, Compound, Holder, PlaceProvider, Tag};
        use std::sync::Arc;

        const PROVIDER: &str = "shared_fixture:inventory";
        static DATA: AttachmentType<Compound> = AttachmentType {
            namespace: "shared_fixture",
            name: "inventory",
            default: Compound::new,
            codec: Some(AttachmentCodec {
                encode: |value| Ok(value.clone()),
                decode: |value| Ok(value.clone()),
            }),
            copy_on_death: false,
            sync: false,
        };
        struct Shared;
        #[mod_api::__subscriptions]
        impl mod_api::Hooks for Shared {
            fn register(
                &self,
                registrar: &mut dyn mod_api::Registrar,
                _: &mod_api::RegistrationContext,
            ) {
                registrar.place_provider(PROVIDER, Arc::new(Shared));
            }
        }
        impl PlaceProvider for Shared {
            fn menu_slot_exists(&self, _: &mut dyn ServerHost, key: u64) -> bool {
                key == 7
            }
            fn menu_slot_capacity(
                &self,
                _: &mut dyn ServerHost,
                _: u64,
                _: &mod_api::ItemResource,
            ) -> u32 {
                0
            }
            fn stack(&self, host: &mut dyn ServerHost, key: u64) -> Option<mod_api::ItemStack> {
                if key != 7 {
                    return None;
                }
                let data = DATA.get_existing(host, Holder::Server).ok()??;
                let Tag::Compound(stack) = data.get(&"item".into())? else {
                    return None;
                };
                mod_api::ItemStack::from_nbt(host, stack)
            }
            fn insert(
                &self,
                _: &mut dyn ServerHost,
                _: &mod_api::Transaction,
                _: u64,
                _: &mod_api::ItemResource,
                _: u32,
            ) -> u32 {
                0
            }
            fn extract(
                &self,
                host: &mut dyn ServerHost,
                _: &mod_api::Transaction,
                key: u64,
                resource: &mod_api::ItemResource,
                amount: u32,
            ) -> u32 {
                let Some(stack) = self.stack(host, key) else {
                    return 0;
                };
                if amount != stack.count() || !resource.matches(&stack) {
                    return 0;
                }
                if DATA.set(host, Holder::Server, Compound::new()).is_ok() {
                    amount
                } else {
                    0
                }
            }
        }

        let mods: mod_api::Mods =
            vec![mod_api::ModEntry::new("shared_fixture", Box::new(Shared))].into();
        crate::game::api_values::install_parts(&mods).unwrap();
        mod_platform::testing::with_mods(mods, || {
            with_guests(|game| {
                game.world_root = game.save.root.clone();
                let host: &mut dyn ServerHost = game;
                let rock = ItemStack::new("minecraft:stone", 4)
                    .try_into_api()
                    .unwrap()
                    .to_nbt(host)
                    .unwrap();
                DATA.set(
                    host,
                    Holder::Server,
                    Compound::from([("item".into(), Tag::Compound(rock))]),
                )
                .unwrap();
                let windows = [12, 13].map(|uuid| {
                    let player = host.player(uuid).unwrap();
                    let window = host
                        .open_menu(
                            uuid,
                            1,
                            mod_api::Text::literal("Shared"),
                            Vec::new(),
                            MenuReplace::CloseFirst,
                        )
                        .unwrap()
                        .unwrap();
                    let mut slots = vec![MenuSlotPlace::Decoration; 9];
                    slots[7] = MenuSlotPlace::ModSlot {
                        provider: PROVIDER,
                        key: 7,
                    };
                    player.back_mod_menu_slots(host, window, slots).unwrap();
                    let menu = host.menu(uuid, window).unwrap();
                    assert_eq!(menu.slot(host, 7).flatten().unwrap().count(), 4);
                    window
                });
                assert!(game.place_menu_click(12, windows[0], 7, 0, 0));
                let host: &mut dyn ServerHost = game;
                let other = host.menu(13, windows[1]).unwrap();
                assert_eq!(other.slot(host, 7).flatten().unwrap().count(), 4);
                assert!(game.place_menu_click(13, windows[1], 7, 0, 0));
                game.refresh_shared_menus();
                let host: &mut dyn ServerHost = game;
                assert_eq!(other.slot(host, 7), Some(None));
                assert_eq!(other.cursor().amount(host), 0);
                let first = host.menu(12, windows[0]).unwrap();
                assert_eq!(first.cursor().amount(host), 4);
            })
        });
    }

    #[test]
    #[ignore = "daily"]
    fn a_guest_block_click_opens_and_backs_a_mod_menu_in_one_turn() {
        use crate::game::{Hit, native_guest_turn_tests::with_guests};
        use horizon_client::{chunk::Chunk, containers::BlockEntity};
        use mod_api::{BlockUpdateFlags, Flow, Hooks, HostSide, InteractionResult};
        use std::sync::Arc;

        struct OpenOnClick;
        #[mod_api::__subscriptions]
        impl Hooks for OpenOnClick {
            fn register(&self, r: &mut dyn mod_api::Registrar, ctx: &mod_api::RegistrationContext) {
                Backpack.register(r, ctx);
            }

            fn right_click_block(
                &self,
                host: HostSide<'_>,
                event: &mut mod_api::RightClickBlockEvent<'_>,
            ) -> Flow {
                let HostSide::Server(host) = host else {
                    return Flow::Continue;
                };
                let player = host.player(event.click.player).unwrap();
                let level = player.entity().level(host).unwrap();
                let block = host.block_entity(level, event.click.pos).unwrap();
                let window = host
                    .open_block_inventory_menu(
                        player,
                        block,
                        3,
                        mod_api::Text::literal("Machine"),
                        Vec::new(),
                        MenuReplace::InPlace,
                    )
                    .unwrap()
                    .unwrap();
                let places = vec![
                    MenuSlotPlace::BlockEntityItems {
                        entity: block,
                        slot: 0,
                        allow_insert: true,
                    },
                    MenuSlotPlace::HeldItem {
                        hand: Hand::Main,
                        slot: 0,
                    },
                ];
                assert_eq!(player.back_mod_menu_slots(host, window, places), Ok(()));
                *event.cancellation_result = InteractionResult::Consume;
                Flow::Cancel
            }
        }

        let mods: mod_api::Mods = vec![mod_api::ModEntry::new(
            "menu_fixture",
            Box::new(OpenOnClick),
        )]
        .into();
        crate::game::api_values::install_parts(&mods).unwrap();
        mod_platform::testing::with_mods(mods, || {
            with_guests(|game| {
                game.options.dedicated = Some(Vec::new());
                game.world
                    .chunks
                    .insert((0, 0), Arc::new(Chunk::empty(0, 0)));
                let pos = [3, 64, 4];
                let chest = game
                    .pack
                    .assets
                    .registry
                    .default_state("minecraft:chest")
                    .unwrap();
                let level = game.level("minecraft:overworld").unwrap();
                assert_eq!(
                    game.level_set_block(level, pos, chest, BlockUpdateFlags::NEIGHBORS),
                    Ok(true)
                );
                let Some(BlockEntity::Chest(chest)) =
                    game.world.block_entities.get_mut(&(3, 64, 4))
                else {
                    panic!("the placed chest has no inventory");
                };
                let stone = ItemStack::new("minecraft:stone", 5);
                chest[0] = Some(stone.clone());
                let mut box_stack = ItemStack::new("minecraft:shulker_box", 1);
                let dirt = ItemStack::new("minecraft:dirt", 2);
                box_stack.data_mut().container.push((0, dirt.clone()));
                game.lan.as_mut().unwrap().hub.update_guest(12, |guest| {
                    guest.selected = 3;
                    guest.inventory[3] = Some(box_stack);
                });

                let hit = Hit {
                    pos,
                    face: [0, 1, 0],
                    point: [3.5, 65.0, 4.5],
                    inside: false,
                };
                let index = game.guest_index(12).unwrap();
                assert!(game.guest_use_item_on(12, index, hit, Hand::Main).unwrap());
                game.run_native_menu_events();
                let guest = game.lan.as_ref().unwrap().hub.guest(12).unwrap();
                let window = guest.menu.as_ref().unwrap().window;
                assert_eq!(game.menu_places_of(12), Some((window, 2, Some(3))));
                assert_eq!(&guest.native_menu[..2], &[Some(stone), Some(dirt)]);
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn a_held_profile_backpack_stays_open_after_its_right_click_scope_ends() {
        use crate::game::native_guest_turn_tests::with_guests;
        use mod_api::{
            Flow, Hooks, HostSide, ITEM_ITEMS, Identifier, InteractionResult, ItemResource,
            ResourceHandler, Transaction, TransferProfileReadError,
        };

        struct ProfileBackpack;
        #[mod_api::__subscriptions]
        impl Hooks for ProfileBackpack {
            fn register(&self, r: &mut dyn mod_api::Registrar, _: &mod_api::RegistrationContext) {
                r.item_capability(&ITEM_ITEMS, "minecraft:player_head", |host, at| {
                    // HeldItem binds the selected inventory slot, including in creative.
                    let ItemPlace::PlayerSlot { player, slot: 0 } = at else {
                        return None;
                    };
                    let backpack = BackpackSlot(*player);
                    backpack
                        .can_read(host)
                        .then_some(Box::new(backpack) as Box<dyn ResourceHandler<ItemResource>>)
                });
            }

            fn right_click_item(
                &self,
                host: HostSide<'_>,
                event: &mut mod_api::RightClickItemEvent<'_>,
            ) -> Flow {
                let HostSide::Server(host) = host else {
                    return Flow::Continue;
                };
                let uuid = event.click.player;
                let player = host.player(uuid).unwrap();
                let window = host
                    .open_menu(
                        uuid,
                        1,
                        mod_api::Text::literal("Backpack"),
                        Vec::new(),
                        MenuReplace::CloseFirst,
                    )
                    .unwrap()
                    .unwrap();
                player
                    .back_mod_menu_slots(host, window, held_places(Hand::Main, 0..1))
                    .unwrap();
                *event.cancellation_result = InteractionResult::Consume;
                Flow::Cancel
            }
        }

        struct BackpackSlot(u128);
        impl BackpackSlot {
            fn can_read(&self, host: &dyn ServerHost) -> bool {
                let id = Identifier::parse_namespaced("profile_backpack:profile").unwrap();
                host.player_transfer_profile_generation(self.0, &id).is_ok()
            }

            fn storage(&self) -> ItemPlace {
                ItemPlace::PlayerSlot {
                    player: self.0,
                    slot: 9,
                }
            }
        }
        impl ResourceHandler<ItemResource> for BackpackSlot {
            fn size(&self, host: &mut dyn ServerHost) -> usize {
                usize::from(self.can_read(host))
            }
            fn resource(&self, host: &mut dyn ServerHost, _: usize) -> Option<ItemResource> {
                self.can_read(host)
                    .then(|| self.storage().resource(host))
                    .flatten()
            }
            fn amount(&self, host: &mut dyn ServerHost, _: usize) -> u32 {
                if self.can_read(host) {
                    self.storage().amount(host)
                } else {
                    0
                }
            }
            fn capacity(&self, _: &mut dyn ServerHost, _: usize, _: &ItemResource) -> u32 {
                0
            }
            fn insert(
                &self,
                _: &mut dyn ServerHost,
                _: &Transaction,
                _: usize,
                _: &ItemResource,
                _: u32,
            ) -> u32 {
                0
            }
            fn extract(
                &self,
                host: &mut dyn ServerHost,
                tx: &Transaction,
                _: usize,
                resource: &ItemResource,
                amount: u32,
            ) -> u32 {
                if self.can_read(host) {
                    self.storage().extract(host, tx, resource, amount)
                } else {
                    0
                }
            }
        }

        let mods: mod_api::Mods = vec![mod_api::ModEntry::new(
            "profile_backpack",
            Box::new(ProfileBackpack),
        )]
        .into();
        crate::game::api_values::install_parts(&mods).unwrap();
        mod_platform::testing::with_mods(mods, || {
            with_guests(|game| {
                game.options.dedicated = Some(Vec::new());
                game.lan.as_mut().unwrap().hub.update_guest(12, |guest| {
                    guest.selected = 0;
                    guest.inventory[0] = Some(ItemStack::new("minecraft:player_head", 1));
                    guest.inventory[9] = Some(ItemStack::new("minecraft:stone", 5));
                });
                let index = game.guest_index(12).unwrap();
                assert!(game.guest_use_item(12, index, Hand::Main, None).unwrap());
                let guest = game.lan.as_ref().unwrap().hub.guest(12).unwrap();
                let window = guest.menu.as_ref().unwrap().window;
                game.run_native_menu_events();
                let menu = game
                    .menu(12, window)
                    .expect("the deferred refresh keeps the menu open");
                assert_eq!(menu.slot(game, 0).flatten().unwrap().count(), 5);
                assert!(game.place_menu_click(12, window, 0, 0, 0));
                assert_eq!(menu.cursor().amount(game), 5);
                assert_eq!(BackpackSlot(12).storage().amount(game), 0);
                let id = Identifier::parse_namespaced("profile_backpack:profile").unwrap();
                let host: &dyn ServerHost = game;
                assert_eq!(
                    host.player_transfer_profile_generation(12, &id),
                    Err(TransferProfileReadError::NotOwned)
                );
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn a_stock_client_menu_mirrors_a_block_inventory_and_protects_outputs() {
        use crate::game::api_values::TryIntoApi;
        use horizon_client::chunk::Chunk;
        use mod_api::{BlockUpdateFlags, ItemResource};
        use std::sync::Arc;

        with_base_game(|game| {
            open_to_lan(game);
            let mut guest = guest(1);
            guest.inventory[9] = Some(ItemStack::new("minecraft:stone", 64));
            game.lan.as_mut().unwrap().hub.guests.push(guest);
            game.world
                .chunks
                .insert((0, 0), Arc::new(Chunk::empty(0, 0)));
            let level = game.level("minecraft:overworld").unwrap();
            let pos = [2, 64, 2];
            let chest = game
                .pack
                .assets
                .registry
                .default_state("minecraft:chest")
                .unwrap();
            let air = game
                .pack
                .assets
                .registry
                .default_state("minecraft:air")
                .unwrap();
            let stone_block = game
                .pack
                .assets
                .registry
                .default_state("minecraft:stone")
                .unwrap();
            let flags = BlockUpdateFlags::NEIGHBORS;
            assert_eq!(game.level_set_block(level, pos, chest, flags), Ok(true));
            let block = game.block_entity(level, pos).unwrap();
            let player = game.player(123).unwrap();
            let plain = [3, 64, 2];
            assert_eq!(
                game.level_set_block(level, plain, stone_block, flags),
                Ok(true)
            );
            assert!(game.block_entity(level, plain).is_none());
            let host: &mut dyn ServerHost = game;
            let opened = host
                .open_inventory_menu_at(
                    player,
                    level,
                    plain,
                    2,
                    mod_api::Text::literal("Plain carrier"),
                    Vec::new(),
                    MenuReplace::CloseFirst,
                )
                .unwrap();
            assert!(opened.is_some());
            assert_eq!(
                host.open_inventory_menu_at(
                    player,
                    level,
                    [4, 68, 2],
                    2,
                    mod_api::Text::literal("Air"),
                    Vec::new(),
                    MenuReplace::CloseFirst
                )
                .unwrap(),
                None
            );
            assert!(host.menu(123, opened.unwrap()).is_some());
            let mut display = vec![None; 27];
            display[1] = Some(
                ItemStack::new("minecraft:gray_stained_glass_pane", 1)
                    .try_into_api()
                    .unwrap(),
            );
            let host: &mut dyn ServerHost = game;
            let window = host
                .open_block_inventory_menu(
                    player,
                    block,
                    3,
                    mod_api::Text::literal("Machine"),
                    display,
                    MenuReplace::CloseFirst,
                )
                .unwrap()
                .unwrap();
            let menu = host.menu(123, window).unwrap();
            let mut places = vec![MenuSlotPlace::Decoration; 27];
            places[19] = MenuSlotPlace::BlockEntityItems {
                entity: block,
                slot: 0,
                allow_insert: true,
            };
            places[24] = MenuSlotPlace::BlockEntityItems {
                entity: block,
                slot: 1,
                allow_insert: false,
            };
            assert_eq!(
                game.player_back_mod_menu_slots(player, window, places),
                Ok(())
            );
            assert!(!game.place_menu_click(123, window, 1, 0, 0));
            assert!(game.place_menu_click(123, window, 27, 0, 1));
            let host: &mut dyn ServerHost = game;
            assert_eq!(ItemPlace::MenuSlot { menu, slot: 19 }.amount(host), 64);
            assert_eq!(ItemPlace::MenuSlot { menu, slot: 1 }.amount(host), 1);

            let output = ItemPlace::MenuSlot { menu, slot: 24 };
            let raw_output = ItemPlace::BlockEntity {
                level,
                pos,
                side: None,
                slot: 1,
            };
            let stone =
                ItemResource::of(&ItemStack::new("minecraft:stone", 1).try_into_api().unwrap());
            assert_eq!(
                host.transaction(|host, tx| Ok::<_, ()>(output.insert(host, tx, &stone, 1))),
                Ok(0)
            );
            assert_eq!(
                host.transaction(|host, tx| Ok::<_, ()>(raw_output.insert(host, tx, &stone, 2))),
                Ok(2)
            );
            game.refresh_shared_menus();
            let host: &mut dyn ServerHost = game;
            assert_eq!(menu.slot(host, 24).flatten().unwrap().count(), 2);
            assert!(game.place_menu_click(123, window, 24, 0, 0));
            let host: &mut dyn ServerHost = game;
            assert_eq!(menu.cursor().amount(host), 2);

            assert_eq!(game.level_set_block(level, pos, air, flags), Ok(true));
            assert_eq!(game.level_set_block(level, pos, chest, flags), Ok(true));
            game.refresh_shared_menus();
            assert!(game.menu(123, window).is_none());
        });
    }

    #[test]
    #[ignore = "daily"]
    fn a_backed_menu_moves_a_potion_with_an_implicit_effect_icon_from_the_hotbar() {
        use crate::game::native_entity_refs::tests::run_on_guest_stack;
        use horizon_items::item_data::parse_stack;
        use horizon_protocol::packets::play::{ContainerClick, Serverbound};
        use mod_api::{ItemResource, ModEntry};

        struct CoolerBacking;
        #[mod_api::__subscriptions]
        impl mod_api::Hooks for CoolerBacking {
            fn register(&self, r: &mut dyn mod_api::Registrar, _: &mod_api::RegistrationContext) {
                let item = r.item_key("minecraft:player_head");
                r.item_container(&item, |_: &dyn mod_api::Host| Some(27));
            }
        }

        run_on_guest_stack(|| {
            let mods: mod_api::Mods =
                vec![ModEntry::new("cooler_backing", Box::new(CoolerBacking))].into();
            crate::game::api_values::install_parts(&mods).unwrap();
            mod_platform::testing::with_mods(mods, || {
                with_base_game(|game| {
                    let parse = |snbt| parse_stack(snbt).unwrap().unwrap();
                    let cooler = parse(
                        r#"{id:"minecraft:player_head",count:1,components:{"minecraft:custom_data":{PublicBukkitValues:{"slimefun:slimefun_item":"COOLER"}}}}"#,
                    );
                    let potion = r#"{id:"minecraft:potion",count:1,components:{"minecraft:custom_data":{PublicBukkitValues:{"slimefun:slimefun_item":"GOLDEN_APPLE_JUICE"}},"minecraft:custom_name":"Golden Apple Juice","minecraft:potion_contents":{custom_effects:[{id:"minecraft:health_boost",duration:400}]}}}"#;
                    let serving = parse(potion);
                    let expected = ItemResource::of(&serving.try_into_api().unwrap());
                    let different = potion.replace("duration:400", "duration:400,show_icon:0b");
                    let different = ItemResource::of(&parse(&different).try_into_api().unwrap());
                    assert_ne!(different, expected);

                    open_to_lan(game);
                    let mut player = guest(1);
                    player.loaded = true;
                    player.load_timeout = 0;
                    player.selected = 0;
                    player.inventory[0] = Some(cooler);
                    player.inventory[2] = Some(serving);
                    game.lan.as_mut().unwrap().hub.guests.push(player);
                    let host: &mut dyn ServerHost = game;
                    let window = host
                        .open_menu(
                            123,
                            3,
                            mod_api::Text::literal("Cooler [27 Slots]"),
                            Vec::new(),
                            MenuReplace::CloseFirst,
                        )
                        .unwrap()
                        .unwrap();
                    let player = game.player(123).unwrap();
                    game.player_back_mod_menu_slots(player, window, held_places(Hand::Main, 0..27))
                        .unwrap();
                    let menu = game.menu(123, window).unwrap();
                    assert_eq!(
                        game.menu_slot_backing(menu, 56),
                        Some(MenuSlotBacking::Player(2))
                    );
                    let source = ItemPlace::MenuSlot { menu, slot: 56 };
                    let host: &mut dyn ServerHost = game;
                    // A different resolved icon setting is a different resource.
                    assert_eq!(
                        host.transaction(|host, tx| Ok::<_, ()>(
                            source.extract(host, tx, &different, 1)
                        )),
                        Ok(0)
                    );
                    assert_eq!(source.resource(host), Some(expected.clone()));

                    let click = |game: &mut Game<'_>, slot| {
                        game.lan_guest_packet(
                            1,
                            Serverbound::ContainerClick(ContainerClick {
                                container: window,
                                state: 0,
                                slot,
                                button: 0,
                                input: 0,
                                changed: Vec::new(),
                                carried: None,
                            }),
                        );
                        game.run_native_menu_events();
                    };
                    click(game, 56);
                    let host: &mut dyn ServerHost = game;
                    assert!(
                        source.stack(host).is_none(),
                        "the authoritative hotbar is empty"
                    );
                    assert_eq!(menu.cursor().resource(host), Some(expected.clone()));

                    click(game, 7);
                    let host: &mut dyn ServerHost = game;
                    assert!(menu.cursor().stack(host).is_none());
                    assert_eq!(held_slot(7).resource(host), Some(expected));
                    assert!(source.stack(host).is_none());
                });
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn a_shift_click_into_a_held_backpack_writes_through_its_handler() {
        with_game(|game| {
            let window = backpack_menu(game);
            let host: &mut dyn ServerHost = game;
            let menu = host.menu(123, window).unwrap();
            // Unbacked, the menu is the mod's own, as before.
            assert_eq!(menu.slot_backing(host, 0), Some(MenuSlotBacking::Native(0)));
            assert!(!game.place_menu_click(123, window, 27, 0, 1));

            let player = menu.fields().player;
            let places: Vec<_> = (0..27)
                .map(|slot| MenuSlotPlace::HeldItem {
                    hand: Hand::Main,
                    slot,
                })
                .collect();
            assert_eq!(
                game.player_back_mod_menu_slots(player, window + 1, places.clone()),
                Err(MenuSlotBackRefusal::NoPlayerOrWindow)
            );
            assert_eq!(
                game.player_back_mod_menu_slots(player, window, places),
                Ok(())
            );
            let host: &mut dyn ServerHost = game;
            assert_eq!(
                menu.slot_backing(host, 0),
                Some(MenuSlotBacking::Place(MenuSlotPlace::HeldItem {
                    hand: Hand::Main,
                    slot: 0
                }))
            );

            // Inventory slot 9 is menu slot 27: a shift-click moves the stone into the box.
            assert!(game.place_menu_click(123, window, 27, 0, 1));
            let host: &mut dyn ServerHost = game;
            assert_eq!(held_slot(0).amount(host), 64);
            assert_eq!(ItemPlace::MenuSlot { menu, slot: 27 }.stack(host), None);
            assert_eq!(ItemPlace::MenuSlot { menu, slot: 0 }.amount(host), 64);

            // The box's own hotbar slot (menu slot 54) takes no click.
            assert!(game.place_menu_click(123, window, 54, 0, 0));
            let host: &mut dyn ServerHost = game;
            assert_eq!(menu.cursor().stack(host), None);
            let held = ItemPlace::PlayerHand {
                player: 123,
                hand: Hand::Main,
            };
            assert_eq!(held.amount(host), 1, "the box stays in the hand");

            // The box gone from the hand, the write's notice closes the menu once taken.
            let resource = held.resource(host).unwrap();
            let taken =
                host.transaction(|host, tx| Ok::<_, ()>(held.extract(host, tx, &resource, 1)));
            assert_eq!(taken, Ok(1));
            game.run_native_menu_events();
            let host: &mut dyn ServerHost = game;
            assert_eq!(host.menu(123, window), None);
        });
    }

    /// The guest's record, to change their hands as a packet or a command would.
    fn edit_guest(game: &mut Game<'_>, edit: impl FnOnce(&mut horizon_client::lan::guest::Guest)) {
        let guests = &mut game.lan.as_mut().unwrap().hub.guests;
        let index = guests.connection_index(1).unwrap();
        guests.update(index, edit);
    }

    fn held_places(hand: Hand, slots: std::ops::Range<usize>) -> Vec<MenuSlotPlace> {
        slots
            .map(|slot| MenuSlotPlace::HeldItem { hand, slot })
            .collect()
    }

    #[test]
    #[ignore = "daily"]
    fn a_backed_menu_refusal_keeps_both_panes_and_the_cursor() {
        struct KeepStone;
        #[mod_api::__subscriptions]
        impl mod_api::Hooks for KeepStone {
            fn backed_menu_click_pre(
                &self,
                host: &dyn mod_api::Host,
                event: &mut mod_api::BackedMenuClickPreEvent<'_>,
            ) -> mod_api::Flow {
                if event.player == 123
                    && event.window > 0
                    && matches!(event.slot, 0 | 27)
                    && event.stack.item().id(host) == "minecraft:stone"
                    && matches!(event.stack.count(), 32 | 64)
                {
                    return mod_api::Flow::Cancel;
                }
                mod_api::Flow::Continue
            }
        }
        let mods: mod_api::Mods = vec![
            mod_api::ModEntry::new("backpack_fixture", Box::new(Backpack)),
            mod_api::ModEntry::new("keep_stone", Box::new(KeepStone)),
        ]
        .into();
        crate::game::api_values::install_parts(&mods).unwrap();
        mod_platform::testing::with_mods(mods, || {
            with_base_game(|game| {
                let window = backpack_menu(game);
                let menu = game.menu(123, window).unwrap();
                game.player_back_mod_menu_slots(
                    menu.fields().player,
                    window,
                    held_places(Hand::Main, 0..27),
                )
                .unwrap();
                let player_slot = ItemPlace::MenuSlot { menu, slot: 27 };
                for (button, mode) in [(0, 0), (1, 0), (0, 1)] {
                    assert!(game.place_menu_click(123, window, 27, button, mode));
                    assert_eq!(player_slot.amount(game), 64);
                    assert_eq!(menu.cursor().amount(game), 0);
                    assert_eq!(held_slot(0).amount(game), 0);
                }
                // An allowed slot may supply the cursor and an empty slot may receive it.
                edit_guest(game, |guest| {
                    guest.inventory[10] = Some(ItemStack::new("minecraft:stone", 32));
                });
                assert!(game.place_menu_click(123, window, 28, 0, 0));
                assert_eq!(menu.cursor().amount(game), 32);
                assert!(game.place_menu_click(123, window, 0, 0, 0));
                assert_eq!(held_slot(0).amount(game), 32);
                for (button, mode) in [(0, 0), (1, 0), (1, 1)] {
                    assert!(game.place_menu_click(123, window, 0, button, mode));
                    assert_eq!(held_slot(0).amount(game), 32);
                    assert_eq!(menu.cursor().amount(game), 0);
                }
                edit_guest(game, |guest| {
                    guest.carried = Some(ItemStack::new("minecraft:stone", 7));
                });
                assert!(game.place_menu_click(123, window, 0, 0, 0));
                assert_eq!(held_slot(0).amount(game), 32);
                assert_eq!(menu.cursor().amount(game), 7);
                assert!(!game.place_menu_click(123, window, 0, 40, 2));
            });
        });
    }

    /// Stone in the box, inventory slot 9 and the menu's own slots: un-backing keeps it at 64.
    fn stone(game: &mut Game<'_>, menu: MenuRef) -> u32 {
        let host: &mut dyn ServerHost = game;
        let boxed: u32 = (0..27).map(|n| held_slot(n).amount(host)).sum();
        let own: u32 = (0..27)
            .map(|slot| match menu.slot_backing(host, slot) {
                // A backed slot is a view of the box, already counted above.
                Some(MenuSlotBacking::Native(_)) => ItemPlace::MenuSlot { menu, slot }.amount(host),
                _ => 0,
            })
            .sum();
        let carried = ItemPlace::PlayerSlot {
            player: 123,
            slot: 9,
        }
        .amount(host);
        boxed + own + carried
    }

    #[test]
    #[ignore = "daily"]
    fn un_backing_or_shortening_empties_the_mirrored_slots_and_keeps_the_items_once() {
        with_game(|game| {
            let window = backpack_menu(game);
            let host: &mut dyn ServerHost = game;
            let menu = host.menu(123, window).unwrap();
            let player = menu.fields().player;
            let places = held_places(Hand::Main, 0..27);
            assert_eq!(
                game.player_back_mod_menu_slots(player, window, places),
                Ok(())
            );
            assert!(game.place_menu_click(123, window, 27, 0, 1));
            assert_eq!(stone(game, menu), 64);
            // Shortened to slot 1 of the box: menu slot 0 shows that empty slot, the rest nothing.
            let places = held_places(Hand::Main, 1..2);
            assert_eq!(
                game.player_back_mod_menu_slots(player, window, places),
                Ok(())
            );
            let host: &mut dyn ServerHost = game;
            assert_eq!(ItemPlace::MenuSlot { menu, slot: 0 }.amount(host), 0);
            assert_eq!(held_slot(0).amount(host), 64);
            assert_eq!(stone(game, menu), 64);
            // Un-backed: the menu's own slots hold no copy to take out.
            assert_eq!(
                game.player_back_mod_menu_slots(player, window, Vec::new()),
                Ok(())
            );
            let host: &mut dyn ServerHost = game;
            assert_eq!(menu.slot_backing(host, 0), Some(MenuSlotBacking::Native(0)));
            assert_eq!(ItemPlace::MenuSlot { menu, slot: 0 }.stack(host), None);
            assert_eq!(stone(game, menu), 64);
        });
    }

    #[test]
    #[ignore = "daily"]
    fn a_backing_names_why_it_refuses() {
        with_game(|game| {
            let window = backpack_menu(game);
            let host: &mut dyn ServerHost = game;
            let menu = host.menu(123, window).unwrap();
            let player = menu.fields().player;
            let back = |game: &mut Game<'_>, places| {
                game.player_back_mod_menu_slots(player, window, places)
            };
            assert_eq!(
                back(game, held_places(Hand::Main, 0..28)),
                Err(MenuSlotBackRefusal::TooManyPlaces)
            );
            // Nothing in the offhand: the second place names no storage.
            let mut places = held_places(Hand::Main, 0..1);
            places.extend(held_places(Hand::Off, 0..1));
            assert_eq!(
                back(game, places),
                Err(MenuSlotBackRefusal::PlaceUnresolved { index: 1 })
            );
            // A block's menu shows its block's slots: no backing is stored for it.
            edit_guest(game, |g| {
                g.menu.as_mut().unwrap().slots = Slots::Block((0, 64, 0));
            });
            assert_eq!(
                back(game, held_places(Hand::Main, 0..1)),
                Err(MenuSlotBackRefusal::UnsupportedMenu)
            );
            assert_eq!(game.menu_places_of(1), None);
        });
    }

    #[test]
    #[ignore = "daily"]
    fn the_player_backs_their_menu_from_their_own_turn() {
        with_game(|game| {
            let window = backpack_menu(game);
            let host: &mut dyn ServerHost = game;
            let menu = host.menu(123, window).unwrap();
            let player = menu.fields().player;
            let stone = ItemPlace::PlayerSlot {
                player: 123,
                slot: 9,
            }
            .resource(host)
            .unwrap();
            let put =
                host.transaction(|host, tx| Ok::<_, ()>(held_slot(4).insert(host, tx, &stone, 5)));
            assert_eq!(put, Ok(5));
            // As a mod's `use_item` backs it: with the player swapped in for their turn.
            let backed = game.as_guest(1, |game| {
                game.player_back_mod_menu_slots(player, window, held_places(Hand::Main, 0..27))
            });
            assert_eq!(backed, Some(Ok(())));
            // The mirror is filled after the turn, with the box's contents.
            game.run_native_menu_events();
            let guest = game.lan.as_ref().unwrap().hub.guest(1).unwrap();
            assert_eq!(guest.native_menu[4].as_ref().map(|s| s.count), Some(5));
            // And the menu's clicks go through the box: the 64 stone fill slot 4 up, the rest slot 0.
            assert!(game.place_menu_click(123, window, 27, 0, 1));
            let host: &mut dyn ServerHost = game;
            assert_eq!(
                (held_slot(4).amount(host), held_slot(0).amount(host)),
                (64, 5)
            );
        });
    }

    #[test]
    fn the_held_hands_are_the_selected_slot_and_the_offhand_40() {
        let mut inventory = vec![None; 41];
        inventory[3] = Some(ItemStack::new("minecraft:shulker_box", 1));
        let offhand = ItemStack::new("minecraft:stone", 1);
        let item = |held: (usize, Option<&ItemStack>)| (held.0, held.1.map(|s| s.item.to_string()));
        let main = item(held_in(&inventory, Some(&offhand), 3, Hand::Main));
        assert_eq!(main, (3, Some("minecraft:shulker_box".to_string())));
        let off = item(held_in(&inventory, Some(&offhand), 3, Hand::Off));
        assert_eq!(off, (40, Some("minecraft:stone".to_string())));
        assert_eq!(item(held_in(&inventory, None, 5, Hand::Main)), (5, None));
    }

    #[test]
    fn a_waiting_backing_queues_a_notice_once_per_window() {
        let backing = |window, noticed| {
            Some(MenuSlotPlaces {
                window,
                places: held_places(Hand::Main, 0..27),
                take_only: vec![false; 27],
                empty_cursor_outputs: Vec::new(),
                last_stacks: vec![None; 27],
                initialized: false,
                locked: Some(0),
                held: [None, None],
                mod_bound: Vec::new(),
                noticed,
                drag: None,
            })
        };
        let mut entry = None;
        // A turn's first backing waits for a notice: one is queued.
        assert!(replace_backing(&mut entry, backing(1, true)));
        // A second one in the same turn: the queued notice looks at it too.
        assert!(!replace_backing(&mut entry, backing(1, true)));
        // Another window waits for its own.
        assert!(replace_backing(&mut entry, backing(2, true)));
        // A backing outside the turn fills the mirror itself, and takes the backing away.
        assert!(!replace_backing(&mut entry, backing(2, false)));
        assert!(!replace_backing(&mut entry, None));
        assert!(entry.is_none());
        // Once the notice is taken (`noticed` cleared), the next turn's backing queues again.
        entry = backing(1, false);
        assert!(replace_backing(&mut entry, backing(1, true)));
    }

    #[test]
    #[ignore = "daily"]
    fn backing_twice_in_one_turn_queues_one_notice() {
        with_game(|game| {
            let window = backpack_menu(game);
            let host: &mut dyn ServerHost = game;
            let player = host.menu(123, window).unwrap().fields().player;
            let backed = game.as_guest(1, |game| {
                let first =
                    game.player_back_mod_menu_slots(player, window, held_places(Hand::Main, 0..27));
                let second =
                    game.player_back_mod_menu_slots(player, window, held_places(Hand::Main, 0..27));
                (first, second)
            });
            assert_eq!(backed, Some((Ok(()), Ok(()))));
            let notices = game.lan.as_ref().unwrap().hub.native_menu_events.iter();
            let changed = notices
                .filter(|event| matches!(event, NativeMenuEvent::PlacesChanged { .. }))
                .count();
            assert_eq!(changed, 1);
        });
    }

    #[test]
    #[ignore = "daily"]
    fn a_creative_shift_click_fills_the_held_backpack_not_a_copy() {
        with_game(|game| {
            let window = backpack_menu(game);
            edit_guest(game, |g| g.game_mode = 1);
            let host: &mut dyn ServerHost = game;
            let menu = host.menu(123, window).unwrap();
            let player = menu.fields().player;
            let places = held_places(Hand::Main, 0..27);
            assert_eq!(
                game.player_back_mod_menu_slots(player, window, places),
                Ok(())
            );
            assert!(game.place_menu_click(123, window, 27, 0, 1));
            let host: &mut dyn ServerHost = game;
            assert_eq!(
                held_slot(0).amount(host),
                64,
                "the box in the hand holds it"
            );
            let guest = game.lan.as_ref().unwrap().hub.guest(1).unwrap();
            let boxes = guest
                .inventory
                .iter()
                .flatten()
                .filter(|s| &*s.item == "minecraft:shulker_box")
                .count();
            assert_eq!(boxes, 1, "no second box");
        });
    }

    #[test]
    #[ignore = "daily"]
    fn a_write_into_the_box_is_mirrored_at_its_notice() {
        with_game(|game| {
            let window = backpack_menu(game);
            let host: &mut dyn ServerHost = game;
            let menu = host.menu(123, window).unwrap();
            let player = menu.fields().player;
            let places = held_places(Hand::Main, 0..27);
            assert_eq!(
                game.player_back_mod_menu_slots(player, window, places),
                Ok(())
            );
            let host: &mut dyn ServerHost = game;
            let stone = ItemPlace::PlayerSlot {
                player: 123,
                slot: 9,
            }
            .resource(host)
            .unwrap();
            let put =
                host.transaction(|host, tx| Ok::<_, ()>(held_slot(4).insert(host, tx, &stone, 5)));
            assert_eq!(put, Ok(5));
            let shown = |game: &Game<'_>| {
                let guest = game.lan.as_ref().unwrap().hub.guest(1).unwrap();
                guest.native_menu[4].as_ref().map(|s| s.count)
            };
            assert_eq!(shown(game), None, "mirrored after the write, not inside it");
            game.run_native_menu_events();
            assert_eq!(shown(game), Some(5));
        });
    }

    /// The bound stack replaced by `replace`, then a shift-click: the menu closes and the click
    /// moves nothing.
    fn replaced_closes(hand: Hand, replace: impl FnOnce(&mut horizon_client::lan::guest::Guest)) {
        with_game(|game| {
            let window = backpack_menu(game);
            if hand == Hand::Off {
                edit_guest(game, |g| g.offhand = g.inventory[0].take());
            }
            let host: &mut dyn ServerHost = game;
            let menu = host.menu(123, window).unwrap();
            let player = menu.fields().player;
            let places = held_places(hand, 0..27);
            assert_eq!(
                game.player_back_mod_menu_slots(player, window, places),
                Ok(())
            );
            edit_guest(game, replace);
            assert!(game.place_menu_click(123, window, 27, 0, 1));
            let host: &mut dyn ServerHost = game;
            assert_eq!(host.menu(123, window), None);
            let carried = ItemPlace::PlayerSlot {
                player: 123,
                slot: 9,
            };
            assert_eq!(carried.amount(host), 64);
        });
    }

    #[test]
    #[ignore = "daily"]
    fn another_stack_in_the_hand_closes_the_menu() {
        replaced_closes(Hand::Main, |g| {
            g.inventory[0] = Some(ItemStack::new("minecraft:red_shulker_box", 1));
        });
    }

    #[test]
    #[ignore = "daily"]
    fn another_stack_in_the_offhand_closes_the_menu() {
        replaced_closes(Hand::Off, |g| {
            g.offhand = Some(ItemStack::new("minecraft:red_shulker_box", 1));
        });
    }

    #[test]
    #[ignore = "daily"]
    fn another_hotbar_slot_selected_closes_the_menu() {
        replaced_closes(Hand::Main, |g| {
            g.inventory[1] = Some(ItemStack::new("minecraft:shulker_box", 1));
            g.selected = 1;
        });
    }

    #[test]
    #[ignore = "daily"]
    fn a_backpack_in_a_mod_place_backs_the_menu_never_goes_into_itself_and_closes_once_gone() {
        with_game(|game| {
            let window = backpack_menu(game);
            // The box worn in back slot 0 (inventory slot 20, menu slot 38) instead of held.
            edit_guest(game, |g| g.inventory[20] = g.inventory[0].take());
            let host: &mut dyn ServerHost = game;
            let menu = host.menu(123, window).unwrap();
            let player = menu.fields().player;
            let places: Vec<_> = (0..27)
                .map(|slot| MenuSlotPlace::ModItem {
                    provider: BACK,
                    key: 0,
                    slot,
                })
                .collect();
            assert_eq!(
                game.player_back_mod_menu_slots(player, window, places),
                Ok(())
            );

            // Inventory slot 9 is menu slot 27: a shift-click moves the stone into the box.
            assert!(game.place_menu_click(123, window, 27, 0, 1));
            let in_box = ItemPlace::Nested {
                parent: Box::new(back_slot(0)),
                slot: 0,
            };
            let host: &mut dyn ServerHost = game;
            assert_eq!(in_box.amount(host), 64);
            assert_eq!(ItemPlace::MenuSlot { menu, slot: 0 }.amount(host), 64);

            // Taking the box out of its place, onto the cursor or into itself, is undone.
            for mode in [0, 1] {
                assert!(game.place_menu_click(123, window, 38, 0, mode));
                let host: &mut dyn ServerHost = game;
                assert_eq!(back_slot(0).amount(host), 1, "the box stays in its place");
                assert_eq!(menu.cursor().stack(host), None);
                assert_eq!(in_box.amount(host), 64);
                assert!(host.menu(123, window).is_some());
            }

            // The box gone from its place, the write's notice closes the menu once taken.
            let host: &mut dyn ServerHost = game;
            let worn = ItemPlace::Mod {
                provider: BACK,
                key: 0,
            };
            let resource = worn.resource(host).unwrap();
            let taken =
                host.transaction(|host, tx| Ok::<_, ()>(worn.extract(host, tx, &resource, 1)));
            assert_eq!(taken, Ok(1));
            game.run_native_menu_events();
            let host: &mut dyn ServerHost = game;
            assert_eq!(host.menu(123, window), None);
        });
    }

    #[test]
    #[ignore = "daily"]
    fn a_click_once_a_place_no_longer_resolves_closes_the_menu_and_moves_nothing() {
        with_game(|game| {
            let window = backpack_menu(game);
            edit_guest(game, |g| g.inventory[20] = g.inventory[0].take());
            let host: &mut dyn ServerHost = game;
            let menu = host.menu(123, window).unwrap();
            let player = menu.fields().player;
            // Menu slot 0 shows the box's slot 1, menu slot 1 its slot 0.
            let places = [1, 0]
                .map(|slot| MenuSlotPlace::ModItem {
                    provider: BACK,
                    key: 0,
                    slot,
                })
                .to_vec();
            assert_eq!(
                game.player_back_mod_menu_slots(player, window, places),
                Ok(())
            );
            // The box shrinks to one slot, the same stack in its place: menu slot 0 names none.
            BOX_SIZE.set(1);
            assert!(game.place_menu_click(123, window, 27, 0, 1));
            BOX_SIZE.set(27);
            let host: &mut dyn ServerHost = game;
            assert_eq!(host.menu(123, window), None, "the menu closed");
            let in_box = ItemPlace::Nested {
                parent: Box::new(back_slot(0)),
                slot: 0,
            };
            assert_eq!(in_box.amount(host), 0, "nothing went into the box");
            let carried = ItemPlace::PlayerSlot {
                player: 123,
                slot: 9,
            };
            assert_eq!(
                carried.amount(host),
                64,
                "the stone stayed in the inventory"
            );
        });
    }
}
