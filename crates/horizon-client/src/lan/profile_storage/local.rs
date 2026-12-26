//! Local changes live under their immutable section's marker, so the player
//! file is the only publication point. Each value is independent zlib NBT.
//! A section digest covers the key set too: losing a key must not silently
//! expose an item which the player has already withdrawn from the baseline.

use super::{Identifier, MARKERS, MAX_PROFILE_BYTES, read_marker};
use flate2::{Compression, Decompress, FlushDecompress, Status, write::ZlibEncoder};
use horizon_core::nbt::{self, Compound, JavaString, Limits, NamedTag, Tag};
use mod_api::TransferProfileReadError::{self as Error, Corrupt, StaleGeneration};
use sha2::{Digest, Sha256};
use std::io::Write;

const ENTRIES: &str = "local_entries";
const DIGEST: &str = "local_entries_sha256";
const MAX_ENTRIES: usize = 4096;

fn valid_key(key: &str) -> bool {
    (1..=128).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// The generation probe runs on every interaction. Check the shape here
/// without traversing item data until admission, export or an actual read.
pub(super) fn fields(marker: &Tag) -> Result<Option<(&Compound, &[u8])>, Error> {
    match (marker.get(ENTRIES), marker.get(DIGEST)) {
        (None, None) => Ok(None),
        (Some(Tag::Compound(map)), Some(Tag::ByteArray(sum)))
            if (1..=MAX_ENTRIES).contains(&map.len()) && sum.len() == 32 =>
        {
            Ok(Some((map, sum)))
        }
        _ => Err(Corrupt),
    }
}

/// A single shared allowance for all sections in this player's marker set.
/// Charge the declared lengths before allocating any decompression buffers.
struct Budget {
    packed: usize,
    expanded: usize,
}

impl Budget {
    fn charge(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let (size, data) = bytes.split_first_chunk::<4>().ok_or(Corrupt)?;
        let len = u32::from_be_bytes(*size) as usize;
        if data.is_empty() || len == 0 {
            return Err(Corrupt);
        }
        self.expanded = self.expanded.checked_sub(len).ok_or(Corrupt)?;
        self.packed = self.packed.checked_sub(bytes.len()).ok_or(Corrupt)?;
        Ok(())
    }
}

fn digest(section: &str, generation: u128, entries: &Compound) -> Result<[u8; 32], Error> {
    let mut hash = Sha256::new();
    hash.update(generation.to_be_bytes());
    hash.update(section.as_bytes());
    hash.update([0]);
    for (key, value) in entries {
        let name = key.to_string().map_err(|_| Corrupt)?;
        let Tag::ByteArray(bytes) = value else {
            return Err(Corrupt);
        };
        if !valid_key(&name) {
            return Err(Corrupt);
        }
        hash.update([name.len() as u8]);
        hash.update(name.as_bytes());
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
    }
    Ok(hash.finalize().into())
}

/// Only the section being changed gets credit for records it is replacing.
fn inspect<'a>(
    saved: Option<&'a Tag>,
    id: &Identifier,
    generation: u128,
    replacing: Option<&Compound>,
) -> Result<(Option<&'a Compound>, Budget), Error> {
    read_marker(saved, id)?
        .filter(|m| m.generation == generation)
        .ok_or(StaleGeneration)?;
    let Some(Tag::Compound(markers)) = saved.and_then(|root| root.get(MARKERS)) else {
        return Err(Corrupt);
    };
    let mut budget = Budget {
        packed: MAX_PROFILE_BYTES,
        expanded: Limits::saved().max_bytes,
    };
    let mut current = None;
    let target = id.to_string();
    for (section, marker) in markers {
        let Some((map, sum)) = fields(marker)? else {
            continue;
        };
        let section = section.to_string().map_err(|_| Corrupt)?;
        let selected = section == target;
        for (key, value) in map {
            let Tag::ByteArray(bytes) = value else {
                return Err(Corrupt);
            };
            if !(selected && replacing.is_some_and(|new| new.contains_key(key))) {
                budget.charge(bytes)?;
            }
        }
        if selected {
            if digest(&section, generation, map)? != sum {
                return Err(Corrupt);
            }
            current = Some(map);
        }
    }
    Ok((current, budget))
}

pub(super) fn verify(saved: Option<&Tag>, id: &Identifier, generation: u128) -> Result<(), Error> {
    inspect(saved, id, generation, None).map(|_| ())
}

fn unpack(key: &JavaString, entry: &Tag) -> Result<Tag, Error> {
    let Tag::ByteArray(bytes) = entry else {
        return Err(Corrupt);
    };
    let (size, data) = bytes.split_first_chunk::<4>().ok_or(Corrupt)?;
    let len = u32::from_be_bytes(*size) as usize;
    let mut raw = vec![0; len + 1];
    let mut decoder = Decompress::new(true);
    let status = decoder
        .decompress(data, &mut raw, FlushDecompress::Finish)
        .map_err(|_| Corrupt)?;
    if status != Status::StreamEnd
        || decoder.total_in() != data.len() as u64
        || decoder.total_out() != len as u64
    {
        return Err(Corrupt);
    }
    let (record, used) =
        nbt::read_named_strict(&raw[..len], Limits::saved()).map_err(|_| Corrupt)?;
    if used != len || record.name != *key || !matches!(record.tag, Tag::Compound(_)) {
        return Err(Corrupt);
    }
    Ok(record.tag)
}

pub(in crate::lan) fn entries(
    saved: Option<&Tag>,
    id: &Identifier,
    generation: u128,
    key: &str,
) -> Result<Compound, Error> {
    if !key.is_empty() && !valid_key(key) {
        return Err(Corrupt);
    }
    let (map, _) = inspect(saved, id, generation, None)?;
    let mut result = Compound::new();
    if let Some(map) = map {
        if key.is_empty() {
            for (name, value) in map {
                result.insert(name.clone(), unpack(name, value)?);
            }
        } else if let Some((name, value)) = map.get_key_value(&key.into()) {
            result.insert(name.clone(), unpack(name, value)?);
        }
    }
    Ok(result)
}

fn pack(name: JavaString, tag: Tag, budget: &mut Budget) -> Result<Tag, Error> {
    if !name.to_string().is_ok_and(|s| valid_key(&s)) || !matches!(tag, Tag::Compound(_)) {
        return Err(Corrupt);
    }
    let limits = Limits {
        max_bytes: budget.expanded,
        ..Limits::saved()
    };
    let raw = nbt::write_named_strict(&NamedTag { name, tag }, limits).map_err(|_| Corrupt)?;
    let mut encoder = ZlibEncoder::new(
        (raw.len() as u32).to_be_bytes().to_vec(),
        Compression::fast(),
    );
    encoder.write_all(&raw).map_err(|_| Corrupt)?;
    let bytes = encoder.finish().map_err(|_| Corrupt)?;
    budget.charge(&bytes)?;
    Ok(Tag::ByteArray(bytes))
}

pub(in crate::lan) fn update(
    saved: &mut Tag,
    id: &Identifier,
    generation: u128,
    changes: Compound,
) -> Result<(), Error> {
    if changes.len() > MAX_ENTRIES {
        return Err(Corrupt);
    }
    let (map, mut budget) = inspect(Some(saved), id, generation, Some(&changes))?;
    if changes.is_empty() {
        return Ok(());
    }
    // Do not decompress unchanged bags or publish a partial batch on failure.
    let mut next = map.cloned().unwrap_or_default();
    for (key, value) in changes {
        let entry = pack(key.clone(), value, &mut budget)?;
        next.insert(key, entry);
        if next.len() > MAX_ENTRIES {
            return Err(Corrupt);
        }
    }
    let section = id.to_string();
    let sum = digest(&section, generation, &next)?;
    let Some(Tag::Compound(marker)) = saved.get_mut(MARKERS).and_then(|m| m.get_mut(&section))
    else {
        return Err(Corrupt);
    };
    marker.insert(ENTRIES.into(), Tag::Compound(next));
    marker.insert(DIGEST.into(), Tag::ByteArray(sum.to_vec()));
    Ok(())
}

#[cfg(test)]
mod tests;
