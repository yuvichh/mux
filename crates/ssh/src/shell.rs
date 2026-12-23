//! Digests that the other machine works out itself.
//!
//! SFTP gives bytes and nothing else. To find out the digest of a file by it,
//! all of the file has to come over the connection. The other machine most
//! often has a program that works it out where the file is, and a shell that
//! runs it. So `ssh` is run a second time, once, for a shell that works through
//! one file after the other.
//!
//! Not every machine lets somebody have one. Then the digest is not known
//! here, and whoever wants it reads the file.

use crate::remote::{Options, command};
use model::artifact::{DigestKind, FileDigest};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::time::timeout;

/// How many bytes would have to be read before it pays to begin a shell. That
/// takes a few times as long as the way there and back.
const WORTH: u64 = 1 << 20;

/// What a file costs besides its bytes, as so many of them: it is opened,
/// looked at and closed.
const EACH: u64 = 64 << 10;

/// How long a machine has to give somebody a shell.
const PATIENCE: Duration = Duration::from_secs(15);

/// How many bytes of a file it works through in a second at the least. One
/// that takes longer is taken to have stopped.
const SLOWEST: u64 = 2 << 20;

/// The most bytes in a line of an answer.
const LONGEST: u64 = 16 << 10;

const READY: &str = "mux: ready";
const DONE: &str = "mux: done";

/// Finds the programs. Each kind of system has others, and they do the same.
/// What a shell reads next is what comes over its input, so nothing that it
/// runs may read from there.
const FIRST: &str = "\
f() { for t; do command -v \"${t%% *}\" >/dev/null 2>&1 && { echo \"$t\"; return; }; done; echo false; }
s=$(f sha256sum 'shasum -a 256' 'sha256 -q' 'openssl dgst -sha256 -r')
m=$(f md5sum 'md5 -q' 'openssl dgst -md5 -r')
";

/// Works out the digest of the file at `$p` with the program that it is given.
/// The answer is written all at once, or a part of it would wait for the one
/// before to have arrived.
const EACH_FILE: &str = "\
d() { r=$({ ls -lnL -- \"$p\" | head -n 1; $1 < \"$p\"; } 2>/dev/null); printf '%s\\nmux: done\\n' \"$r\"; }
";

/// A shell on the other machine, once there is use for one.
#[derive(Debug)]
pub(crate) struct Shell {
    /// How the machine is reached.
    host: String,
    port: Option<u16>,
    options: Options,
    /// How long it has to say that it is there.
    patience: Duration,
    state: Mutex<State>,
}

#[derive(Debug)]
enum State {
    /// It has not been begun. So much would have been read by now.
    Idle(u64),
    On(Talk),
    /// There is none to be had.
    Off,
}

/// A shell that is there.
#[derive(Debug)]
struct Talk {
    _child: Child,
    /// What it is asked, in this order. It need not have answered one thing
    /// to be asked the next.
    asked: mpsc::UnboundedSender<Question>,
}

/// Something that a shell is asked.
#[derive(Debug)]
struct Question {
    text: String,
    /// How long it may take once everything before is answered.
    patience: Duration,
    answer: oneshot::Sender<Vec<String>>,
}

impl Shell {
    /// One on `host`, that is not begun before there is use for it.
    pub(crate) fn of(host: &str, port: Option<u16>, options: &Options) -> Self {
        Self {
            host: host.to_owned(),
            port,
            options: options.clone(),
            patience: PATIENCE,
            state: Mutex::new(State::Idle(0)),
        }
    }

    #[cfg(test)]
    pub(crate) fn hurry(mut self) -> Self {
        self.patience = Duration::from_secs(1);
        self
    }

    /// The digest of the file at `path`, which has `size` bytes. `None` if it
    /// is not worth asking for, or the other machine does not say it.
    pub(crate) async fn digest(
        &self,
        path: &str,
        size: u64,
        kind: DigestKind,
    ) -> Option<FileDigest> {
        let with = match kind {
            DigestKind::Sha256 => 's',
            DigestKind::Md5 => 'm',
            _ => return None,
        };
        let mut state = self.state.lock().await;
        if let State::Idle(read) = &mut *state {
            *read = read.saturating_add(size).saturating_add(EACH);
            if *read < WORTH {
                return None;
            }
            let mut program = command(self.port, &self.options);
            // Whoever has typed a password once is not asked again.
            program.args(["-oBatchMode=yes", "--", &self.host, "sh"]);
            let talk = Talk::begin(program, self.patience).await;
            *state = talk.map_or(State::Off, State::On);
        }
        let State::On(talk) = &*state else {
            return None;
        };
        // The size says whether the shell sees the same file. Some machines
        // show other folders over SFTP. Not every shell reads quotes within
        // quotes right, so the path is put aside first.
        let path = quoted(path);
        let text = format!("p={path}\nd \"${with}\"\n");
        let patience = self.patience + Duration::from_secs(size / SLOWEST);
        let (answer, said) = oneshot::channel();
        let question = Question {
            text,
            patience,
            answer,
        };
        // If it has ended, nobody answers this either.
        let _ = talk.asked.send(question);
        drop(state);
        let Ok(said) = said.await else {
            *self.state.lock().await = State::Off;
            return None;
        };
        let (listed, digest) = (said.first()?, said.get(1)?);
        let is_it = listed.split_whitespace().nth(4)?.parse() == Ok(size);
        let digest = digest.split_whitespace().next()?;
        let digest = format!("{kind}:{digest}").parse().ok()?;
        is_it.then_some(digest)
    }
}

impl Talk {
    async fn begin(mut program: Command, patience: Duration) -> Option<Self> {
        let child = program
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn();
        let mut child = child.ok()?;
        let (mut input, output) = (child.stdin.take()?, child.stdout.take()?);
        let mut output = BufReader::new(output);
        let first = format!("{FIRST}{EACH_FILE}echo '{READY}'\n");
        input.write_all(first.as_bytes()).await.ok()?;
        // Before that may come what the machine says to everyone.
        let ready = timeout(patience, answer(&mut output, READY));
        ready.await.ok()??;

        let (asked, mut questions) = mpsc::unbounded_channel::<Question>();
        let (waits, mut waiting) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Some(question) = questions.recv().await {
                let is_heard = waits.send((question.patience, question.answer)).is_ok();
                if !is_heard || input.write_all(question.text.as_bytes()).await.is_err() {
                    break;
                }
            }
        });
        tokio::spawn(async move {
            while let Some((patience, waits)) = waiting.recv().await {
                let Ok(Some(said)) = timeout(patience, answer(&mut output, DONE)).await else {
                    // Whoever waits is told by losing what they wait on.
                    break;
                };
                // Perhaps nobody wants to know any more.
                let _ = waits.send(said);
            }
        });
        Some(Self {
            _child: child,
            asked,
        })
    }
}

/// The first lines that a shell says up to `end`. `None` if that does not
/// come.
async fn answer(output: &mut BufReader<ChildStdout>, end: &str) -> Option<Vec<String>> {
    let mut lines = Vec::new();
    loop {
        let mut line = Vec::new();
        let mut output = (&mut *output).take(LONGEST);
        output.read_until(b'\n', &mut line).await.ok()?;
        let line = String::from_utf8_lossy(line.strip_suffix(b"\n")?).into_owned();
        if line == end {
            return Some(lines);
        }
        // No more is of use than the first two.
        if lines.len() < 2 {
            lines.push(line);
        }
    }
}

/// `text` as a shell takes it for one word, whatever is in it.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}
