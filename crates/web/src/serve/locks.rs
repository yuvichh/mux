//! Who holds a lock on what.
//!
//! A lock is a promise to one client that nobody else changes something
//! while it works on it. It is kept in memory, so all are gone when the
//! server ends. Whether one is on what would change is decided in
//! [`model::change::bars`].

use model::change::{Lies, bars};
use ring::rand::{SecureRandom, SystemRandom};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// How long a lock lasts if the client does not say, or says for ever: a
/// client that is gone does not take its lock back.
const USUAL: Duration = Duration::from_hours(1);

/// The longest that is granted to one that says how long.
const LONGEST: Duration = Duration::from_hours(24);

/// A lock that one client holds.
#[derive(Debug, Clone)]
pub(super) struct Lock {
    /// What the client shows to be let through.
    pub(super) token: String,
    /// What is locked, by its path in the place.
    path: String,
    /// Whether all that lies in it is locked too.
    pub(super) deep: bool,
    /// Who holds it, as the client says.
    pub(super) owner: String,
    pub(super) lasts: Duration,
    until: Instant,
}

/// What a client would do to a path.
#[derive(Debug, Clone, Copy)]
pub(super) struct Change<'a> {
    pub(super) path: &'a str,
    /// The folder it lies in has a name more or a name less afterwards.
    pub(super) adds: bool,
    /// All that lies in it changes too.
    pub(super) whole: bool,
}

#[derive(Debug, Default)]
pub(super) struct Locks(Mutex<Vec<Lock>>);

/// How what is locked lies to `path`.
fn lies(locked: &str, path: &str) -> Lies {
    let below = |folder: &str, path: &str| -> Option<bool> {
        let rest = if folder.is_empty() {
            path
        } else {
            path.strip_prefix(folder)?.strip_prefix('/')?
        };
        (!rest.is_empty()).then(|| !rest.contains('/'))
    };
    match (locked == path, below(locked, path), below(path, locked)) {
        (true, ..) => Lies::Here,
        (_, Some(true), _) => Lies::Holds,
        (_, Some(false), _) => Lies::Above,
        (.., Some(_)) => Lies::Below,
        _ => Lies::Apart,
    }
}

impl Lock {
    fn is_on(&self, change: Change<'_>) -> bool {
        let lies = lies(&self.path, change.path);
        bars(lies, self.deep, change.adds, change.whole)
    }

    fn has_lapsed(&self) -> bool {
        self.until <= Instant::now()
    }
}

/// What a client asks for with `Timeout`: some wishes, the first of which
/// that can be read is granted.
pub(super) fn how_long(asked: Option<&str>) -> Duration {
    let wishes = asked.unwrap_or_default().split(',').map(str::trim);
    let mut seconds = wishes.filter_map(|wish| wish.strip_prefix("Second-")?.parse().ok());
    seconds
        .next()
        .map_or(USUAL, |seconds| Duration::from_secs(seconds).min(LONGEST))
}

impl Locks {
    fn all(&self) -> MutexGuard<'_, Vec<Lock>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether somebody holds a lock on what would `change`, and it is none
    /// of those `shown`.
    ///
    /// One that has lasted its time bars nobody. It is only forgotten when
    /// somebody else makes use of that: until then its holder may go on.
    pub(super) fn bar(&self, change: Change<'_>, shown: &[String]) -> bool {
        let mut all = self.all();
        all.retain(|lock| !lock.has_lapsed() || !lock.is_on(change) || shown.contains(&lock.token));
        all.iter()
            .any(|lock| lock.is_on(change) && !shown.contains(&lock.token))
    }

    /// Whether `token` is one of a lock on `path`.
    pub(super) fn are_on(&self, path: &str, token: &str) -> bool {
        let here = Change {
            path,
            adds: false,
            whole: false,
        };
        let all = self.all();
        all.iter()
            .any(|lock| lock.token == token && lock.is_on(here))
    }

    /// The lock on `path`, if there is one.
    pub(super) fn on(&self, path: &str) -> Option<Lock> {
        let here = Change {
            path,
            adds: false,
            whole: false,
        };
        let all = self.all();
        let mut on = all
            .iter()
            .filter(|lock| lock.is_on(here) && !lock.has_lapsed());
        on.next().cloned()
    }

    /// Gives a lock on `path`, and with `deep` on all that lies in it.
    /// `None` if somebody holds one.
    pub(super) fn take(
        &self,
        path: &str,
        deep: bool,
        owner: String,
        lasts: Duration,
    ) -> Option<Lock> {
        let change = Change {
            path,
            adds: false,
            whole: deep,
        };
        if self.bar(change, &[]) {
            return None;
        }
        let mut random = [0; 16];
        SystemRandom::new().fill(&mut random).ok()?;
        // A UUID of the kind that is random, which is what the scheme of
        // these tokens asks for.
        random[6] = random[6] & 0x0f | 0x40;
        random[8] = random[8] & 0x3f | 0x80;
        let hex = model::hex::encode(&random);
        let parts = [
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..],
        ];
        let lock = Lock {
            token: format!("urn:uuid:{}", parts.join("-")),
            path: path.to_owned(),
            deep,
            owner,
            lasts,
            until: Instant::now() + lasts,
        };
        self.all().push(lock.clone());
        Some(lock)
    }

    /// Lets a lock on `path` that is among those `shown` last anew.
    pub(super) fn renew(&self, path: &str, shown: &[String], lasts: Duration) -> Option<Lock> {
        let here = Change {
            path,
            adds: false,
            whole: false,
        };
        let mut all = self.all();
        let mut mine = all
            .iter_mut()
            .filter(|lock| lock.is_on(here) && shown.contains(&lock.token));
        let lock = mine.next()?;
        lock.lasts = lasts;
        lock.until = Instant::now() + lasts;
        Some(lock.clone())
    }

    /// Takes back the lock of this token, if it is on `path`.
    pub(super) fn release(&self, path: &str, token: &str) -> bool {
        let here = self.are_on(path, token);
        if here {
            self.all().retain(|lock| lock.token != token);
        }
        here
    }

    /// Forgets the locks on what is not at `path` any more.
    pub(super) fn forget(&self, path: &str) {
        self.all()
            .retain(|lock| !matches!(lies(&lock.path, path), Lies::Here | Lies::Below));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(60);

    fn save(path: &str) -> Change<'_> {
        Change {
            path,
            adds: false,
            whole: false,
        }
    }

    #[test]
    fn it_is_seen_how_one_path_lies_to_another() {
        for (locked, path, expected) in [
            ("a", "a", Lies::Here),
            ("", "a", Lies::Holds),
            ("a", "a/b", Lies::Holds),
            ("a", "a/b/c", Lies::Above),
            ("", "a/b", Lies::Above),
            ("a/b/c", "a", Lies::Below),
            ("a/b", "a", Lies::Below),
            ("a", "", Lies::Below),
            ("a", "ab", Lies::Apart),
            ("ab", "a", Lies::Apart),
            ("a/b", "a/c", Lies::Apart),
        ] {
            assert_eq!(lies(locked, path), expected, "{locked:?} {path:?}");
        }
    }

    #[test]
    fn a_lock_keeps_all_but_its_holder_out() {
        let locks = Locks::default();
        let lock = locks.take("a/b", false, "ann".into(), LONG).unwrap();
        assert!(locks.take("a/b", false, String::new(), LONG).is_none());
        assert!(locks.take("a", true, String::new(), LONG).is_none());
        let folder = locks.take("a", false, String::new(), LONG).unwrap();
        assert_ne!(lock.token, folder.token);
        let shown = [lock.token.clone()];
        assert!(locks.bar(save("a/b"), &[]));
        assert!(!locks.bar(save("a/b"), &shown));
        assert!(!locks.bar(save("a/c"), &[]));
        let new = Change {
            adds: true,
            ..save("a/c")
        };
        assert!(locks.bar(new, &shown));
        assert!(!locks.bar(new, std::slice::from_ref(&folder.token)));
        assert_eq!(locks.on("a/b").unwrap().owner, "ann");
        assert!(locks.on("a/c").is_none());

        assert!(locks.are_on("a/b", &lock.token) && !locks.are_on("a", &lock.token));
        assert!(!locks.release("a", &lock.token));
        assert!(locks.release("a/b", &lock.token));
        assert!(!locks.release("a/b", &lock.token));
        assert!(!locks.bar(save("a/b"), &[]));
        locks.forget("");
        assert!(locks.on("a").is_none());
    }

    #[test]
    fn a_lock_that_has_lasted_its_time_is_its_holders_until_another_comes() {
        let locks = Locks::default();
        let short = Duration::ZERO;
        let lock = locks.take("a", true, String::new(), short).unwrap();
        let shown = std::slice::from_ref(&lock.token);
        assert!(locks.on("a").is_none());
        assert!(!locks.bar(save("a/b"), shown));
        assert!(locks.are_on("a/b", &lock.token));
        assert!(locks.renew("a", shown, short).is_some());
        assert!(locks.renew("a", &[], short).is_none());
        // Somebody else changes something there.
        assert!(!locks.bar(save("a/b"), &[]));
        assert!(!locks.are_on("a/b", &lock.token));
        assert!(locks.renew("a", shown, LONG).is_none());
    }

    #[test]
    fn a_client_may_say_how_long_a_lock_lasts() {
        let seconds = |asked| how_long(asked).as_secs();
        assert_eq!(seconds(None), 3600);
        assert_eq!(seconds(Some("Infinite, Second-4100000000")), 86400);
        assert_eq!(seconds(Some("Infinite")), 3600);
        assert_eq!(seconds(Some("Second-600")), 600);
        assert_eq!(seconds(Some("nonsense")), 3600);
    }
}
