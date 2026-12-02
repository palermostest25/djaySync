//! Playlist operations and their deterministic application.
//!
//! The server is the single sequencer per playlist: it applies accepted
//! operations one at a time, in revision order, with [`PlaylistState::apply`].
//! Clients use the *same* function to project their pending (unsent) operations
//! on top of the last canonical snapshot, so every device that has seen the
//! same revision computes byte-identical state.
//!
//! Conflict semantics (documented in docs/PROTOCOL.md, tested exhaustively):
//! * Concurrent adds always both survive. An add is positioned after its
//!   `after` anchor if that entry is live, else before its `before` anchor if
//!   live, else at the start when it had no predecessor (head intent), else
//!   appended at the end. Two adds with the same anchor end up in
//!   *reverse server order* directly after the anchor (the later-sequenced add
//!   is closest to the anchor). This is deterministic and needs no clocks.
//! * Remove wins over a concurrent or later-sequenced move of the same entry.
//!   A removed entry ID can never come back; a deliberate re-add uses a new ID.
//! * Move vs move: both are applied in server order; the last one wins, using
//!   the same anchor fallback as adds.
//! * Rename: last server-accepted rename wins; the activity log keeps both.
//! * Retrying an operation with the same operation ID is idempotent (dedup is
//!   enforced by the sequencer); re-adding an existing entry ID is a no-op.

use crate::ids::{AccountId, EntryId, OperationId, PlaylistId, Revision, TrackId};
use crate::limits;
use crate::track::{check_text, TrackDescriptor};
use crate::DomainError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// Desired position of an entry, expressed relative to neighbours rather than
/// indices, so that it survives concurrent edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Position {
    /// Entry that should directly precede this one. `None` together with
    /// `before == None` means "at the end".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<EntryId>,
    /// Entry that should directly follow this one (fallback anchor).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<EntryId>,
}

impl Position {
    pub const END: Position = Position {
        after: None,
        before: None,
    };
    pub fn after(e: EntryId) -> Self {
        Self {
            after: Some(e),
            before: None,
        }
    }
    pub fn before(e: EntryId) -> Self {
        Self {
            after: None,
            before: Some(e),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
// Ops are short-lived and handled one at a time; boxing the descriptor would
// complicate every constructor for no measurable gain.
#[allow(clippy::large_enum_variant)]
pub enum OpKind {
    /// Rename the shared playlist.
    PlaylistRename { name: String },
    /// Add one occurrence of a track.
    EntryAdd {
        entry_id: EntryId,
        track: TrackDescriptor,
        #[serde(default)]
        position: Position,
    },
    /// Remove one occurrence.
    EntryRemove { entry_id: EntryId },
    /// Move one occurrence.
    EntryMove {
        entry_id: EntryId,
        #[serde(default)]
        position: Position,
    },
    /// Attach an uploaded asset to a logical track (sent by the server after a
    /// completed, verified upload; clients may not submit it directly).
    TrackAssetPublished {
        track_id: TrackId,
        asset_id: crate::ids::AssetId,
    },
}

impl OpKind {
    pub fn label(&self) -> &'static str {
        match self {
            OpKind::PlaylistRename { .. } => "playlist.rename",
            OpKind::EntryAdd { .. } => "entry.add",
            OpKind::EntryRemove { .. } => "entry.remove",
            OpKind::EntryMove { .. } => "entry.move",
            OpKind::TrackAssetPublished { .. } => "track.asset_published",
        }
    }

    /// Whether this op changes playlist membership/order/name (requires the
    /// editor role) as opposed to server-internal bookkeeping.
    pub fn is_client_submittable(&self) -> bool {
        !matches!(self, OpKind::TrackAssetPublished { .. })
    }

    pub fn validate(&self) -> Result<(), DomainError> {
        match self {
            OpKind::PlaylistRename { name } => validate_playlist_name(name),
            OpKind::EntryAdd { track, .. } => track.validate(),
            _ => Ok(()),
        }
    }
}

pub fn validate_playlist_name(name: &str) -> Result<(), DomainError> {
    if name.trim().is_empty() {
        return Err(DomainError::Invalid(
            "playlist name must not be empty".into(),
        ));
    }
    check_text("playlist name", name, limits::MAX_PLAYLIST_NAME)
}

/// An operation as submitted by a client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Operation {
    pub op_id: OperationId,
    pub kind: OpKind,
}

/// An operation accepted by the sequencer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AcceptedOp {
    pub revision: Revision,
    pub op_id: OperationId,
    pub actor: AccountId,
    pub kind: OpKind,
    /// Server receive time (RFC 3339) for the activity log only; never used
    /// for ordering or conflict resolution.
    pub accepted_at: String,
    /// Human-readable effect, e.g. "no-op: entry already removed".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// One live occurrence in the canonical order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub entry_id: EntryId,
    pub track_id: TrackId,
    pub added_by: AccountId,
    pub added_revision: Revision,
}

/// Outcome of applying an operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyOutcome {
    Changed,
    /// Accepted but had no effect (idempotent retry, remove-wins, etc.).
    NoOp(&'static str),
}

/// Canonical state of one shared playlist at a given revision.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaylistState {
    pub playlist_id: PlaylistId,
    pub name: String,
    pub revision: Revision,
    pub entries: Vec<Entry>,
    /// Track descriptors referenced by live entries or tombstones.
    pub tracks: BTreeMap<TrackId, TrackDescriptor>,
    /// Removed entry IDs and the revision at which they were removed.
    pub tombstones: BTreeMap<EntryId, Revision>,
}

impl PlaylistState {
    pub fn new(playlist_id: PlaylistId, name: impl Into<String>) -> Self {
        Self {
            playlist_id,
            name: name.into(),
            revision: 0,
            entries: Vec::new(),
            tracks: BTreeMap::new(),
            tombstones: BTreeMap::new(),
        }
    }

    pub fn index_of(&self, entry: EntryId) -> Option<usize> {
        self.entries.iter().position(|e| e.entry_id == entry)
    }

    pub fn entry_ids(&self) -> Vec<EntryId> {
        self.entries.iter().map(|e| e.entry_id).collect()
    }

    pub fn track_of(&self, entry: EntryId) -> Option<&TrackDescriptor> {
        let e = self.entries.iter().find(|e| e.entry_id == entry)?;
        self.tracks.get(&e.track_id)
    }

    fn resolve(&self, pos: &Position, exclude: EntryId) -> usize {
        resolve_position(self.entries.iter().map(|e| e.entry_id), pos, exclude)
    }

    /// Apply one operation at `revision`. Must be called with strictly
    /// increasing revisions. Errors leave the state unchanged.
    pub fn apply(
        &mut self,
        kind: &OpKind,
        actor: AccountId,
        revision: Revision,
    ) -> Result<ApplyOutcome, DomainError> {
        kind.validate()?;
        let out = match kind {
            OpKind::PlaylistRename { name } => {
                if *name == self.name {
                    ApplyOutcome::NoOp("name unchanged")
                } else {
                    self.name = name.clone();
                    ApplyOutcome::Changed
                }
            }
            OpKind::EntryAdd {
                entry_id,
                track,
                position,
            } => {
                if self.tombstones.contains_key(entry_id) {
                    ApplyOutcome::NoOp("entry was removed; a re-add needs a new entry id")
                } else if self.index_of(*entry_id).is_some() {
                    ApplyOutcome::NoOp("entry already present")
                } else {
                    if self.entries.len() >= limits::MAX_ENTRIES_PER_PLAYLIST {
                        return Err(DomainError::LimitExceeded(
                            "playlist entry limit reached".into(),
                        ));
                    }
                    if let Some(existing) = self.tracks.get(&track.track_id) {
                        if !same_identity(existing, track) {
                            return Err(DomainError::Conflict(
                                "track id already refers to a different track".into(),
                            ));
                        }
                    } else {
                        self.tracks.insert(track.track_id, track.clone());
                    }
                    let idx = self.resolve(position, *entry_id);
                    self.entries.insert(
                        idx,
                        Entry {
                            entry_id: *entry_id,
                            track_id: track.track_id,
                            added_by: actor,
                            added_revision: revision,
                        },
                    );
                    ApplyOutcome::Changed
                }
            }
            OpKind::EntryRemove { entry_id } => {
                if self.tombstones.contains_key(entry_id) {
                    ApplyOutcome::NoOp("entry already removed")
                } else if let Some(i) = self.index_of(*entry_id) {
                    self.entries.remove(i);
                    self.tombstones.insert(*entry_id, revision);
                    ApplyOutcome::Changed
                } else {
                    return Err(DomainError::NotFound(
                        "entry does not exist in this playlist".into(),
                    ));
                }
            }
            OpKind::EntryMove { entry_id, position } => {
                if self.tombstones.contains_key(entry_id) {
                    ApplyOutcome::NoOp("entry was removed (remove wins over move)")
                } else if let Some(i) = self.index_of(*entry_id) {
                    let e = self.entries.remove(i);
                    let idx = self.resolve(position, *entry_id);
                    self.entries.insert(idx, e);
                    if idx == i {
                        ApplyOutcome::NoOp("entry already at that position")
                    } else {
                        ApplyOutcome::Changed
                    }
                } else {
                    return Err(DomainError::NotFound(
                        "entry does not exist in this playlist".into(),
                    ));
                }
            }
            OpKind::TrackAssetPublished { track_id, asset_id } => {
                match self.tracks.get_mut(track_id) {
                    Some(t) if t.asset_id == Some(*asset_id) => {
                        ApplyOutcome::NoOp("asset already published")
                    }
                    Some(t) => {
                        t.asset_id = Some(*asset_id);
                        ApplyOutcome::Changed
                    }
                    None => {
                        return Err(DomainError::NotFound(
                            "track does not exist in this playlist".into(),
                        ))
                    }
                }
            }
        };
        self.revision = revision;
        Ok(out)
    }

    /// Drop track descriptors no longer referenced by any live entry.
    /// Tombstones are kept (see compaction rules in docs/PROTOCOL.md).
    pub fn gc_tracks(&mut self) {
        let live: std::collections::HashSet<TrackId> =
            self.entries.iter().map(|e| e.track_id).collect();
        self.tracks.retain(|id, _| live.contains(id));
    }

    /// Structural invariants: unique entry IDs, no live tombstoned entry,
    /// every entry references a known track.
    pub fn check_invariants(&self) -> Result<(), DomainError> {
        let mut seen = std::collections::HashSet::new();
        for e in &self.entries {
            if !seen.insert(e.entry_id) {
                return Err(DomainError::Invariant(format!(
                    "duplicate entry {}",
                    e.entry_id
                )));
            }
            if self.tombstones.contains_key(&e.entry_id) {
                return Err(DomainError::Invariant(format!(
                    "tombstoned entry {} is live",
                    e.entry_id
                )));
            }
            if !self.tracks.contains_key(&e.track_id) {
                return Err(DomainError::Invariant(format!(
                    "entry {} has no track",
                    e.entry_id
                )));
            }
        }
        Ok(())
    }
}

/// Two descriptors describe the same logical track for the purpose of
/// re-using a `track_id`. Asset publication may differ.
fn same_identity(a: &TrackDescriptor, b: &TrackDescriptor) -> bool {
    a.sha256 == b.sha256 && a.provider == b.provider && a.size_bytes == b.size_bytes
}

/// Compute the minimal list of operations that transforms `base` order into
/// `target` order. `target` may contain entry IDs that are not in `base`
/// (additions; their descriptors come from `new_tracks`) and may omit entries
/// (removals). Moves are derived from a longest common subsequence so that only
/// entries that actually changed relative position produce a move.
pub fn diff_order(
    base: &[EntryId],
    target: &[EntryId],
    new_tracks: &HashMap<EntryId, TrackDescriptor>,
) -> Result<Vec<OpKind>, DomainError> {
    let mut seen = std::collections::HashSet::new();
    for e in target {
        if !seen.insert(*e) {
            return Err(DomainError::Invariant(
                "target order contains a duplicate entry id".into(),
            ));
        }
    }
    let target_set: std::collections::HashSet<EntryId> = target.iter().copied().collect();
    let base_set: std::collections::HashSet<EntryId> = base.iter().copied().collect();

    let mut removes = Vec::new();
    for e in base {
        if !target_set.contains(e) {
            removes.push(OpKind::EntryRemove { entry_id: *e });
        }
    }
    let surviving: Vec<EntryId> = base
        .iter()
        .copied()
        .filter(|e| target_set.contains(e))
        .collect();
    let kept_existing: Vec<EntryId> = target
        .iter()
        .copied()
        .filter(|e| base_set.contains(e))
        .collect();
    let stable: std::collections::HashSet<EntryId> =
        lcs(&surviving, &kept_existing).into_iter().collect();

    let minimal = place_ops(
        &surviving,
        target,
        &base_set,
        |e| stable.contains(e),
        new_tracks,
    )?;
    let mut ops = removes.clone();
    if simulate(&surviving, &minimal) == target {
        ops.extend(minimal);
    } else {
        // Defensive fallback: anchor every item explicitly. Always correct.
        let full = place_ops(&surviving, target, &base_set, |_| false, new_tracks)?;
        debug_assert_eq!(simulate(&surviving, &full), target);
        ops.extend(full);
    }
    Ok(ops)
}

/// Emit add/move operations walking the target order. The head is placed
/// before whatever is first at that moment; every later item directly after
/// its target predecessor. Items for which `keep` is true are not moved.
fn place_ops(
    start: &[EntryId],
    target: &[EntryId],
    base_set: &std::collections::HashSet<EntryId>,
    keep: impl Fn(&EntryId) -> bool,
    new_tracks: &HashMap<EntryId, TrackDescriptor>,
) -> Result<Vec<OpKind>, DomainError> {
    let mut sim: Vec<EntryId> = start.to_vec();
    let mut ops = Vec::new();
    for (i, e) in target.iter().enumerate() {
        let is_new = !base_set.contains(e);
        if !is_new && keep(e) {
            continue;
        }
        // Predecessor is the primary anchor (always already in place); the
        // successor is a fallback if a collaborator removed the predecessor.
        let position = if i == 0 {
            match sim.iter().find(|x| *x != e) {
                Some(first) => Position::before(*first),
                None => Position::END,
            }
        } else {
            Position {
                after: Some(target[i - 1]),
                before: target.get(i + 1).copied(),
            }
        };
        let op = if is_new {
            let track = new_tracks.get(e).ok_or_else(|| {
                DomainError::Invariant(format!("no descriptor for new entry {e}"))
            })?;
            OpKind::EntryAdd {
                entry_id: *e,
                track: track.clone(),
                position,
            }
        } else {
            OpKind::EntryMove {
                entry_id: *e,
                position,
            }
        };
        apply_order(&mut sim, &op);
        ops.push(op);
    }
    Ok(ops)
}

/// Apply add/move/remove ops to a bare order (used for verification).
pub fn simulate(start: &[EntryId], ops: &[OpKind]) -> Vec<EntryId> {
    let mut v = start.to_vec();
    for op in ops {
        apply_order(&mut v, op);
    }
    v
}

fn apply_order(v: &mut Vec<EntryId>, op: &OpKind) {
    match op {
        OpKind::EntryAdd {
            entry_id, position, ..
        } => {
            if !v.contains(entry_id) {
                let idx = resolve_position(v.iter().copied(), position, *entry_id);
                v.insert(idx, *entry_id);
            }
        }
        OpKind::EntryMove { entry_id, position } => {
            if let Some(i) = v.iter().position(|x| x == entry_id) {
                v.remove(i);
                let idx = resolve_position(v.iter().copied(), position, *entry_id);
                v.insert(idx, *entry_id);
            }
        }
        OpKind::EntryRemove { entry_id } => v.retain(|x| x != entry_id),
        _ => {}
    }
}

/// Resolve a [`Position`] to an insertion index in a list from which the
/// entry being placed (`exclude`) has already been detached.
pub fn resolve_position(
    list: impl Iterator<Item = EntryId> + Clone,
    pos: &Position,
    exclude: EntryId,
) -> usize {
    if let Some(a) = pos.after.filter(|a| *a != exclude) {
        if let Some(i) = list.clone().position(|x| x == a) {
            return i + 1;
        }
    }
    if let Some(b) = pos.before.filter(|b| *b != exclude) {
        if let Some(i) = list.clone().position(|x| x == b) {
            return i;
        }
    }
    // Both anchors gone: "no predecessor" means the item was meant to be
    // first; otherwise keep it, deterministically, at the end.
    if pos.after.is_none() && pos.before.is_some() {
        return 0;
    }
    list.count()
}

fn lcs(a: &[EntryId], b: &[EntryId]) -> Vec<EntryId> {
    // O(n*m) is bounded by MAX_ENTRIES_PER_PLAYLIST; for the typical case of a
    // few changes we first strip the common prefix/suffix.
    let mut pre = 0;
    while pre < a.len() && pre < b.len() && a[pre] == b[pre] {
        pre += 1;
    }
    let mut suf = 0;
    while suf < a.len() - pre && suf < b.len() - pre && a[a.len() - 1 - suf] == b[b.len() - 1 - suf]
    {
        suf += 1;
    }
    let am = &a[pre..a.len() - suf];
    let bm = &b[pre..b.len() - suf];
    let mut out: Vec<EntryId> = a[..pre].to_vec();
    if !am.is_empty() && !bm.is_empty() {
        let n = am.len();
        let m = bm.len();
        let mut dp = vec![0u32; (n + 1) * (m + 1)];
        let w = m + 1;
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                dp[i * w + j] = if am[i] == bm[j] {
                    dp[(i + 1) * w + j + 1] + 1
                } else {
                    dp[(i + 1) * w + j].max(dp[i * w + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n && j < m {
            if am[i] == bm[j] {
                out.push(am[i]);
                i += 1;
                j += 1;
            } else if dp[(i + 1) * w + j] >= dp[i * w + j + 1] {
                i += 1;
            } else {
                j += 1;
            }
        }
    }
    out.extend_from_slice(&a[a.len() - suf..]);
    out
}
