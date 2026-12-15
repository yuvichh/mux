//! Acceptance rules for one row of the hard-link table. The first row
//! follows index zero, the root. Checked in Lean (see `proofs/`).

/// The table is ordered by alias. Each target precedes the alias and
/// neither can be the root. Check this before looking up either entry.
pub(super) fn indices(previous: usize, alias: usize, target: usize, entries: usize) -> bool {
    previous < alias && alias < entries && 0 < target && target < alias
}

/// No chains: every group names its first regular file directly. Reusing
/// that file must preserve each path's bytes, permissions and time.
pub(super) fn compatible(
    alias_size: Option<u64>,
    target_size: Option<u64>,
    target_is_alias: bool,
    same_metadata: bool,
    same_chunks: bool,
) -> bool {
    match (alias_size, target_size) {
        (Some(a), Some(b)) => a == b && !target_is_alias && same_metadata && same_chunks,
        _ => false,
    }
}
