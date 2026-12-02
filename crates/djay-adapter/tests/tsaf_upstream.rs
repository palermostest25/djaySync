//! TSAF codec against real djay Pro 5 BLOBs published by MIT-licensed
//! upstream projects (see fixtures/upstream-djay5/tsaf_blobs.json provenance).

use djaysync_djay_adapter::model::*;
use djaysync_djay_adapter::tsaf::{self, Value};
use proptest::prelude::*;

fn blobs() -> Vec<(String, Vec<u8>)> {
    let raw = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/upstream-djay5/tsaf_blobs.json"
    ))
    .unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    v["blobs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| {
            (
                b["collection"].as_str().unwrap().to_string(),
                hex::decode(b["hex"].as_str().unwrap()).unwrap(),
            )
        })
        .collect()
}

#[test]
fn every_upstream_blob_decodes_strictly_and_round_trips_byte_exact() {
    let all = blobs();
    assert_eq!(all.len(), 14);
    for (coll, b) in &all {
        let doc = tsaf::decode_canonical(b).unwrap_or_else(|e| panic!("{coll}: {e}"));
        assert!(doc.root.as_object().is_some(), "{coll}: root is an object");
    }
}

#[test]
fn playlist_and_item_shapes_match_upstream_observations() {
    let all = blobs();
    let (_, pl) = all.iter().find(|(c, _)| c == COLL_PLAYLISTS).unwrap();
    let doc = tsaf::decode(pl).unwrap();
    let rec = PlaylistRecord::from_object(doc.root.as_object().unwrap().clone()).unwrap();
    assert_eq!(
        rec.field_names(),
        vec!["uuid", "name", "parentUUID", "type", "itemUUIDs"]
    );
    assert_eq!(rec.name().unwrap().trim_end(), "must play evi");
    assert_eq!(rec.item_uuids().len(), 31);
    assert!(matches!(rec.type_token(), Some(Value::Marker2E)));
    assert_eq!(doc.object_count, 2);
    assert_eq!(doc.string_count, 40);

    let (_, it) = all.iter().find(|(c, _)| c == COLL_PLAYLIST_ITEMS).unwrap();
    let doc = tsaf::decode(it).unwrap();
    let rec = PlaylistItemRecord::from_object(doc.root.as_object().unwrap().clone()).unwrap();
    assert_eq!(
        rec.playlist_uuid(),
        Some("4B8AD437-8682-4957-AADC-330945E84544")
    );
    assert_eq!(rec.media_item_uuid().unwrap().len(), 32);
}

#[test]
fn locations_resolve_titles_and_source_uris() {
    let mut saw_file = false;
    let mut saw_provider = false;
    for (coll, b) in blobs() {
        if coll != "mediaItemLocations" {
            continue;
        }
        let doc = tsaf::decode(&b).unwrap();
        let loc = LocationRecord::from_object(doc.root.as_object().unwrap()).unwrap();
        assert_eq!(loc.title_ids.len(), 1);
        assert!(!loc.title_ids[0].title.is_empty());
        // The nested title ID's uuid is a back-reference to the location uuid.
        assert_eq!(loc.title_ids[0].uuid.as_deref(), Some(loc.uuid.as_str()));
        if loc.local_path().is_some() {
            saw_file = true;
        }
        if let Some((p, id)) = loc.provider_ref() {
            assert!(!p.is_empty() && !id.is_empty());
            saw_provider = true;
        }
    }
    assert!(saw_file && saw_provider);
}

#[test]
fn renaming_preserves_unknown_fields_and_order() {
    let all = blobs();
    let (_, pl) = all.iter().find(|(c, _)| c == COLL_PLAYLISTS).unwrap();
    let doc = tsaf::decode(pl).unwrap();
    let mut rec = PlaylistRecord::from_object(doc.root.as_object().unwrap().clone()).unwrap();
    let before_items = rec.item_uuids();
    rec.set_name("A much longer playlist name than the 39-character template — ünïcødé")
        .unwrap();
    let out = tsaf::encode(&Value::Object(rec.object.clone())).unwrap();
    let again = tsaf::decode_canonical(&out).unwrap();
    let rec2 = PlaylistRecord::from_object(again.root.as_object().unwrap().clone()).unwrap();
    assert_eq!(rec2.field_names(), rec.field_names());
    assert_eq!(rec2.item_uuids(), before_items);
    assert!(rec2.name().unwrap().starts_with("A much longer"));
    // No silent truncation, no padding hacks.
    assert!(out.len() != pl.len());
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 2000, .. ProptestConfig::default() })]

    /// Fuzz smoke: arbitrary bytes never panic.
    #[test]
    fn decode_never_panics(bytes in prop::collection::vec(any::<u8>(), 0..512)) {
        let mut b = b"TSAF\x03\x00\x03\x00".to_vec();
        b.extend_from_slice(&bytes);
        let _ = tsaf::decode(&b);
        let _ = tsaf::decode(&bytes);
    }

    /// Mutating real BLOBs never panics; anything accepted re-encodes to a
    /// document that decodes to the same tree.
    #[test]
    fn mutated_real_blobs(idx in 0usize..14, pos in any::<prop::sample::Index>(), byte in any::<u8>(), truncate in any::<bool>()) {
        let all = blobs();
        let mut b = all[idx].1.clone();
        let p = pos.index(b.len());
        if truncate { b.truncate(p) } else { b[p] = byte }
        if let Ok(doc) = tsaf::decode(&b) {
            if let Ok(out) = tsaf::encode(&doc.root) {
                let again = tsaf::decode(&out).unwrap();
                prop_assert_eq!(again.root, doc.root);
            }
        }
    }

    /// Generated value trees round-trip through encode/decode.
    #[test]
    fn generated_trees_round_trip(names in prop::collection::vec("[a-zA-Z0-9 éü🎧]{0,12}", 1..30), f in any::<f32>(), d in any::<f64>(), n in any::<u8>()) {
        let mut o = djaysync_djay_adapter::tsaf::Object::new("ADCTest");
        for (i, s) in names.iter().enumerate() {
            o.fields.push((format!("k{}", i % 7), Value::Str(s.clone())));
        }
        o.fields.push(("f".into(), Value::F32(f.to_bits())));
        o.fields.push(("d".into(), Value::F64(d.to_bits())));
        o.fields.push(("u".into(), Value::U8(n)));
        o.fields.push(("arr".into(), Value::Array(tsaf::ArrayKind::B, names.iter().map(|s| Value::Str(s.clone())).collect())));
        let v = Value::Object(o);
        let b = tsaf::encode(&v).unwrap();
        let doc = tsaf::decode_canonical(&b).unwrap();
        prop_assert_eq!(doc.root, v);
    }
}
