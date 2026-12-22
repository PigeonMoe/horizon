use crate::game::Game;
use crate::game::native_entity_refs::tests::{run_on_guest_stack, with_game};
use horizon_mod_runtime::attachments::server::ServerAttachments;
use mod_api::wire::Writer;
use mod_api::{
    Attachments, BlockDropsEvent, BlockPos, Compound, Flow, Hooks, LevelHost, ModEntry, Tag,
};
use std::fmt::Write as _;

const NATIVE: &str = "saved_drop_native";
const WASM: &str = "saved_drop_wasm";
const MACHINE: &str = "machine";
const MARKER: &str = "stored-energy";
const ORIGINAL_ENERGY: i32 = 29;

fn value() -> Compound {
    Compound::from([(MARKER.into(), Tag::Int(ORIGINAL_ENERGY))])
}

fn saved(owner: &str, name: &str, value: Compound) -> Compound {
    let attachment = Compound::from([("value".into(), Tag::Compound(value))]);
    let namespace = Compound::from([(name.into(), Tag::Compound(attachment))]);
    Compound::from([(owner.into(), Tag::Compound(namespace))])
}

fn dropped_experience(game: &mut Game<'_>) -> u32 {
    let state = game
        .pack
        .assets
        .registry
        .default_state("minecraft:dirt")
        .unwrap();
    game.with_level(|_, level, _| {
        level
            .block_dropped(
                BlockPos::new(1, 64, 2),
                state,
                None,
                None,
                Vec::new(),
                Some(1),
            )
            .experience
    })
}

struct NativeReader(Option<Compound>);

#[mod_api::__subscriptions]
impl Hooks for NativeReader {
    fn block_drops(&self, level: &dyn LevelHost, event: &mut BlockDropsEvent<'_>) -> Flow {
        let stored = level.server_saved_attachment(NATIVE, MACHINE);
        assert_eq!(stored, self.0);
        assert_eq!(level.server_saved_attachment(NATIVE, "level-only"), None);
        assert_eq!(level.server_saved_attachment(NATIVE, "Bad Name"), None);
        assert_eq!(level.server_saved_attachment(WASM, MACHINE), None);
        if let Some(mut stored) = stored {
            stored.insert(MARKER.into(), Tag::Int(0));
            assert_eq!(level.server_saved_attachment(NATIVE, MACHINE), self.0);
        }
        event.experience = 17;
        Flow::Continue
    }
}

#[test]
#[ignore = "daily"]
fn server_saved_attachment_native_block_drops_uses_the_authoritative_saved_holder() {
    with_game(|game| {
        game.world_root = game.save.root.clone();
        game.world.attachments = Attachments::from_nbt(saved(NATIVE, "level-only", value()));
        let mut raw = saved(NATIVE, MACHINE, value());
        raw.extend(saved(WASM, MACHINE, value()));
        let mut invalid = saved(NATIVE, "Bad Name", value());
        let Tag::Compound(bad_name_namespace) = invalid.remove(&NATIVE.into()).unwrap() else {
            unreachable!()
        };
        let Some(Tag::Compound(native)) = raw.get_mut(&NATIVE.into()) else {
            unreachable!()
        };
        native.extend(bad_name_namespace);
        game.level.server_attachments = ServerAttachments::read(Some(&Tag::Compound(raw.clone())));
        game.level.write_without_player(&game.world_root).unwrap();
        game.level = horizon_client::save::Level::read(&game.world_root).unwrap();
        assert_eq!(
            game.level.server_attachments.saved(),
            Some(Tag::Compound(raw.clone()))
        );

        mod_platform::testing::with_mods(
            vec![ModEntry::new(NATIVE, Box::new(NativeReader(Some(value()))))].into(),
            || {
                assert_eq!(dropped_experience(game), 17);
                assert_eq!(
                    game.level.server_attachments.saved(),
                    Some(Tag::Compound(raw.clone()))
                );
                game.level.server_attachments.contents().unwrap();
                assert_eq!(dropped_experience(game), 17);
            },
        );
        mod_platform::testing::with_mods(
            vec![ModEntry::new(NATIVE, Box::new(NativeReader(None)))].into(),
            || {
                let root = std::mem::take(&mut game.world_root);
                assert_eq!(
                    dropped_experience(game),
                    17,
                    "a server without an open save has no holder"
                );
                game.world_root = root;
                game.level.server_attachments = ServerAttachments::default();
                assert_eq!(dropped_experience(game), 17);
                assert_eq!(game.level.server_attachments.saved(), None);
            },
        );
    });
}

fn wat_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("\\{byte:02x}")).collect()
}

/// A real Wasm package reads its own NBT through the hook's LevelHost import.
/// Update the drop experience only after the three host replies match.
fn wasm_reader() -> ModEntry {
    let calls = [("LevelHost", "server_saved_attachment")];
    let operation = horizon_mod_wasm::fixture::import_id(calls[0].0, calls[0].1).unwrap();
    let subscribed = horizon_mod_wasm::fixture_export_id("Hooks", "subscribed").unwrap();
    let hook = horizon_mod_wasm::fixture_export_id("Hooks", "block_drops").unwrap();
    let mut subscriptions = Writer::new();
    subscriptions.put(&vec![("block_drops".to_owned(), 0i32, false)]);
    let subscriptions = subscriptions.into_bytes();
    // The generated reply writes the Flow, echoes the drop identity, then writes
    // experience, cancellation and drops. Copy the actual identity from the input.
    let mut flow = Writer::new();
    flow.put(&Flow::Continue);
    let flow = flow.into_bytes();
    let mut input_tail = Writer::new();
    input_tail.put(&Option::<mod_api::ItemStack>::None);
    input_tail.put(&Vec::<mod_api::ItemDrop>::new());
    input_tail.put(&1u32);
    input_tail.put(&false);
    let mut output_tail = Writer::new();
    output_tail.put(&23u32);
    output_tail.put(&false);
    output_tail.put(&Vec::<mod_api::ItemDrop>::new());
    let output_tail = output_tail.into_bytes();

    let mut data = String::new();
    let mut checks = String::new();
    for (index, (namespace, name, expected)) in [
        (WASM, MACHINE, Some(value())),
        (WASM, "missing", None),
        (NATIVE, MACHINE, None),
    ]
    .into_iter()
    .enumerate()
    {
        let address = 4096 + 256 * index;
        let mut request = Writer::new();
        request.put(namespace);
        request.put(name);
        let request = request.into_bytes();
        let mut reply = Writer::new();
        reply.put(&expected);
        let reply = reply.into_bytes();
        writeln!(
            data,
            "(data (i32.const {address}) \"{}\")",
            wat_bytes(&request)
        )
        .unwrap();
        writeln!(
            checks,
            r#"
            i32.const {operation} i32.const {address} i32.const {request_len}
            i32.const 8192 i32.const 256 call $host
            i32.const {reply_len} i32.ne if unreachable end
            "#,
            request_len = request.len(),
            reply_len = reply.len()
        )
        .unwrap();
        for (offset, byte) in reply.into_iter().enumerate() {
            writeln!(
                checks,
                "i32.const {} i32.load8_u i32.const {byte} i32.ne if unreachable end",
                8192 + offset
            )
            .unwrap();
        }
    }
    let std = wat::parse_str(
        r#"(module
        (@custom "dylink.0" "\01\04\00\00\00\00") (import "env" "memory" (memory 1)))"#,
    )
    .unwrap();
    let wat = format!(
        r#"(module
        (@custom "dylink.0" "\01\04\00\00\00\00")
        (import "env" "memory" (memory 1))
        (import "env" "__indirect_function_table" (table 1 funcref))
        (import "horizon" "host" (func $host (param i32 i32 i32 i32 i32) (result i32)))
        (data (i32.const 2048) "{subscriptions}")
        (data (i32.const 3072) "{flow}")
        (data (i32.const 7168) "{output_tail}")
        {data}
        (global $input_len (mut i32) (i32.const 0))
        (func (export "horizon_layout") (result i64) i64.const {layout})
        (func (export "horizon_in") (param i32) (result i32)
            local.get 0 global.set $input_len i32.const 512)
        (func (export "horizon_hook") (param i32) (result i64) (local $identity_len i32)
            local.get 0 i32.const {subscribed} i32.eq if (result i64)
                i64.const {subscription_reply}
            else local.get 0 i32.const {hook} i32.eq if (result i64)
                {checks}
                global.get $input_len i32.const {input_tail_len} i32.sub local.set $identity_len
                i32.const {identity_address} i32.const 512 local.get $identity_len memory.copy
                i32.const {identity_address} local.get $identity_len i32.add
                i32.const 7168 i32.const {output_tail_len} memory.copy
                local.get $identity_len i32.const {output_fixed_len} i32.add i64.extend_i32_u
                i64.const {hook_pointer} i64.or
            else i64.const 0 end end))"#,
        subscriptions = wat_bytes(&subscriptions),
        subscription_reply = (2048_u64 << 32) | subscriptions.len() as u64,
        flow = wat_bytes(&flow),
        output_tail = wat_bytes(&output_tail),
        input_tail_len = input_tail.into_bytes().len(),
        identity_address = 3072 + flow.len(),
        output_tail_len = output_tail.len(),
        output_fixed_len = flow.len() + output_tail.len(),
        hook_pointer = 3072_u64 << 32,
        layout = *mod_api::wire::LAYOUT,
    );
    let module = wat::parse_str(horizon_mod_wasm::fixture::by_name(&wat, &calls)).unwrap();
    let manifest = horizon_mod_package::manifest::Manifest::parse(&format!(
        "id = '{WASM}'\nname = 'Saved attachment fixture'\nversion = '1.0.0'\napi = '0.2'\nside = 'server'\ncapabilities = ['registries']\n\
         [wasm]\nsha512 = '{}'\ntoolchain = 'test'\nbuilt_with = 'test'\n", "a".repeat(128),
    )).unwrap();
    let mut loaded = horizon_mod_wasm::load(
        &std,
        vec![horizon_mod_wasm::WasmPackage { manifest, module }],
    );
    assert!(loaded.refused.is_empty(), "{:?}", loaded.refused);
    loaded.initialize(&[]).unwrap();
    assert_eq!(loaded.mods.len(), 1);
    loaded.mods.remove(0)
}

#[test]
#[ignore = "daily"]
fn server_saved_attachment_wasm_block_drops_reads_the_same_holder_through_dispatch() {
    run_on_guest_stack(|| {
        mod_platform::testing::with_mods(vec![wasm_reader()].into(), || {
            with_game(|game| {
                game.world_root = game.save.root.clone();
                let mut raw = saved(WASM, MACHINE, value());
                raw.extend(saved(NATIVE, MACHINE, value()));
                game.level.server_attachments =
                    ServerAttachments::read(Some(&Tag::Compound(raw.clone())));
                assert_eq!(dropped_experience(game), 23);
                assert_eq!(
                    game.level.server_attachments.saved(),
                    Some(Tag::Compound(raw.clone()))
                );
            });
        });
    });
}
