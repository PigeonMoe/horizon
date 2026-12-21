//! Bounded Paper item serialization. This is one named gzip NBT compound,
//! not the region compression format or a packet item. Registry validation
//! and version upgrades are performed by the caller.
use horizon_core::nbt::{self, Compound, Limits, Tag};
use std::io::{Read, Write};

const MAX_SAVED_GZIP_BYTES: usize = 1024 * 1024;
const MAX_SAVED_NBT_BYTES: usize = 16 * 1024 * 1024;

/// Decode one complete saved item, preserving NBT types and the original count.
pub fn decode(bytes: &[u8]) -> Option<(i32, Compound, u32)> {
    if bytes.len() > MAX_SAVED_GZIP_BYTES {
        return None;
    }
    let mut gzip = flate2::bufread::GzDecoder::new(bytes);
    let mut raw = Vec::new();
    gzip.by_ref()
        .take((MAX_SAVED_NBT_BYTES + 1) as u64)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() > MAX_SAVED_NBT_BYTES || !gzip.get_ref().is_empty() {
        return None;
    }
    let (root, consumed) = nbt::read_named_strict(&raw, saved_nbt_limits()).ok()?;
    let Tag::Compound(mut input) = root.tag else {
        return None;
    };
    if consumed != raw.len() {
        return None;
    }
    let Tag::Int(data_version) = input.remove(&"DataVersion".into())? else {
        return None;
    };
    let count = match input
        .get(&"count".into())
        .or_else(|| input.get(&"Count".into()))
    {
        None => 1,
        Some(Tag::Byte(n)) => i32::from(*n),
        Some(Tag::Short(n)) => i32::from(*n),
        Some(Tag::Int(n)) => *n,
        _ => return None,
    };
    if !(1..=99).contains(&count) {
        return None;
    }
    if !(0..=horizon_world::datafix::CURRENT).contains(&data_version)
        || (input.contains_key(&"count".into()) && input.contains_key(&"Count".into()))
    {
        return None;
    }
    Some((data_version, input, count as u32))
}

/// Encode the current named tag. The caller supplies the validated saved item.
pub fn encode(mut item: Compound) -> Option<Vec<u8>> {
    item.insert(
        "DataVersion".into(),
        Tag::Int(horizon_core::version::DATA_VERSION),
    );
    let bytes = nbt::write_named_strict(
        &nbt::NamedTag {
            name: Default::default(),
            tag: Tag::Compound(item),
        },
        saved_nbt_limits(),
    )
    .ok()?;
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gzip.write_all(&bytes).ok()?;
    let compressed = gzip.finish().ok()?;
    (compressed.len() <= MAX_SAVED_GZIP_BYTES).then_some(compressed)
}

fn saved_nbt_limits() -> Limits {
    Limits {
        max_bytes: MAX_SAVED_NBT_BYTES,
        ..Limits::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item() -> Compound {
        let Tag::Compound(item) = nbt::parse_snbt(r#"{id:"minecraft:diamond",count:99,components:{"minecraft:custom_data":{PublicBukkitValues:{"slimefun:id":"钻石𠮷"},typed:[I;1,2,3]}}}"#).unwrap().0 else { panic!() };
        item
    }

    #[test]
    fn paper_item_roundtrip_preserves_typed_markers_and_utf16() {
        let bytes = encode(item()).unwrap();
        let (version, payload, count) = decode(&bytes).unwrap();
        assert_eq!(version, horizon_core::version::DATA_VERSION);
        assert_eq!(count, 99);
        assert_eq!(payload, item());
        let upgraded = horizon_world::datafix::upgrade_item_stack(version, payload).unwrap();
        assert_eq!(upgraded, item());
    }

    #[test]
    fn paper_item_refuses_invalid_lengths_versions_and_trailing_members() {
        let bytes = encode(item()).unwrap();
        assert!(decode(&bytes[..bytes.len() - 1]).is_none());
        assert!(decode(&[bytes.clone(), bytes].concat()).is_none());
        assert!(decode(&vec![0; MAX_SAVED_GZIP_BYTES + 1]).is_none());
        for count in [-1, 0, 100] {
            let mut bad = item();
            bad.insert("count".into(), Tag::Int(count));
            assert!(decode(&encode(bad).unwrap()).is_none());
        }
        let mut bad = item();
        bad.insert("Count".into(), Tag::Byte(1));
        assert!(decode(&encode(bad).unwrap()).is_none());
        let raw = |version: Option<i32>, trailing: bool| {
            let mut item = item();
            if let Some(version) = version {
                item.insert("DataVersion".into(), Tag::Int(version));
            }
            let mut tag = nbt::write_named_strict(
                &nbt::NamedTag {
                    name: Default::default(),
                    tag: Tag::Compound(item),
                },
                saved_nbt_limits(),
            )
            .unwrap();
            if trailing {
                tag.push(0);
            }
            let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            gzip.write_all(&tag).unwrap();
            gzip.finish().unwrap()
        };
        for version in [None, Some(-1), Some(horizon_world::datafix::CURRENT + 1)] {
            assert!(decode(&raw(version, false)).is_none());
        }
        assert!(decode(&raw(Some(horizon_world::datafix::CURRENT), true)).is_none());
        let (version, old, count) = decode(&raw(Some(5015), false)).unwrap();
        assert_eq!((version, count), (5015, 99));
        let upgraded = horizon_world::datafix::upgrade_item_stack(version, old).unwrap();
        assert_eq!(upgraded.get(&"count".into()), Some(&Tag::Int(99)));
        assert_eq!(
            upgraded.get(&"components".into()),
            item().get(&"components".into())
        );
    }
}
