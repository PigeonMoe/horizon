//! The older PigeonMoe UUID sources (50888ff47, save/world_uuid.rs).
//! Read only: disagreement must never be resolved by overwriting either file.
use flate2::bufread::GzDecoder;
use horizon_core::nbt::{self, Limits, Tag};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

pub(super) const PAPER_METADATA: &str = "data/paper/metadata.dat";
pub(super) const HORIZON_UUID: &str = "data/horizon/world_uuid.dat";
pub(super) const PAPER_LIMIT: usize = 1024 * 1024;

pub(super) fn read_consistent(
    folder: &Path,
    overworld_root: Option<&Path>,
    current: Option<u128>,
) -> io::Result<Option<u128>> {
    let mut identity = current.map(|id| ("dimension uid.dat", id));
    let mut accept = |source: &'static str, id: Option<u128>| -> io::Result<()> {
        if let Some(id) = id {
            if let Some((previous, other)) = identity
                && other != id
            {
                return Err(invalid(format!(
                    "conflicting world UUIDs in {previous} and {source}"
                )));
            }
            identity = Some((source, id));
        }
        Ok(())
    };
    accept(PAPER_METADATA, read_paper(&folder.join(PAPER_METADATA))?)?;
    if let Some(root) = overworld_root {
        accept(
            "world root uid.dat",
            read_binary(&root.join(super::UID_FILE))?,
        )?;
    }
    accept(HORIZON_UUID, read_binary(&folder.join(HORIZON_UUID))?)?;
    Ok(identity.map(|(_, uid)| uid))
}

fn read_paper(path: &Path) -> io::Result<Option<u128>> {
    let Some(mut bytes) = read_optional(path, PAPER_LIMIT)? else {
        return Ok(None);
    };
    if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut decoder = GzDecoder::new(bytes.as_slice());
        let decoded = read_bounded(&mut decoder, PAPER_LIMIT)?;
        if !decoder.into_inner().is_empty() {
            return Err(invalid("extra bytes in compressed Paper metadata.dat"));
        }
        bytes = decoded;
    }
    let (root, consumed) = nbt::read_named(
        &bytes,
        Limits {
            max_bytes: PAPER_LIMIT,
            max_nodes: 4096,
            max_depth: 32,
        },
    )
    .map_err(|why| invalid(format!("invalid Paper metadata.dat: {why}")))?;
    if consumed != bytes.len() || !matches!(root.tag, Tag::Compound(_)) {
        return Err(invalid("invalid Paper metadata.dat root or trailing bytes"));
    }
    let Some(data) = root.tag.get("data") else {
        return Ok(None);
    };
    if !matches!(data, Tag::Compound(_)) {
        return Err(invalid("Paper metadata.dat data is not a compound"));
    }
    let Some(uuid) = data.get("uuid") else {
        return Ok(None);
    };
    let Tag::IntArray(words) = uuid else {
        return Err(invalid("Paper data.uuid is not an NBT int array"));
    };
    if words.len() != 4 {
        return Err(invalid("Paper data.uuid must contain four ints"));
    }
    Ok(Some(words.iter().fold(0u128, |bits, word| {
        (bits << 32) | u128::from(*word as u32)
    })))
}

pub(super) fn read_binary(path: &Path) -> io::Result<Option<u128>> {
    let Some(bytes) = read_optional(path, 16)? else {
        return Ok(None);
    };
    let raw = bytes
        .as_slice()
        .try_into()
        .map_err(|_| invalid(format!("{} must contain 16 bytes", path.display())))?;
    Ok(Some(u128::from_be_bytes(raw)))
}

fn read_optional(path: &Path, limit: usize) -> io::Result<Option<Vec<u8>>> {
    match File::open(path) {
        Ok(file) => read_bounded(file, limit).map(Some),
        Err(why) if why.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(why) => Err(why),
    }
}

fn read_bounded(source: impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    source.take((limit + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(invalid("world UUID data exceeds its size limit"));
    }
    Ok(bytes)
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
