//! Simulate only the player services exercised by the packaged guest. The recipe,
//! permission check, inventory transaction and research logic all run in WASM.
use mod_api::{
    __private::{
        built,
        game::{BackendMutRefOf, BackendRefOf},
    },
    prelude::*,
    testing::FakeHost,
    *,
};

struct PlayerHost {
    game: FakeHost,
    level: i32,
    before: Vec<i32>,
    guide_allowed: bool,
    paid_unlocks: Vec<i32>,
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
mod_api::impl_host_areas!(PlayerHost, except(config, items, players));
mod_api::impl_server_host_areas!(PlayerHost, except(mod_state, players, services));
mod_api::impl_backend_areas!(PlayerHost, except(keys, players));
mod_api::impl_backend_mut_areas!(PlayerHost, except(items, players));
impl PlayersClientBackend for PlayerHost {}
impl PlayersClientBackendMut for PlayerHost {}

impl ConfigHost for PlayerHost {
    fn dimension(&self) -> &'static str {
        "minecraft:overworld"
    }
}

impl ServicesServerHost for PlayerHost {
    fn commands(&mut self) -> &mut dyn Commands {
        &mut self.game.commands
    }
}

impl ItemsHost for PlayerHost {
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
    fn permission_query_read(
        &self,
        node: &PermissionNode,
        owner: u128,
        _: &[PermissionContext],
    ) -> Result<PermissionRead, PermissionError> {
        assert_eq!(node.name, "slimefun.command.guide");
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

pub(super) fn check(owner: u128) -> FakeHost {
    let mut host = PlayerHost {
        game: FakeHost::new(),
        level: 2,
        before: vec![],
        guide_allowed: true,
        paid_unlocks: vec![],
    };
    let item = Identifier::parse("minecraft:enchanted_book").unwrap();
    host.game.registries.resolve_items([item.clone()]).unwrap();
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
    host.game
}
