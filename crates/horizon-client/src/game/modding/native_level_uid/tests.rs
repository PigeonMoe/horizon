use super::*;
use flate2::{Compression, write::GzEncoder};
use horizon_core::nbt::{self, Limits, Tag};
use legacy::{HORIZON_UUID, PAPER_LIMIT, PAPER_METADATA};

const OVERWORLD: &str = "minecraft:overworld";
const NETHER: &str = "minecraft:the_nether";
const ID: u128 = 0xfedc_ba98_8012_4567_badc_0000_ffff_0000;

fn install(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn paper_metadata(uuid: Tag) -> Vec<u8> {
    nbt::write_named(
        &nbt::NamedTag {
            name: "".into(),
            tag: Tag::compound([("data", Tag::compound([("uuid", uuid)]))]),
        },
        Limits::default(),
    )
    .unwrap()
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

#[test]
fn the_uid_is_made_once_and_kept() {
    let root = tempfile::tempdir().unwrap();
    let world = root.path();
    let folder = world.join("dimensions/minecraft/overworld");
    let first = read_or_make_uid(world, OVERWORLD).unwrap();
    assert_eq!(read_or_make_uid(world, OVERWORLD).unwrap(), first);
    assert_eq!(
        fs::read(folder.join(UID_FILE)).unwrap(),
        first.to_be_bytes()
    );
    assert_ne!(
        first,
        read_or_make_uid(world, NETHER).unwrap(),
        "two levels, two ids"
    );
    assert_eq!(
        fs::read_dir(&folder).unwrap().count(),
        1,
        "no temporary file stays"
    );
    fs::write(folder.join(UID_FILE), b"short").unwrap();
    assert!(read_or_make_uid(world, OVERWORLD).is_err());
    assert_eq!(fs::read(folder.join(UID_FILE)).unwrap(), b"short");
}

#[test]
fn only_the_overworld_inherits_the_root_uuid() {
    let root = tempfile::tempdir().unwrap();
    let world = root.path();
    let nether = world.join("dimensions/minecraft/the_nether");
    let old = nether.join(HORIZON_UUID);
    install(&old, &ID.to_be_bytes());
    install(&world.join(UID_FILE), &42u128.to_be_bytes());
    assert_eq!(read_or_make_uid(world, OVERWORLD).unwrap(), 42);
    assert_eq!(read_or_make_uid(world, NETHER).unwrap(), ID);
    assert_eq!(fs::read(nether.join(UID_FILE)).unwrap(), ID.to_be_bytes());
    assert_eq!(fs::read(&old).unwrap(), ID.to_be_bytes());
    fs::remove_file(old).unwrap();
    assert_eq!(read_or_make_uid(world, NETHER).unwrap(), ID);
}

#[test]
fn plain_and_compressed_paper_metadata_preserve_all_uuid_bits() {
    let raw = paper_metadata(Tag::IntArray(vec![
        0xfedcba98u32 as i32,
        0x80124567u32 as i32,
        0xbadc0000u32 as i32,
        0xffff0000u32 as i32,
    ]));
    for bytes in [gzip(&raw), raw] {
        let root = tempfile::tempdir().unwrap();
        let world = root.path();
        let folder = world.join("dimensions/minecraft/overworld");
        let path = folder.join(PAPER_METADATA);
        install(&path, &bytes);
        assert_eq!(read_or_make_uid(world, OVERWORLD).unwrap(), ID);
        assert_eq!(fs::read(folder.join(UID_FILE)).unwrap(), ID.to_be_bytes());
        assert_eq!(fs::read(path).unwrap(), bytes);
        install(&folder.join(HORIZON_UUID), &ID.to_be_bytes());
        assert_eq!(read_or_make_uid(world, OVERWORLD).unwrap(), ID);
    }
}

#[test]
fn conflicting_ids_never_create_or_replace_a_dimension_uid() {
    let root = tempfile::tempdir().unwrap();
    let world = root.path();
    let folder = world.join("dimensions/minecraft/overworld");
    let current = folder.join(UID_FILE);
    let old = folder.join(HORIZON_UUID);
    install(&old, &ID.to_be_bytes());
    install(&world.join(UID_FILE), &11u128.to_be_bytes());
    let conflict = read_or_make_uid(world, OVERWORLD).unwrap_err();
    assert_eq!(conflict.kind(), io::ErrorKind::InvalidData);
    assert!(conflict.to_string().contains("world root uid.dat"));
    assert!(conflict.to_string().contains(HORIZON_UUID));
    assert!(!current.exists());
    fs::remove_file(world.join(UID_FILE)).unwrap();
    install(&current, &22u128.to_be_bytes());
    assert!(read_or_make_uid(world, OVERWORLD).is_err());
    assert_eq!(fs::read(&current).unwrap(), 22u128.to_be_bytes());
    assert_eq!(fs::read(&old).unwrap(), ID.to_be_bytes());
    fs::remove_file(old).unwrap();
    let paper = folder.join(PAPER_METADATA);
    let metadata = paper_metadata(Tag::IntArray(vec![0, 0, 0, 33]));
    install(&paper, &metadata);
    let conflict = read_or_make_uid(world, OVERWORLD).unwrap_err();
    assert!(conflict.to_string().contains(PAPER_METADATA));
    assert_eq!(fs::read(current).unwrap(), 22u128.to_be_bytes());
    assert_eq!(fs::read(paper).unwrap(), metadata);
}

#[test]
fn malformed_or_oversized_sources_do_not_trigger_a_new_identity() {
    let root = tempfile::tempdir().unwrap();
    let world = root.path();
    let folder = world.join("dimensions/minecraft/overworld");
    let paper = folder.join(PAPER_METADATA);
    let mut trailing = paper_metadata(Tag::IntArray(vec![0; 4]));
    trailing.push(1);
    for bytes in [
        paper_metadata(Tag::IntArray(vec![0; 3])),
        paper_metadata(Tag::Int(42)),
        trailing,
        vec![0; PAPER_LIMIT + 1],
        gzip(&vec![0; PAPER_LIMIT + 1]),
    ] {
        install(&paper, &bytes);
        assert!(read_or_make_uid(world, OVERWORLD).is_err());
        assert!(!folder.join(UID_FILE).exists());
        assert_eq!(fs::read(&paper).unwrap(), bytes);
    }
    fs::remove_file(paper).unwrap();
    for size in [15, 17] {
        install(&folder.join(HORIZON_UUID), &vec![1; size]);
        assert!(read_or_make_uid(world, OVERWORLD).is_err());
        assert!(!folder.join(UID_FILE).exists());
    }
}

#[test]
fn a_concurrent_writer_wins_without_overwrite() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path();
    install(&folder.join(UID_FILE), &ID.to_be_bytes());
    assert_eq!(publish(folder, None).unwrap(), ID);
    assert!(publish(folder, Some(42)).is_err());
    assert_eq!(fs::read(folder.join(UID_FILE)).unwrap(), ID.to_be_bytes());
    assert_eq!(fs::read_dir(folder).unwrap().count(), 1);
}
