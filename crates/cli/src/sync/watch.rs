//! Run the ordinary one-way sync in response to local changes. Every
//! pass starts from fresh listings and applies the ordinary safety checks.
use anyhow::{Context, ensure};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::{Instant, sleep_until};

const QUIET: Duration = Duration::from_millis(250);
const MAX_BURST: Duration = Duration::from_secs(2);

/// Subscribe before the initial pass, then sync serially after a burst or
/// a quiet interval of `rescan`. Ctrl-C lets an active pass finish.
///
/// # Errors
///
/// Stops on a failed subscription, scan or sync. It is never safe to treat
/// a missing or unreadable source as an empty tree.
pub async fn watch(
    root: &Path,
    rescan: Duration,
    pass: impl AsyncFnMut() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    ensure!(
        !rescan.is_zero() && rescan <= Duration::from_secs(u32::MAX.into()),
        "Give a positive rescan interval of at most {} seconds.",
        u32::MAX
    );
    let changed = Arc::new(Notify::new());
    let _subscription = crate::store::watch(root, changed.clone()).with_context(|| {
        format!(
            "Cannot watch {}. Check permissions and system watch limits, or omit --watch.",
            root.display()
        )
    })?;
    repeat(&changed, rescan, tokio::signal::ctrl_c(), pass).await
}

async fn repeat(
    changed: &Notify,
    rescan: Duration,
    stop: impl Future<Output = std::io::Result<()>>,
    mut pass: impl AsyncFnMut() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    tokio::pin!(stop);
    loop {
        // Register Ctrl-C before starting the initial pass. Do not drop a
        // running sync between moving the old file and naming its replacement.
        let running = pass();
        tokio::pin!(running);
        tokio::select! {
            biased;
            signal = &mut stop => {
                signal?;
                return running.await;
            }
            result = &mut running => result?,
        }
        tokio::select! {
            biased;
            signal = &mut stop => return Ok(signal?),
            () = next(changed, rescan) => {}
        }
    }
}

// Notify stores at most one pending signal, including during a long sync.
// A steady stream of edits must not keep pushing the deadline into the future.
async fn next(changed: &Notify, rescan: Duration) {
    let scan = Instant::now() + rescan;
    tokio::select! {
        () = sleep_until(scan) => return,
        () = changed.notified() => {}
    }
    let latest = scan.min(Instant::now() + MAX_BURST);
    loop {
        tokio::select! {
            biased;
            () = sleep_until(latest.min(Instant::now() + QUIET)) => return,
            () = changed.notified() => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_full_pass_recovers_an_edit_when_every_notification_is_lost() {
        use crate::{artifact::DEFAULT_CHUNK_SIZE, store, sync};
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("source");
        let dst = tmp.path().join("target");
        std::fs::write(&src, b"before").unwrap();
        let options = sync::Options {
            remove: false,
            trash: true,
            backup_dir: None,
            suffix: String::new(),
            force: false,
            compare: crate::mirror::Compare::default(),
            limits: crate::engine::Options::default(),
        };
        let stop = Notify::new();
        let mut calls = 0;
        let pass = async || {
            let found = store::scan(&src, DEFAULT_CHUNK_SIZE)?;
            let source = store::Folder::whole(Arc::new(found.tree), found.root);
            sync::sync(vec![Arc::new(source)], &dst, &options, Arc::new(|_| {})).await?;
            calls += 1;
            if calls == 1 {
                assert_eq!(std::fs::read(&dst)?, b"before");
                std::fs::write(&src, b"after")?;
            } else {
                stop.notify_one();
            }
            Ok(())
        };
        // Deliberately give the loop an unconnected signal. Only the
        // periodic scan can pick up the edit made after the first copy.
        let lost = Notify::new();
        let run = repeat(
            &lost,
            Duration::from_millis(50),
            async {
                stop.notified().await;
                Ok(())
            },
            pass,
        );
        tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(calls, 2);
        assert_eq!(std::fs::read(dst).unwrap(), b"after");
    }

    #[tokio::test(start_paused = true)]
    async fn an_edit_during_sync_queues_one_pass_and_interrupt_finishes_it() {
        let changed = Notify::new();
        let stop = Notify::new();
        let mut completed = 0;
        let start = Instant::now();
        let pass = async || {
            if completed == 0 {
                changed.notify_one();
                changed.notify_one();
            } else {
                stop.notify_one();
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
            completed += 1;
            Ok(())
        };
        repeat(
            &changed,
            Duration::from_secs(60),
            async {
                stop.notified().await;
                Ok(())
            },
            pass,
        )
        .await
        .unwrap();
        assert_eq!(completed, 2);
        assert_eq!(start.elapsed(), Duration::from_secs(2) + QUIET);
    }

    #[tokio::test(start_paused = true)]
    async fn gathers_bursts_but_never_starves_a_busy_source() {
        let changed = Arc::new(Notify::new());
        let signal = changed.clone();
        let start = Instant::now();
        let edits = tokio::spawn(async move {
            for _ in 0..4 {
                signal.notify_one();
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
        next(&changed, Duration::from_secs(60)).await;
        edits.await.unwrap();
        assert_eq!(start.elapsed(), Duration::from_millis(550));
        let signal = changed.clone();
        let start = Instant::now();
        let busy = tokio::spawn(async move {
            loop {
                signal.notify_one();
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
        next(&changed, Duration::from_secs(60)).await;
        busy.abort();
        assert_eq!(start.elapsed(), MAX_BURST);
    }
}
