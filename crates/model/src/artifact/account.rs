//! Decisions for one Unix account, translated to Lean. The caller tells
//! whether the name is safe and what the local account database returned.

/// The all-ones ID means "leave unchanged" to chown, never an account.
pub(super) fn valid(id: u32, length: usize, clean: bool) -> bool {
    id != 4_294_967_295 && length <= 255 && clean
}

/// Prefer the receiver's account by name, falling back to the recorded ID.
pub(super) fn resolve(recorded: u32, local: Option<u32>) -> u32 {
    match local {
        Some(id) => id,
        None => recorded,
    }
}
