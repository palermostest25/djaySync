//! Property tests for the sequencing model: diff correctness, idempotency,
//! remove-wins, and multi-client convergence under arbitrary interleavings.

use djaysync_core::ops::simulate;
use djaysync_core::*;
use proptest::prelude::*;
use std::collections::HashMap;

fn track(n: u32) -> TrackDescriptor {
    TrackDescriptor {
        track_id: TrackId::from_uuid(uuid::Uuid::from_u128(0xabc0_0000 + n as u128)),
        title: format!("Track {n}"),
        artist: "Synthetic".into(),
        album: None,
        duration_ms: Some(1000 + n as u64),
        sha256: None,
        size_bytes: None,
        isrc: None,
        provider: None,
        file_ext: None,
        asset_id: None,
    }
}

fn eid(n: u128) -> EntryId {
    EntryId::from_uuid(uuid::Uuid::from_u128(n))
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, .. ProptestConfig::default() })]

    /// diff_order always produces ops that transform base into target.
    #[test]
    fn diff_reaches_target(base_len in 0usize..14, perm_seed in any::<u64>(), removes in prop::collection::vec(any::<bool>(), 14), adds in 0usize..5) {
        let base: Vec<EntryId> = (0..base_len as u128).map(eid).collect();
        let mut target: Vec<EntryId> = base.iter().zip(removes.iter()).filter(|(_, r)| !**r).map(|(e, _)| *e).collect();
        let mut new_tracks = HashMap::new();
        for a in 0..adds {
            let e = eid(1000 + a as u128);
            new_tracks.insert(e, track(a as u32));
            target.push(e);
        }
        // deterministic shuffle
        let mut s = perm_seed;
        for i in (1..target.len()).rev() {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let j = (s >> 33) as usize % (i + 1);
            target.swap(i, j);
        }
        let ops = diff_order(&base, &target, &new_tracks).unwrap();
        prop_assert_eq!(simulate(&base, &ops), target.clone());
        // Also through the real sequencer.
        let mut st = PlaylistState::new(PlaylistId::new(), "p");
        let actor = AccountId::new();
        let mut rev = 0;
        for (i, e) in base.iter().enumerate() {
            rev += 1;
            st.apply(&OpKind::EntryAdd { entry_id: *e, track: track(500 + i as u32), position: Position::END }, actor, rev).unwrap();
        }
        for op in &ops {
            rev += 1;
            st.apply(op, actor, rev).unwrap();
        }
        prop_assert_eq!(st.entry_ids(), target);
        st.check_invariants().unwrap();
    }

    /// Two clients edit offline from the same snapshot; their ops are
    /// interleaved by the server in an arbitrary order. Every add survives
    /// unless its own author removed it, removed entries never resurrect,
    /// and resubmitting ops (retries) changes nothing.
    #[test]
    fn concurrent_edits_converge(seed in any::<u64>(), n_base in 0usize..8, a_actions in prop::collection::vec(0u8..4, 0..8), b_actions in prop::collection::vec(0u8..4, 0..8), interleave in prop::collection::vec(any::<bool>(), 16)) {
        let actor_a = AccountId::new();
        let actor_b = AccountId::new();
        let mut server = PlaylistState::new(PlaylistId::new(), "shared");
        let mut rev = 0;
        for i in 0..n_base {
            rev += 1;
            server.apply(&OpKind::EntryAdd { entry_id: eid(i as u128), track: track(i as u32), position: Position::END }, actor_a, rev).unwrap();
        }
        let snapshot = server.clone();
        let mut counter = 10_000u128 + (seed as u128 % 1000) * 100;
        let mut gen_ops = |actions: &[u8], who: u128| {
            let base = snapshot.entry_ids();
            let mut local = base.clone();
            let mut tracks = HashMap::new();
            for (k, a) in actions.iter().enumerate() {
                match a {
                    0 | 1 => {
                        counter += 1;
                        let e = eid(counter + who * 1_000_000);
                        tracks.insert(e, track(900 + k as u32 + who as u32 * 50));
                        let at = if local.is_empty() { 0 } else { (seed as usize + k) % (local.len() + 1) };
                        local.insert(at, e);
                    }
                    2 if !local.is_empty() => { let at = (seed as usize + k * 7) % local.len(); local.remove(at); }
                    3 if local.len() > 1 => {
                        let from = (seed as usize + k) % local.len();
                        let e = local.remove(from);
                        let to = (seed as usize / 3 + k) % (local.len() + 1);
                        local.insert(to, e);
                    }
                    _ => {}
                }
            }
            let ops = diff_order(&base, &local, &tracks).unwrap();
            (ops, local)
        };
        let (ops_a, local_a) = gen_ops(&a_actions, 1);
        let (ops_b, local_b) = gen_ops(&b_actions, 2);

        // Interleave preserving each client's internal order.
        let (mut ia, mut ib) = (0, 0);
        let mut k = 0;
        let mut applied = Vec::new();
        while ia < ops_a.len() || ib < ops_b.len() {
            let take_a = ib >= ops_b.len() || (ia < ops_a.len() && interleave[k % interleave.len()]);
            k += 1;
            let (op, actor) = if take_a { ia += 1; (&ops_a[ia - 1], actor_a) } else { ib += 1; (&ops_b[ib - 1], actor_b) };
            rev += 1;
            // Remove of an entry the other side already removed is a no-op, never an error.
            server.apply(op, actor, rev).unwrap();
            applied.push(op.clone());
        }
        server.check_invariants().unwrap();
        let final_ids = server.entry_ids();

        // Adds by A that A kept, and adds by B that B kept, are all present.
        for (local, ops) in [(&local_a, &ops_a), (&local_b, &ops_b)] {
            for op in ops.iter() {
                if let OpKind::EntryAdd { entry_id, .. } = op {
                    prop_assert!(local.contains(entry_id));
                    prop_assert!(final_ids.contains(entry_id), "concurrent add lost");
                }
            }
        }
        // Anything removed by either side stays removed.
        for e in snapshot.entry_ids() {
            if !local_a.contains(&e) || !local_b.contains(&e) {
                prop_assert!(!final_ids.contains(&e), "removed entry resurrected");
            }
        }
        // Replaying adds/removes (entry-level idempotency) is a no-op. Move
        // retries are deduplicated by operation ID in the sequencer instead.
        let before = server.clone();
        for op in applied.iter().filter(|o| !matches!(o, OpKind::EntryMove { .. })) {
            rev += 1;
            let _ = server.apply(op, actor_a, rev);
        }
        prop_assert_eq!(server.entry_ids(), before.entry_ids());

        // A second device replaying the same accepted log reaches identical state.
        let mut replica = snapshot.clone();
        let mut r2 = snapshot.revision;
        for op in &applied {
            r2 += 1;
            replica.apply(op, actor_b, r2).unwrap();
        }
        prop_assert_eq!(replica.entry_ids(), before.entry_ids());
    }
}

#[test]
fn same_anchor_inserts_are_deterministic() {
    let actor = AccountId::new();
    let mut st = PlaylistState::new(PlaylistId::new(), "x");
    st.apply(
        &OpKind::EntryAdd {
            entry_id: eid(1),
            track: track(1),
            position: Position::END,
        },
        actor,
        1,
    )
    .unwrap();
    st.apply(
        &OpKind::EntryAdd {
            entry_id: eid(2),
            track: track(2),
            position: Position::END,
        },
        actor,
        2,
    )
    .unwrap();
    // Both clients insert after entry 1 concurrently.
    st.apply(
        &OpKind::EntryAdd {
            entry_id: eid(10),
            track: track(10),
            position: Position::after(eid(1)),
        },
        actor,
        3,
    )
    .unwrap();
    st.apply(
        &OpKind::EntryAdd {
            entry_id: eid(11),
            track: track(11),
            position: Position::after(eid(1)),
        },
        actor,
        4,
    )
    .unwrap();
    assert_eq!(st.entry_ids(), vec![eid(1), eid(11), eid(10), eid(2)]);
}

#[test]
fn remove_wins_over_move_and_readd_needs_new_id() {
    let actor = AccountId::new();
    let mut st = PlaylistState::new(PlaylistId::new(), "x");
    for i in 1..=3 {
        st.apply(
            &OpKind::EntryAdd {
                entry_id: eid(i),
                track: track(i as u32),
                position: Position::END,
            },
            actor,
            i as u64,
        )
        .unwrap();
    }
    st.apply(&OpKind::EntryRemove { entry_id: eid(2) }, actor, 4)
        .unwrap();
    let out = st
        .apply(
            &OpKind::EntryMove {
                entry_id: eid(2),
                position: Position::END,
            },
            actor,
            5,
        )
        .unwrap();
    assert!(matches!(out, ApplyOutcome::NoOp(_)));
    let out = st
        .apply(
            &OpKind::EntryAdd {
                entry_id: eid(2),
                track: track(2),
                position: Position::END,
            },
            actor,
            6,
        )
        .unwrap();
    assert!(matches!(out, ApplyOutcome::NoOp(_)));
    assert_eq!(st.entry_ids(), vec![eid(1), eid(3)]);
    // Re-add with a new entry ID of the same track is a distinct occurrence.
    st.apply(
        &OpKind::EntryAdd {
            entry_id: eid(20),
            track: track(2),
            position: Position::END,
        },
        actor,
        7,
    )
    .unwrap();
    assert_eq!(st.entry_ids(), vec![eid(1), eid(3), eid(20)]);
}

#[test]
fn repeated_track_entries_are_distinct() {
    let actor = AccountId::new();
    let mut st = PlaylistState::new(PlaylistId::new(), "x");
    st.apply(
        &OpKind::EntryAdd {
            entry_id: eid(1),
            track: track(7),
            position: Position::END,
        },
        actor,
        1,
    )
    .unwrap();
    st.apply(
        &OpKind::EntryAdd {
            entry_id: eid(2),
            track: track(7),
            position: Position::END,
        },
        actor,
        2,
    )
    .unwrap();
    assert_eq!(st.entries.len(), 2);
    assert_eq!(st.tracks.len(), 1);
}

#[test]
fn track_id_collision_with_different_identity_is_rejected() {
    let actor = AccountId::new();
    let mut st = PlaylistState::new(PlaylistId::new(), "x");
    st.apply(
        &OpKind::EntryAdd {
            entry_id: eid(1),
            track: track(7),
            position: Position::END,
        },
        actor,
        1,
    )
    .unwrap();
    let mut other = track(7);
    other.sha256 = Some("a".repeat(64));
    other.size_bytes = Some(5);
    let err = st.apply(
        &OpKind::EntryAdd {
            entry_id: eid(2),
            track: other,
            position: Position::END,
        },
        actor,
        2,
    );
    assert!(matches!(err, Err(DomainError::Conflict(_))));
    assert_eq!(st.revision, 1, "failed op must not advance revision");
}

#[test]
fn invalid_names_rejected_not_truncated() {
    assert!(ops::validate_playlist_name("").is_err());
    assert!(ops::validate_playlist_name(&"x".repeat(256)).is_err());
    assert!(ops::validate_playlist_name("Ünïcødé 🎧 set").is_ok());
    assert!(ops::validate_playlist_name("bad\nname").is_err());
}

#[test]
fn op_json_is_stable() {
    let op = OpKind::EntryMove {
        entry_id: eid(5),
        position: Position::after(eid(4)),
    };
    let j = serde_json::to_string(&op).unwrap();
    assert_eq!(
        j,
        r#"{"type":"entry_move","entry_id":"00000000-0000-0000-0000-000000000005","position":{"after":"00000000-0000-0000-0000-000000000004"}}"#
    );
    let back: OpKind = serde_json::from_str(&j).unwrap();
    assert_eq!(back, op);
}

#[test]
fn head_move_survives_concurrent_removal_of_its_anchor() {
    let actor = AccountId::new();
    let mut st = PlaylistState::new(PlaylistId::new(), "x");
    for i in 1..=3 {
        st.apply(
            &OpKind::EntryAdd {
                entry_id: eid(i),
                track: track(i as u32),
                position: Position::END,
            },
            actor,
            i as u64,
        )
        .unwrap();
    }
    // Bob removes the first entry; Alice (concurrently) moved entry 3 before it.
    st.apply(&OpKind::EntryRemove { entry_id: eid(1) }, actor, 4)
        .unwrap();
    st.apply(
        &OpKind::EntryMove {
            entry_id: eid(3),
            position: Position::before(eid(1)),
        },
        actor,
        5,
    )
    .unwrap();
    assert_eq!(st.entry_ids(), vec![eid(3), eid(2)]);
    // An add whose predecessor vanished falls back to its successor anchor.
    st.apply(&OpKind::EntryRemove { entry_id: eid(3) }, actor, 6)
        .unwrap();
    st.apply(
        &OpKind::EntryAdd {
            entry_id: eid(9),
            track: track(9),
            position: Position {
                after: Some(eid(3)),
                before: Some(eid(2)),
            },
        },
        actor,
        7,
    )
    .unwrap();
    assert_eq!(st.entry_ids(), vec![eid(9), eid(2)]);
}
