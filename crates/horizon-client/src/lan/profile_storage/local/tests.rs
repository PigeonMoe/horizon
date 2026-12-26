use super::super::{Marker, set_markers};
use super::*;

fn section(name: &str) -> Identifier {
    Identifier::parse_namespaced(name).unwrap()
}

fn player() -> Tag {
    let mut player = Tag::Compound(Compound::new());
    set_markers(
        &mut player,
        ["test:bags", "other:bags"]
            .into_iter()
            .map(|name| (name.into(), Marker::for_payload(37, 1, b"base").to_tag()))
            .collect(),
    );
    player
}

fn record(count: i32) -> Tag {
    Tag::compound([("count", Tag::Int(count))])
}

#[test]
fn exact_lookup_and_partial_replacement_keep_other_keys_and_sections() {
    let mut saved = player();
    let id = section("test:bags");
    let other = section("other:bags");
    assert!(entries(Some(&saved), &id, 37, "1").unwrap().is_empty());
    let first = Compound::from([("1".into(), record(3)), ("10".into(), record(9))]);
    update(&mut saved, &id, 37, first.clone()).unwrap();
    update(&mut saved, &other, 37, first.clone()).unwrap();
    let empty = Compound::from([("1".into(), Tag::Compound(Compound::new()))]);
    update(&mut saved, &id, 37, empty.clone()).unwrap();
    assert_eq!(entries(Some(&saved), &id, 37, "1"), Ok(empty.clone()));
    let mut all = empty;
    all.insert("10".into(), record(9));
    assert_eq!(entries(Some(&saved), &id, 37, ""), Ok(all));
    assert_eq!(entries(Some(&saved), &other, 37, ""), Ok(first));
    assert!(entries(Some(&saved), &id, 37, "100").unwrap().is_empty());
}

#[test]
fn failed_batches_do_not_publish_even_the_first_record() {
    let mut saved = player();
    let id = section("test:bags");
    let valid = "Aa-._09".repeat(18) + "_0";
    update(
        &mut saved,
        &id,
        37,
        [(valid.as_str().into(), record(3))].into(),
    )
    .unwrap();
    let before = saved.clone();
    assert_eq!(entries(Some(&saved), &id, 38, ""), Err(StaleGeneration));
    assert_eq!(
        update(&mut saved, &id, 38, [("1".into(), record(7))].into()),
        Err(StaleGeneration)
    );
    for (name, value) in [
        ("", record(1)),
        ("12:3", record(1)),
        ("é", record(1)),
        (&"x".repeat(129), record(1)),
        ("2", Tag::Byte(1)),
        ("3", Tag::compound([("bad", Tag::End)])),
    ] {
        let batch = [("1".into(), record(1)), (name.into(), value)].into();
        assert_eq!(update(&mut saved, &id, 37, batch), Err(Corrupt));
    }
    assert_eq!(entries(Some(&saved), &id, 37, "bad/key"), Err(Corrupt));
    assert_eq!(saved, before);
}

#[test]
fn missing_or_damaged_records_never_reveal_the_baseline_again() {
    let mut saved = player();
    let id = section("test:bags");
    update(
        &mut saved,
        &id,
        37,
        [("1".into(), record(0)), ("2".into(), record(3))].into(),
    )
    .unwrap();
    for damage in 0..4 {
        let mut damaged = saved.clone();
        let Tag::Compound(marker) = damaged
            .get_mut(MARKERS)
            .unwrap()
            .get_mut("test:bags")
            .unwrap()
        else {
            unreachable!()
        };
        match damage {
            0 => {
                marker.remove(&ENTRIES.into());
            }
            1 => {
                marker.remove(&DIGEST.into());
            }
            2 => {
                let Tag::Compound(map) = marker.get_mut(&ENTRIES.into()).unwrap() else {
                    unreachable!()
                };
                map.remove(&"1".into());
            }
            _ => {
                let Tag::ByteArray(blob) = marker
                    .get_mut(&ENTRIES.into())
                    .unwrap()
                    .get_mut("1")
                    .unwrap()
                else {
                    unreachable!()
                };
                *blob.last_mut().unwrap() ^= 1;
            }
        }
        assert_eq!(entries(Some(&damaged), &id, 37, "1"), Err(Corrupt));
        assert_eq!(entries(Some(&damaged), &id, 37, ""), Err(Corrupt));
        let before = damaged.clone();
        assert_eq!(
            update(&mut damaged, &id, 37, [("1".into(), record(1))].into()),
            Err(Corrupt)
        );
        assert_eq!(damaged, before);
    }
}

#[test]
fn one_more_key_over_the_section_limit_is_refused_but_a_replacement_fits() {
    let mut saved = player();
    let id = section("test:bags");
    let batch = (0..MAX_ENTRIES)
        .map(|n| (n.to_string().as_str().into(), record(n as i32)))
        .collect();
    update(&mut saved, &id, 37, batch).unwrap();
    assert_eq!(
        update(&mut saved, &id, 37, [("4096".into(), record(0))].into()),
        Err(Corrupt)
    );
    update(&mut saved, &id, 37, [("0".into(), record(2))].into()).unwrap();
    let rows = entries(Some(&saved), &id, 37, "").unwrap();
    assert_eq!(rows.len(), 4096);
    assert_eq!(rows[&"0".into()], record(2));
}

#[test]
fn compressed_and_expanded_allowances_are_shared_across_sections() {
    // Two half-budget entries overshoot once their NBT envelopes are included.
    // Zeros stress the expanded bound, incompressible data the stored bound.
    for packed in [false, true] {
        let mut saved = player();
        let mut data = vec![0; if packed { 4 << 20 } else { 16 << 20 }];
        if packed {
            let mut x = 1u32;
            for chunk in data.chunks_exact_mut(4) {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                chunk.copy_from_slice(&x.to_be_bytes());
            }
        }
        let batch = Compound::from([("7".into(), Tag::compound([("data", Tag::ByteArray(data))]))]);
        let id = section("test:bags");
        let other = section("other:bags");
        update(&mut saved, &id, 37, batch.clone()).unwrap();
        update(&mut saved, &id, 37, batch.clone()).unwrap();
        assert_eq!(update(&mut saved, &other, 37, batch), Err(Corrupt));
        assert!(entries(Some(&saved), &other, 37, "").unwrap().is_empty());
    }
}
