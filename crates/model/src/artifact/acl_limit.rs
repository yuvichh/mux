//! Bounds and applicability of a nonempty access control list.

/// A sparse row must name a file or directory. Only POSIX directories
/// can have a separate default ACL.
pub(super) fn accepts(
    index: usize,
    count: usize,
    eligible: bool,
    defaults_allowed: bool,
    access: usize,
    defaults: usize,
) -> bool {
    index < count
        && eligible
        && access <= 65536
        && defaults <= 65536
        && (access > 0 || defaults > 0)
        && (defaults == 0 || defaults_allowed)
}

/// Never interpret one platform's permission data as another's.
pub(super) fn apply(requested: bool, same_kind: bool) -> bool {
    requested && same_kind
}
