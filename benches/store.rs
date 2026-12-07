//! Benchmark of a copy to a store of objects.
//!
//! Copies one file of this machine twice over, turn and turn about: into a
//! folder, and into a store of objects that is kept in memory. Such a store
//! costs no network. So the difference between the two is what the way to a
//! store costs on this machine: a file is made whole in a folder first, and
//! is then read again to be sent.
//!
//! Configure with environment variables:
//!
//! | Variable            | Default | Meaning                   |
//! | ------------------- | ------- | ------------------------- |
//! | `MUX_BENCH_SIZE_MB` | 512     | The size of the file      |
//! | `MUX_BENCH_RUNS`    | 3       | Copies to time, each way  |
//! | `MUX_BENCH_DIR`     | temp    | Where to put the data     |
//!
//! docs/performance.md has the figures.

mod timing;

use ::fs::Folder;
use cloud::{Operator, Store, Stored};
use model::artifact::{DEFAULT_CHUNK_SIZE, Tree};
use model::location::Cloud;
use model::place::Source;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use timing::{Runs, cpu_time, setting};
use tokio::runtime::Runtime;

/// Writes `size` bytes that do not repeat to `path`.
fn write_file(path: &Path, size: u64) {
    let mut file = std::io::BufWriter::new(std::fs::File::create(path).expect("a file"));
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut left = size;
    while left > 0 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let word = state.to_le_bytes();
        let taken = word.len().min(usize::try_from(left).unwrap_or(word.len()));
        file.write_all(&word[..taken]).expect("room for the file");
        left -= taken as u64;
    }
    file.flush().expect("room for the file");
}

/// The file at `path`, as a source that reads it from the disk.
fn source(path: &Path) -> Arc<dyn Source> {
    let scanned = ::fs::scan(path, DEFAULT_CHUNK_SIZE).expect("the file can be looked at");
    Arc::new(Folder::whole(Arc::new(scanned.tree), scanned.root))
}

fn main() {
    let size = setting("MUX_BENCH_SIZE_MB", 512).max(1) * 1024 * 1024;
    let runs = setting("MUX_BENCH_RUNS", 3).max(1);
    let dir = match std::env::var_os("MUX_BENCH_DIR") {
        Some(dir) => tempfile::tempdir_in(dir),
        None => tempfile::tempdir(),
    }
    .expect("cannot create a working directory");
    let file = dir.path().join("big.bin");
    write_file(&file, size);
    let place = Cloud {
        scheme: "s3".into(),
        bucket: "box".into(),
        path: String::new(),
        folder: true,
    };

    println!(
        "to a store  {} MiB, {runs} run(s) each way",
        size / (1024 * 1024)
    );
    let (mut folder, mut store) = (Runs::new(size), Runs::new(size));
    for run in 1..=runs {
        for to_a_store in [false, true] {
            let out = dir.path().join(format!("out-{run}"));
            let runtime = Runtime::new().expect("cannot start a runtime");
            let cpu_before = cpu_time();
            let started = Instant::now();
            let copied = runtime.block_on(async {
                let sources = vec![source(&file)];
                let (limits, observer) = (engine::Options::default(), Arc::new(|_| {}));
                if to_a_store {
                    let memory = Operator::new(cloud::memory()).expect("a store in memory");
                    let reached = Store::over(memory, &place);
                    let open = |tree: &Arc<Tree>| {
                        Arc::new(Stored::inside(&reached, tree.clone(), "", &out))
                    };
                    engine::copy(sources, None, DEFAULT_CHUNK_SIZE, open, limits, observer).await
                } else {
                    let open = |tree: &Arc<Tree>| Arc::new(Folder::inside(tree.clone(), &out));
                    engine::copy(sources, None, DEFAULT_CHUNK_SIZE, open, limits, observer).await
                }
            });
            let elapsed = started.elapsed();
            let copied = copied.expect("the copy failed");
            assert_eq!(copied.fetched, size, "the copy was not complete");
            let (timed, what) = if to_a_store {
                (&mut store, "store ")
            } else {
                (&mut folder, "folder")
            };
            print!("{what}");
            timed.record(run, elapsed, cpu_before);
            drop(runtime);
            let _ = std::fs::remove_dir_all(&out);
        }
    }
    print!("folder  ");
    folder.report();
    print!("store   ");
    store.report();
}
