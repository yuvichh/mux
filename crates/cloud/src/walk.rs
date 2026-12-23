//! Looks into the folders of a place where each has to be asked for by
//! itself, several at a time: an answer takes as long as the way there and
//! back, however little it says.

use futures_util::stream::{FuturesUnordered, StreamExt};
use std::ops::Range;

/// How many folders are asked for at a time.
const AT_ONCE: usize = 16;

/// Looks into the folder `top` and into those in it. `list` asks the place
/// what is in one, and `keep` says what is kept of the answer, and into
/// which folders to look.
///
/// Gives what was kept of each folder, a folder before those in it and these
/// in the order they were named in: whichever answer comes first, the result
/// is the same.
///
/// # Errors
///
/// Stops at the first folder that cannot be listed or is not to be kept.
pub(crate) async fn walk<F, T, K, E, L>(
    top: F,
    list: impl Fn(F) -> L,
    mut keep: impl FnMut(T) -> Result<(K, Vec<F>), E>,
) -> Result<Vec<K>, E>
where
    L: Future<Output = Result<T, E>>,
{
    // By the number of each folder, what was kept of it and the numbers of
    // the folders in it.
    let mut found: Vec<Option<(K, Range<usize>)>> = vec![None];
    let mut waiting = vec![(0, top)];
    let mut asked = FuturesUnordered::new();
    loop {
        while asked.len() < AT_ONCE
            && let Some((number, folder)) = waiting.pop()
        {
            let listed = list(folder);
            asked.push(async move { (number, listed.await) });
        }
        let Some((number, listed)) = asked.next().await else {
            break;
        };
        let (kept, folders) = keep(listed?)?;
        let inside = found.len()..found.len() + folders.len();
        waiting.extend(inside.clone().zip(folders));
        found.resize_with(inside.end, || None);
        found[number] = Some((kept, inside));
    }
    let mut all = Vec::with_capacity(found.len());
    let mut ahead = vec![0];
    while let Some(number) = ahead.pop() {
        if let Some((kept, inside)) = found.get_mut(number).and_then(Option::take) {
            all.push(kept);
            ahead.extend(inside.rev());
        }
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::place::Failure;
    use std::cell::Cell;
    use std::time::Duration;
    use tokio::time::{Instant, sleep};

    /// The folders of a made-up place are its numbers: in each are three,
    /// down to the third level.
    fn inside(folder: usize) -> Vec<usize> {
        if folder < 40 / 3 {
            (1..=3).map(|nth| folder * 3 + nth).collect()
        } else {
            Vec::new()
        }
    }

    /// The order in which one after another finds them.
    fn in_order(folder: usize, all: &mut Vec<usize>) {
        all.push(folder);
        for folder in inside(folder) {
            in_order(folder, all);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn whichever_answer_comes_first_the_result_is_the_same() {
        let mut expected = Vec::new();
        in_order(0, &mut expected);
        assert_eq!(expected.len(), 40);
        for seed in 0..50_u64 {
            let list = |folder: usize| async move {
                let odd = (folder as u64 + 1).wrapping_mul(0x9E37_79B9 + 2 * seed);
                sleep(Duration::from_millis(odd % 97)).await;
                Ok::<_, Failure>(folder)
            };
            let found = walk(0, list, |folder| Ok((folder, inside(folder)))).await;
            assert_eq!(found.unwrap(), expected, "seed {seed}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn many_folders_are_asked_for_at_a_time_and_not_too_many() {
        let (now, most) = (Cell::new(0), Cell::new(0));
        let list = |folder: usize| {
            let (now, most) = (&now, &most);
            async move {
                now.set(now.get() + 1);
                most.set(most.get().max(now.get()));
                sleep(Duration::from_secs(1)).await;
                now.set(now.get() - 1);
                Ok::<_, Failure>(folder)
            }
        };
        let begun = Instant::now();
        let in_top = |folder| {
            Ok((
                folder,
                if folder == 0 {
                    (1..=160).collect()
                } else {
                    vec![]
                },
            ))
        };
        let found = walk(0, list, in_top).await.unwrap();
        assert_eq!(found, (0..=160).collect::<Vec<_>>());
        assert_eq!(most.get(), AT_ONCE);
        assert_eq!(begun.elapsed().as_secs(), 1 + 160 / 16);
    }

    #[tokio::test(start_paused = true)]
    async fn a_folder_that_cannot_be_listed_ends_it_at_once() {
        let list = |folder: usize| async move {
            sleep(Duration::from_secs(folder as u64)).await;
            if folder == 1 {
                return Err(Failure::Fatal("no".into()));
            }
            Ok(folder)
        };
        let begun = Instant::now();
        let stopped = walk(0, list, |folder| Ok((folder, inside(folder)))).await;
        assert!(matches!(stopped, Err(Failure::Fatal(why)) if why == "no"));
        assert_eq!(begun.elapsed().as_secs(), 1);
    }
}
