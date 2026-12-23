//! Folders that are looked into when somebody wants to see what lies in them,
//! in a place that others change, that is slow and that fails.

use super::super::files::Now;
use super::super::looks::RENEWED;
use super::*;

impl Trial {
    /// The folders that were looked into since this was asked.
    fn looks(&self) -> Vec<String> {
        std::mem::take(&mut self.place.looks.lock().unwrap())
    }

    /// Makes believe that all was listed long ago, and that this took so many
    /// milliseconds each.
    fn grow_old(&self, took: u64) {
        let mut now = self.files.now();
        for number in now.all.within(ROOT) {
            let held = &mut now.all.get_mut(number).unwrap().held;
            held.look.grow_old(took);
            held.put = None;
        }
    }

    fn put(&self, path: &str, text: &str) {
        let at = self.at(path);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        // One takes the place of the other, as by a copy.
        let beside = self.tmp.path().join("beside");
        std::fs::write(&beside, text).unwrap();
        std::fs::rename(&beside, at).unwrap();
    }

    fn fail(&self, failure: Option<Failure>) {
        *self.place.failure.lock().unwrap() = failure;
    }

    /// The connection is cut, and there is another.
    fn cut(&self) {
        let cut = std::mem::take(&mut *self.place.is_cut.lock().unwrap());
        cut.store(true, Ordering::Relaxed);
    }

    /// Waits until something has come about beside this.
    async fn until(&self, is_so: impl Fn(&Now) -> bool) {
        for _ in 0..2000 {
            if is_so(&self.files.now()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!("it does not come about");
    }
}

fn away() -> Failure {
    Failure::Unreachable("the place is away".into())
}

#[tokio::test]
async fn a_folder_is_looked_into_when_somebody_wants_to_see_it() {
    let trial = Trial::new(true).await;
    assert_eq!(trial.looks(), [""]);
    let a = trial.files.find_now(ROOT, "a").await.unwrap();
    assert_eq!(trial.looks(), [""; 0]);
    // Many want to, and it is done once.
    let gate = trial.place.listing.write().await;
    let finds = ["x", "sub", "x", "none"].map(|name| {
        let files = trial.files.clone();
        tokio::spawn(async move { files.find_now(a.number, name).await })
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    drop(gate);
    let mut found = Vec::new();
    for find in finds {
        found.push(find.await.unwrap().map(|facts| facts.kind));
    }
    let gone = Err(Errno::ENOENT);
    let expected = [Ok(Kind::File), Ok(Kind::Folder), Ok(Kind::File), gone];
    assert_eq!(found, expected);
    assert_eq!(trial.looks(), ["a"]);
    // What is known is not asked for again.
    assert_eq!(trial.read("a/x").await.unwrap(), "a/x");
    let x = trial.number("a/x").await;
    trial.files.facts_now(x).await.unwrap();
    assert_eq!(trial.looks(), [""; 0]);
}

#[tokio::test]
async fn what_others_change_is_seen() {
    for far_away in BOTH {
        let trial = Trial::new(far_away).await;
        assert_eq!(trial.paths().await, ["a", "a/sub", "a/sub/y", "a/x", "b"]);
        let (x, sub) = (trial.number("a/x").await, trial.number("a/sub").await);
        trial.put("a/x", "much longer");
        trial.put("a/new/deep", "deep");
        std::fs::remove_dir_all(trial.at("a/sub")).unwrap();
        std::fs::remove_file(trial.at("b")).unwrap();
        trial.grow_old(0);
        let expected = ["a", "a/new", "a/new/deep", "a/x"];
        assert_eq!(trial.paths().await, expected);
        assert_eq!(trial.read("a/x").await.unwrap(), "much longer");
        assert_eq!(trial.number("a/x").await, x);
        assert_eq!(trial.files.facts_now(sub).await, Err(Errno::ENOENT));
    }
}

/// Where a file may be written to where it is, one that is longer now may be
/// the same or another.
#[tokio::test]
async fn whoever_reads_goes_on_with_a_file_that_grew_and_with_no_other() {
    let trial = Trial::new(false).await;
    for (new, goes_on) in [("b, and more", true), ("another one", false), ("", false)] {
        trial.put("b", "b, and");
        trial.grow_old(0);
        let b = trial.number("b").await;
        trial.files.open(b, false).unwrap();
        assert_eq!(trial.files.read(b, 0, 3).await.unwrap(), b"b, ");
        trial.put("b", new);
        trial.grow_old(0);
        trial.files.facts_now(b).await.unwrap();
        for _ in 0..2 {
            let read = trial.files.read(b, 3, 99).await;
            if goes_on {
                assert_eq!(read.unwrap(), b"and more");
            } else {
                // Or it was fetched ahead of them when it was still there.
                assert!(
                    matches!(read.as_deref(), Err(&Errno::ESTALE) | Ok(b"and")),
                    "{new}: {read:?}"
                );
            }
        }
        if trial.files.close(b, false) {
            trial.files.let_go(b).await;
        }
        trial.grow_old(0);
        assert_eq!(trial.read("b").await.unwrap(), new);
    }
}

/// `tail -f`, and somebody else who writes to the file.
#[tokio::test]
async fn whoever_has_a_file_open_sees_it_grow() {
    let trial = Trial::new(false).await;
    let b = trial.number("b").await;
    trial.files.open(b, false).unwrap();
    assert_eq!(trial.files.read(b, 0, 9).await.unwrap(), b"b");
    std::fs::write(trial.at("b"), "b, and more").unwrap();
    trial.grow_old(0);
    assert_eq!(trial.files.facts_now(b).await.unwrap().size, 11);
    assert_eq!(trial.files.read(b, 1, 99).await.unwrap(), b", and more");
    // Also if it is read before anybody asks how large it is.
    std::fs::write(trial.at("b"), "b, and more, and more").unwrap();
    trial.files.now().all.get_mut(b).unwrap().held.ahead = None;
    assert_eq!(trial.files.read(b, 0, 99).await.unwrap().len(), 21);
}

#[tokio::test]
async fn nobody_reads_half_of_one_file_and_half_of_another() {
    let trial = Trial::new(true).await;
    let (b, x) = (trial.number("b").await, trial.number("a/x").await);
    trial.put("b", "one, two");
    trial.put("a/x", "one, two");
    trial.grow_old(0);
    let (one, two) = (trial.number("b").await, trial.number("a/x").await);
    assert_eq!((one, two), (b, x));
    trial.files.open(b, false).unwrap();
    trial.files.open(x, false).unwrap();
    assert_eq!(trial.files.read(b, 0, 3).await.unwrap(), b"one");
    trial.put("b", "eins, zwei");
    trial.put("a/x", "eins, zwei");
    // It is found out while it is read, or when somebody looks.
    for is_known in [false, true] {
        if is_known {
            trial.grow_old(0);
        }
        // A file of which nothing was read is read as it is now.
        assert_eq!(trial.files.read(x, 6, 9).await.unwrap(), b"zwei");
        assert_eq!(trial.files.read(b, 5, 3).await, Err(Errno::ESTALE));
        assert_eq!(trial.files.facts_now(b).await.unwrap().size, 8);
        assert_eq!(trial.read("b").await.unwrap(), "eins, zwei");
        assert_ne!(trial.number("b").await, b);
    }
    for number in [b, x] {
        if trial.files.close(number, false) {
            trial.files.let_go(number).await;
        }
    }
    assert_eq!(trial.files.facts(b), Err(Errno::ENOENT));
    assert!(trial.files.facts(x).is_ok());
}

#[tokio::test]
async fn a_slow_place_is_shown_as_it_was_meanwhile() {
    let trial = Trial::new(true).await;
    let gate = trial.place.listing.write().await;
    trial.put("c", "c");
    trial.grow_old(400);
    let c = || trial.files.find_now(ROOT, "c");
    assert_eq!(c().await, Err(Errno::ENOENT));
    assert_eq!(c().await, Err(Errno::ENOENT));
    drop(gate);
    trial.until(|now| now.all.child(ROOT, "c").is_some()).await;
    assert_eq!(trial.looks(), ["", ""]);
    assert!(c().await.is_ok());
}

#[tokio::test]
async fn whoever_goes_through_a_slow_place_again_does_not_wait_for_it() {
    let trial = Trial::new(true).await;
    for number in 0..40 {
        trial.put(&format!("c/{number}/file"), "text");
    }
    trial.grow_old(0);
    assert_eq!(trial.paths().await.len(), 5 + 1 + 40 * 2);
    trial.looks();
    trial.put("c/39/new", "new");
    trial.grow_old(100);
    let gate = trial.place.listing.write().await;
    assert_eq!(trial.paths().await.len(), 5 + 1 + 40 * 2);
    // The place is not asked for all of them at once.
    let looks = || trial.place.looks.lock().unwrap().len();
    trial.until(|_| looks() == RENEWED).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(looks(), RENEWED);
    drop(gate);
    let going_on = |now: &Now| {
        let is_going_on = |&number: &usize| now.all.get(number).unwrap().held.look.is_going_on();
        now.all.within(ROOT).iter().any(is_going_on)
    };
    trial.until(|now| !going_on(now)).await;
    // The place itself, `a`, `a/sub`, `c` and what is in it.
    assert_eq!(looks(), 4 + 40);
    assert!(trial.paths().await.contains(&"c/39/new".to_owned()));
}

#[tokio::test]
async fn what_is_known_is_shown_when_the_place_is_away() {
    let trial = Trial::new(true).await;
    trial.fail(Some(away()));
    // Nothing is known of this one, and it is asked for each time.
    let a = trial.number("a").await;
    let x = || trial.files.find_now(a, "x");
    assert_eq!(x().await, Err(Errno::EIO));
    assert_eq!(x().await, Err(Errno::EIO));
    trial.grow_old(0);
    trial.looks();
    assert!(trial.files.find_now(ROOT, "b").await.is_ok());
    assert!(trial.files.find_now(ROOT, "b").await.is_ok());
    assert_eq!(trial.looks(), [""]);
    // Whether it is back is found out beside whatever is asked.
    trial.fail(None);
    trial.put("c", "c");
    trial.grow_old(0);
    assert_eq!(trial.files.find_now(ROOT, "c").await, Err(Errno::ENOENT));
    trial.until(|now| now.all.child(ROOT, "c").is_some()).await;
    assert_eq!(trial.read("a/x").await.unwrap(), "a/x");
}

#[tokio::test]
async fn whoever_reads_goes_on_over_a_new_connection() {
    for far_away in BOTH {
        let trial = Trial::new(far_away).await;
        let x = trial.number("a/x").await;
        trial.files.open(x, false).unwrap();
        assert_eq!(trial.files.read(x, 0, 1).await.unwrap(), b"a");
        trial.cut();
        assert_eq!(trial.files.read(x, 1, 1).await.unwrap(), b"/");
        // Or not, if it is another file by now.
        trial.cut();
        trial.put("a/x", "A/X");
        assert_eq!(trial.files.read(x, 2, 1).await, Err(Errno::EIO));
        let x = trial.number("a/x").await;
        assert_eq!(trial.files.read(x, 0, 3).await.unwrap(), b"A/X");
        trial.fail(Some(away()));
        trial.cut();
        assert_eq!(trial.files.read(x, 0, 3).await, Err(Errno::EIO));
    }
}

/// What was listed before something was changed is not shown afterwards.
#[tokio::test]
async fn a_listing_does_not_undo_what_was_done_meanwhile() {
    for far_away in BOTH {
        let trial = Trial::new(far_away).await;
        trial.paths().await;
        trial.grow_old(400);
        trial.looks();
        let gate = trial.place.listing.write().await;
        // Both are listed again now, as they are now.
        trial.files.up_to_date(ROOT).await.unwrap();
        let a = trial.number("a").await;
        trial.files.up_to_date(a).await.unwrap();
        while trial.place.looks.lock().unwrap().len() < 2 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        let new = trial.create("new").await;
        trial.write(new, 0, "new").await;
        trial.close(new).await.unwrap();
        trial.remove("b").await.unwrap();
        trial.rename("a/x", "z").await.unwrap();
        let made = trial.files.make_folder(ROOT, "made", 0o755).await.unwrap();
        drop(gate);
        let is_done = |now: &Now| {
            let looks = [ROOT, a].map(|it| &now.all.get(it).unwrap().held.look);
            looks.iter().all(|look| !look.is_going_on())
        };
        trial.until(is_done).await;
        let expected = ["a", "a/sub", "a/sub/y", "made", "new", "z"];
        assert_eq!(trial.paths().await, expected);
        assert_eq!(trial.number("made").await, made.number);
        assert_eq!(trial.read("z").await.unwrap(), "a/x");
        trial.grow_old(0);
        assert_eq!(trial.paths().await, expected);
        assert_eq!(trial.number("new").await, new);
    }
}

/// Not every store lists at once what it was given.
#[tokio::test]
async fn what_was_just_saved_is_shown_even_if_it_is_not_listed() {
    let trial = Trial::new(true).await;
    let new = trial.create("new").await;
    trial.write(new, 0, "new").await;
    trial.close(new).await.unwrap();
    std::fs::rename(trial.at("new"), trial.at("../later")).unwrap();
    trial.files.look_anew(ROOT).await.unwrap();
    assert_eq!(trial.number("new").await, new);
    std::fs::rename(trial.at("../later"), trial.at("new")).unwrap();
    assert_eq!(trial.read("new").await.unwrap(), "new");
    // After a while it is not there if it is not listed.
    std::fs::remove_file(trial.at("new")).unwrap();
    trial.grow_old(0);
    assert_eq!(trial.read("new").await, Err(Errno::ENOENT));
}

#[tokio::test]
async fn a_folder_that_is_gone_is_not_shown_any_more() {
    let trial = Trial::new(true).await;
    let (a, x) = (trial.number("a").await, trial.number("a/x").await);
    let draft = trial.open("a/sub/y").await;
    trial.files.open(x, false).unwrap();
    std::fs::remove_dir_all(trial.at("a")).unwrap();
    // The folder above it is right for a while yet.
    trial
        .files
        .now()
        .all
        .get_mut(a)
        .unwrap()
        .held
        .look
        .grow_old(0);
    assert_eq!(trial.files.find_now(a, "x").await, Err(Errno::ENOENT));
    assert_eq!(trial.paths().await, ["b"]);
    // Whoever has something open in it still knows what it was.
    assert_eq!(trial.files.facts_now(x).await.unwrap().size, 3);
    assert_eq!(trial.files.read(x, 0, 3).await, Err(Errno::ESTALE));
    trial.leave(draft).await;
    if trial.files.close(x, false) {
        trial.files.let_go(x).await;
    }
    assert_eq!(trial.files.now().all.numbers().count(), 2);
}

#[tokio::test]
async fn a_folder_of_a_bucket_is_shown_until_it_is_removed() {
    let trial = Trial::of(true, true).await;
    trial.remove("a/sub/y").await.unwrap();
    assert!(!trial.at("a/sub").exists());
    trial.grow_old(0);
    let sub = trial.number("a/sub").await;
    assert_eq!(trial.files.find_now(sub, "y").await, Err(Errno::ENOENT));
    assert!(trial.files.open_folder(sub).await.is_ok());
    // Something is put into it again, and then others remove it.
    trial.put("a/sub/z", "z");
    trial.grow_old(0);
    assert_eq!(trial.read("a/sub/z").await.unwrap(), "z");
    std::fs::remove_dir_all(trial.at("a/sub")).unwrap();
    trial.grow_old(0);
    assert_eq!(trial.paths().await, ["a", "a/x", "b"]);
    // The bucket itself is there with nothing in it.
    std::fs::remove_dir_all(trial.at("")).unwrap();
    trial.grow_old(0);
    assert_eq!(trial.paths().await, [""; 0]);
}

#[tokio::test]
async fn folders_are_looked_into_ahead_of_whoever_goes_through_them() {
    let trial = Trial::new(true).await;
    let count = 200;
    let name = |at: usize| format!("a/sub/{at:03}");
    for at in 0..count {
        trial.put(&format!("{}/x", name(at)), "x");
    }
    trial.place.takes.store(5, Ordering::Relaxed);
    let open = async |path: &str| {
        let folder = trial.number(path).await;
        let handle = trial.files.open_folder(folder).await.unwrap();
        trial.files.close_folder(handle);
    };
    // Whoever looks into one folder does not want to see all of them.
    open("a").await;
    open("a/sub").await;
    trial.until(|now| now.ahead == 0).await;
    let mut looks = trial.looks();
    assert!(looks.len() <= 8, "{looks:?}");
    looks.retain(|path| path.starts_with("a/sub/"));
    for at in 0..12 {
        open(&name(at)).await;
    }
    trial.until(|now| now.ahead == 0).await;
    looks.extend(trial.looks());
    let ahead = looks.len() - 12;
    assert!((40..=80).contains(&ahead), "{ahead}: {looks:?}");
    // The next ones, and each of them once.
    let mut sorted = looks.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), looks.len());
    assert_eq!(sorted.last().unwrap(), &name(looks.len() - 1));
    // Nobody is told of what fails, and it is not tried forever.
    trial.fail(Some(away()));
    for at in 12..count {
        let folder = trial.number(&name(at)).await;
        if at < looks.len() {
            assert!(trial.files.open_folder(folder).await.is_ok());
        }
    }
    trial.until(|now| now.ahead == 0).await;
    let failed = trial.looks();
    assert!(failed.len() <= 80, "{}", failed.len());
}
