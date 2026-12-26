//! Simulate only the player services exercised by the packaged guest. The recipe,
//! permission check, inventory transaction and research logic all run in WASM.
#[path = "slimefun_player/consumption.rs"]
mod consumption;
use mod_api::{
    __private::{
        built,
        game::{BackendMutRefOf, BackendRefOf, Fields, menu_ref},
    },
    prelude::*,
    testing::FakeHost,
    *,
};
use std::sync::Arc;

pub(super) const GUIDE_ITEMS: &[&str] = &[
    "name_tag",
    "gray_stained_glass_pane",
    "lime_stained_glass_pane",
    "black_stained_glass_pane",
    "knowledge_book",
    "barrier",
    "crafting_table",
    "dropper",
    "iron_ingot",
    "flint_and_steel",
    "observer",
    "raw_iron",
    "furnace",
    "blast_furnace",
    "cookie",
    "potion",
];

struct PlayerHost {
    game: FakeHost,
    level: i32,
    before: Vec<i32>,
    guide_allowed: bool,
    consume_allowed: Result<bool, PermissionError>,
    paid_unlocks: Vec<i32>,
    window: i32,
    menu_items: Vec<Option<ItemStack>>,
}

impl Host for PlayerHost {
    fn backend(&self) -> Option<BackendRef<'_>> {
        Some(BackendRef::of(self))
    }
}
impl ServerHost for PlayerHost {
    fn backend_mut(&mut self) -> Option<BackendMutRef<'_>> {
        Some(BackendMutRef::of(self))
    }
}
impl Backend for PlayerHost {}
impl BackendMut for PlayerHost {}
mod_api::impl_host_areas!(PlayerHost, except(config, items, players, recipes));
mod_api::impl_server_host_areas!(
    PlayerHost,
    except(config, menus, mod_state, players, services)
);
mod_api::impl_backend_areas!(PlayerHost, except(keys, menus, players));
mod_api::impl_backend_mut_areas!(PlayerHost, except(items, players));
impl PlayersClientBackend for PlayerHost {}
impl PlayersClientBackendMut for PlayerHost {}

impl ConfigHost for PlayerHost {
    fn horizon_version(&self) -> &'static str {
        "test-engine"
    }
    fn game_version(&self) -> &'static str {
        "26.4.1"
    }
    fn dimension(&self) -> &'static str {
        "minecraft:overworld"
    }
}

impl ServicesServerHost for PlayerHost {
    fn commands(&mut self) -> &mut dyn Commands {
        &mut self.game.commands
    }
    fn players(&self) -> &dyn Players {
        &self.game.players
    }
}

impl ConfigServerHost for PlayerHost {
    fn server_local_minute(&self) -> [i32; 5] {
        [2026, 12, 22, 15, 30]
    }
}

impl MenusServerHost for PlayerHost {
    fn open_menu(
        &mut self,
        uuid: u128,
        rows: u8,
        _: Text,
        items: Vec<Option<ItemStack>>,
        replace: MenuReplace,
    ) -> Result<Option<i32>, StackWriteError> {
        assert!(self.player(uuid).is_some());
        assert_eq!(replace, MenuReplace::CloseFirst);
        assert_eq!(items.len(), usize::from(rows) * 9);
        self.window += 1;
        self.menu_items = items;
        Ok(Some(self.window))
    }

    fn menu(&self, uuid: u128, window: i32) -> Option<MenuRef> {
        let player = self.player(uuid)?;
        (window == self.window).then(|| menu_ref(player, window, window as u64))
    }
}

impl MenusClientBackend for PlayerHost {}
impl MenusBackend for PlayerHost {
    fn menu_slot(&self, menu: MenuRef, slot: usize) -> Option<Option<ItemStack>> {
        assert_eq!(menu.fields().window, self.window);
        self.menu_items.get(slot).cloned()
    }
}

impl RecipesHost for PlayerHost {
    fn recipes_of_type(&self, kind: &str) -> Arc<[Recipe]> {
        let id = match kind {
            "minecraft:smelting" => "minecraft:iron_ingot_from_smelting_raw_iron",
            "minecraft:blasting" => "minecraft:iron_ingot_from_blasting_raw_iron",
            _ => return Arc::from([]),
        };
        let ingot = self
            .item_key(&Identifier::parse("minecraft:iron_ingot").unwrap())
            .unwrap();
        let mut recipe = Recipe::new(id, kind, Arc::new(serde_json::json!({})));
        recipe
            .ingredients
            .push(Ingredient::of(vec!["minecraft:raw_iron".into()]));
        recipe.results.push(ItemStack::new(ingot, 1).unwrap());
        Arc::from([recipe])
    }
}

impl ItemsHost for PlayerHost {
    fn item_default_component(&self, item: ItemKey, component: &str) -> Option<Tag> {
        self.game.item_default_component(item, component)
    }
    fn item_key(&self, id: &Identifier) -> Option<ItemKey> {
        self.game.item_key(id)
    }
    fn max_stack_size(&self, item: ItemKey) -> Option<u32> {
        self.game.max_stack_size(item)
    }
}

impl KeysBackend for PlayerHost {
    fn item_key_id(&self, key: ItemKey) -> String {
        self.game.item_key_id(key)
    }
}

impl ItemsBackendMut for PlayerHost {
    fn game_stack(&mut self, place: &ItemPlace) -> Option<ItemStack> {
        self.game.game_stack(place)
    }

    fn game_insert(
        &mut self,
        place: &ItemPlace,
        resource: &ItemResource,
        amount: u32,
        tx: &Transaction,
    ) -> Result<u32, StackWriteError> {
        self.game.game_insert(place, resource, amount, tx)
    }
}

impl PlayersHost for PlayerHost {
    fn player(&self, uuid: u128) -> Option<PlayerRef> {
        self.game.player(uuid)
    }
}

impl PlayersServerHost for PlayerHost {
    fn player_inventory_slot_empty(&self, player: PlayerRef, slot: u32) -> Option<bool> {
        self.game.player_inventory_slot_empty(player, slot)
    }

    fn permission_query_read(
        &self,
        node: &PermissionNode,
        owner: u128,
        contexts: &[PermissionContext],
    ) -> Result<PermissionRead, PermissionError> {
        if node.name == "slimefun.test.consume" {
            assert_eq!(self.game.players.acting, Some(owner));
            assert!(contexts.is_empty());
            return Ok(PermissionRead {
                value: PermissionValue::Boolean(self.consume_allowed?),
                builtin: false,
            });
        }
        assert!(matches!(
            node.name.as_str(),
            "slimefun.command.guide" | "slimefun.command.search"
        ));
        assert!(self.player(owner).is_some());
        Ok(PermissionRead {
            value: PermissionValue::Boolean(self.guide_allowed),
            builtin: false,
        })
    }
}

impl PlayersBackend for PlayerHost {
    fn player_game_mode(&self, _: PlayerRef) -> Option<GameMode> {
        Some(GameMode::Survival)
    }
    fn player_client_language(&self, _: PlayerRef) -> Option<String> {
        Some("zh_cn".to_owned())
    }
    fn player_persistent_data(&self, player: PlayerRef) -> Option<Compound> {
        self.game.player_persistent_data(player)
    }
    fn player_paper_persistent_value(&self, _: PlayerRef, _: &Identifier) -> Option<Tag> {
        None
    }
    fn player_experience(&self, _: PlayerRef) -> Option<PlayerExperience> {
        Some(
            built::PlayerExperience {
                level: self.level,
                progress: 0.0,
                total: 0,
            }
            .into(),
        )
    }
}

impl PlayersBackendMut for PlayerHost {
    fn player_play_sound(&mut self, _: PlayerRef, _: &str, _: SoundSource, _: f32, _: f32) -> bool {
        true
    }
    fn player_set_persistent_data(
        &mut self,
        player: PlayerRef,
        data: Compound,
    ) -> Result<(), PlayerDataRefusal> {
        self.game.player_set_persistent_data(player, data)
    }
    fn player_set_experience_levels(&mut self, _: PlayerRef, level: i32) -> bool {
        self.level = level;
        true
    }
    fn player_tell(&mut self, _: PlayerRef, _: Text) -> Result<bool, TextFormError> {
        Ok(true)
    }
}

impl ModStateServerHost for PlayerHost {
    fn transaction_open(&mut self) -> TransactionSeal {
        self.before.push(self.level);
        self.game.transaction_open()
    }
    fn transaction_current(&self) -> Option<Transaction> {
        self.game.transaction_current()
    }
    fn transaction_close(&mut self, seal: &TransactionSeal, commit: bool) {
        self.game.transaction_close(seal, commit);
        let level = self.before.pop().unwrap();
        if !commit {
            self.level = level;
        }
    }
    fn mod_action_cancelled(&mut self, topic: &str, payload: &str) -> bool {
        assert_eq!(topic, "slimefun:research_unlock");
        assert!(payload.contains("slimefun:lumps"));
        self.paid_unlocks.push(self.level);
        false
    }
}

fn check_guide(host: &mut PlayerHost, owner: u128) {
    let material = |host: &PlayerHost, slot: usize| {
        host.item_key_id(host.menu_items[slot].as_ref().unwrap().item())
    };
    let click = |host: &mut PlayerHost, slot, size| {
        let window = host.window;
        mod_api::dispatch_menu_clicked(host, owner, window, slot, 0, 0);
        assert_eq!(host.window, window + 1, "click on slot {slot}");
        assert_eq!(host.menu_items.len(), size, "click on slot {slot}");
        mod_api::dispatch_menu_closed(host, owner, window);
    };
    assert_eq!(host.menu_items.len(), 54);
    let search = host.menu_items.clone();
    assert_eq!(material(host, 9), "minecraft:dropper");
    click(host, 9, 27);
    let recipe = host.menu_items.clone();
    let output = recipe[16].as_ref().unwrap();
    assert_eq!(output.count(), 1);
    assert_eq!(
        output
            .components()
            .unwrap()
            .as_nbt()
            .get(&"minecraft:custom_data".into())
            .and_then(|tag| tag.get("PublicBukkitValues"))
            .and_then(|tag| tag.get("slimefun:slimefun_item")),
        Some(&Tag::String("IGNITION_CHAMBER".into()))
    );
    assert_eq!(material(host, 3), "minecraft:iron_ingot");
    // Follow the actual ingredient shown by the guest. The host only supplies
    // the two cooking recipes, leaving page construction and history to WASM.
    click(host, 3, 36);
    assert_eq!(material(host, 10), "minecraft:furnace");
    assert_eq!(material(host, 13), "minecraft:raw_iron");
    assert_eq!(material(host, 16), "minecraft:iron_ingot");
    click(host, 34, 36);
    assert_eq!(material(host, 10), "minecraft:blast_furnace");
    click(host, 0, 27);
    assert_eq!(host.menu_items, recipe);
    click(host, 0, 54);
    assert_eq!(host.menu_items, search);
    let window = host.window;
    mod_api::dispatch_menu_closed(host, owner, window);
    println!(
        "Slimefun guide passed search, recipe, both iron recipes and back (54/27/36/36/27/54)"
    );
}

fn check_versions(host: &mut PlayerHost, version: &str) {
    // The panel uses an owner console. Check that the guest reports the version
    // of the installed package and that a low-level source gets no inventory.
    let versions = CommandInvocation::new(
        vec!["slimefun".into(), "versions".into()],
        Vec::new(),
        DimensionKey::OVERWORLD,
        [0.0; 3],
    );
    for permission in [PermissionLevel::All, PermissionLevel::Owners] {
        let console = CommandSource::Console { permission };
        let mut ran = false;
        mod_api::dispatch_run_mod_command(host, &console, &versions, &mut ran);
        assert!(ran);
        assert_eq!(host.game.commands.feedback.len(), 1);
        let line = host.game.commands.feedback.pop().unwrap().plain();
        if permission == PermissionLevel::Owners {
            assert!(line.contains(&format!("远古工艺 {version}\n")), "{line}");
            assert!(
                line.contains("Horizon test-engine · Minecraft 26.4.1"),
                "{line}"
            );
        } else {
            assert_eq!(line, "你没有权限使用此命令。");
        }
    }
    println!("Slimefun panel version {version} matches the installed package");
}

pub(super) fn check(owner: u128, version: &str) -> FakeHost {
    let mut host = PlayerHost {
        game: FakeHost::new(),
        level: 2,
        before: vec![],
        guide_allowed: true,
        consume_allowed: Ok(true),
        paid_unlocks: vec![],
        window: 0,
        menu_items: Vec::new(),
    };
    check_versions(&mut host, version);
    let item = Identifier::parse("minecraft:enchanted_book").unwrap();
    host.game.join(owner, 21);
    let player = host.player(owner).unwrap();
    let source = CommandSource::Player {
        player,
        permission: PermissionLevel::All,
    };
    let execute = |host: &mut PlayerHost, verb: &str, args| {
        let command = CommandInvocation::new(
            vec!["sf".into(), verb.into()],
            args,
            DimensionKey::OVERWORLD,
            [0.0; 3],
        );
        let mut ran = false;
        mod_api::dispatch_run_mod_command(host, &source, &command, &mut ran);
        assert!(ran, "sf {verb}");
        assert!(host.before.is_empty());
    };
    execute(&mut host, "guide", vec![]);
    let book = host
        .game
        .players
        .get(owner)
        .unwrap()
        .main_hand()
        .expect("guide delivered");
    assert_eq!(Some(book.item()), host.game.item_key(&item));
    assert_eq!(book.count(), 1);
    assert_eq!(
        book.components()
            .unwrap()
            .as_nbt()
            .get(&"minecraft:custom_data".into())
            .unwrap()
            .get("PublicBukkitValues")
            .unwrap()
            .get("slimefun:slimefun_guide_mode"),
        Some(&Tag::String("SURVIVAL_MODE".into())),
    );
    // Older development packages use six rows for every recipe.
    if !version
        .strip_prefix("0.1.0-dev.")
        .and_then(|n| n.parse::<u32>().ok())
        .is_some_and(|n| n < 59)
    {
        let before = host.game.players.get(owner).unwrap().slots.clone();
        execute(
            &mut host,
            "search",
            vec![CommandArgument::new(
                "query".into(),
                CommandArgumentValue::String("IGNITION_CHAMBER".into()),
            )],
        );
        check_guide(&mut host, owner);
        assert_eq!(host.game.players.get(owner).unwrap().slots, before);
    }
    host.guide_allowed = false;
    let slots = host.game.players.get(owner).unwrap().slots.clone();
    execute(&mut host, "guide", vec![]);
    assert_eq!(host.game.players.get(owner).unwrap().slots, slots);
    let learn = |host: &mut PlayerHost| {
        execute(
            host,
            "research",
            vec![CommandArgument::new(
                "key".into(),
                CommandArgumentValue::String("lumps".into()),
            )],
        );
    };
    learn(&mut host);
    assert_eq!(host.level, 2);
    assert!(host.paid_unlocks.is_empty());
    assert!(
        host.game
            .players
            .get(owner)
            .unwrap()
            .persistent_data
            .is_empty()
    );
    host.level = 8;
    learn(&mut host);
    assert_eq!(host.level, 5);
    assert_eq!(host.paid_unlocks, [5]);
    let saved = &host.game.players.get(owner).unwrap().persistent_data;
    assert_eq!(
        saved
            .get(&"PlayerPersisted".into())
            .unwrap()
            .get("slimefun:lumps"),
        Some(&Tag::Byte(1))
    );
    learn(&mut host);
    assert_eq!(host.level, 5, "no double charge");
    assert_eq!(host.paid_unlocks, [5]);
    println!("Slimefun issued one permitted survival guide and charged research exactly once");
    // Historical guests do not subscribe to the pre-consumption hook.
    if version
        .strip_prefix("0.1.0-dev.")
        .and_then(|n| n.parse::<u32>().ok())
        .is_none_or(|n| n >= 68)
    {
        consumption::check(&mut host, player);
    }
    host.game
}
