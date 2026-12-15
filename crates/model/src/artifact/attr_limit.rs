//! Bounds for a portable extended attribute. The caller checks the user
//! namespace and byte ordering before accepting the row.

/// Only regular files and directories can carry attributes. A name needs
/// at least one byte after `user.`. Empty values are distinct from absence.
pub(super) fn accepts(
    index: usize,
    entries: usize,
    allowed: bool,
    name: usize,
    value: usize,
) -> bool {
    index < entries && allowed && 5 < name && name <= 255 && value <= 65536
}
