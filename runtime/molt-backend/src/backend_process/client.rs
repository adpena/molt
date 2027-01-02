//! A compiler child lives no longer than the client that holds its stdin.
//!
//! `--stdio` and the batch worker are private children: one client, and no
//! reader for their answer once it is gone. The client keeps stdin open until
//! it has its answer, so stdin closing under an unanswered request means that
//! nobody waits for the work. The process then ends at once: a compile holds
//! gigabytes and has no point at which it could return early.

use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tempfile::NamedTempFile;

use super::protocol::read_daemon_request_bytes;

/// The stack of a thread that only waits on stdin and reads frames.
const WATCH_STACK_BYTES: usize = 256 * 1024;

fn watch(work: impl FnOnce() + Send + 'static) -> io::Result<()> {
    std::thread::Builder::new()
        .name("molt-client".into())
        .stack_size(WATCH_STACK_BYTES)
        .spawn(work)
        .map(drop)
}

/// The staged outputs that `end_unanswered` must remove: `_exit` runs no
/// destructor.
static STAGED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn staged_paths() -> MutexGuard<'static, Vec<PathBuf>> {
    STAGED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Keeps one staged path in `STAGED` until its file is published or removed.
pub(super) struct Staged(PathBuf);

impl Drop for Staged {
    fn drop(&mut self) {
        staged_paths().retain(|path| *path != self.0);
    }
}

/// A new temporary file in `directory`. Drop the guard after the file.
pub(super) fn stage_in(directory: &Path) -> io::Result<(Staged, NamedTempFile)> {
    let mut paths = staged_paths();
    let file = NamedTempFile::new_in(directory)?;
    paths.push(file.path().to_owned());
    Ok((Staged(file.path().to_owned()), file))
}

/// Remove every staged file and keep the lock, so that no other thread stages
/// one before the process ends.
fn remove_staged() -> MutexGuard<'static, Vec<PathBuf>> {
    let paths = staged_paths();
    for path in paths.iter() {
        let _ = std::fs::remove_file(path);
    }
    paths
}

/// End this process without running exit handlers, which would race the
/// compiler threads still at work.
fn end_unanswered() -> ! {
    let _staged = remove_staged();
    let _ = writeln!(
        io::stderr(),
        "the client closed the connection before its request was answered"
    );
    #[cfg(unix)]
    // SAFETY: `_exit` takes no pointer and never returns.
    unsafe {
        libc::_exit(1)
    }
    #[cfg(not(unix))]
    std::process::exit(1)
}

/// The requests of one `--stdio` client, read while the last one is answered.
pub(super) struct ClientRequests {
    frames: Receiver<io::Result<Vec<u8>>>,
    unanswered: Arc<AtomicUsize>,
}

impl ClientRequests {
    /// Read `input` until it closes. `gone` runs if it closes, or fails, while
    /// a request has no answer yet.
    fn read(
        mut input: impl BufRead + Send + 'static,
        limit: usize,
        gone: impl FnOnce() + Send + 'static,
    ) -> io::Result<Self> {
        // The protocol has one request in flight; one more may wait here.
        let (sender, frames) = sync_channel(1);
        let unanswered = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&unanswered);
        watch(move || {
            loop {
                let frame = read_daemon_request_bytes(&mut input, limit);
                if !matches!(&frame, Ok(raw) if !raw.is_empty()) {
                    if counted.load(Ordering::Acquire) > 0 {
                        gone();
                    }
                    if frame.is_err() {
                        let _ = sender.send(frame);
                    }
                    return;
                }
                counted.fetch_add(1, Ordering::AcqRel);
                if sender.send(frame).is_err() {
                    return;
                }
            }
        })?;
        Ok(Self { frames, unanswered })
    }

    pub(super) fn of_stdin(limit: usize) -> io::Result<Self> {
        Self::read(io::BufReader::new(io::stdin()), limit, || end_unanswered())
    }

    /// The next request, or `None` once the client has closed the connection.
    pub(super) fn next(&self) -> io::Result<Option<Vec<u8>>> {
        self.frames.recv().ok().transpose()
    }

    /// The answer to the last request is complete. Call this before writing
    /// it: a client may close the connection as soon as it has read it.
    pub(super) fn answered(&self) {
        self.unanswered.fetch_sub(1, Ordering::AcqRel);
    }
}

/// End this worker if its parent goes while the job it streamed is compiled.
/// The parent holds stdin open, and writes nothing more, until it has read the
/// receipt. `read_exact` retries an interrupted read, so a signal does not look
/// like a parent that has gone.
#[cfg(feature = "native-backend")]
pub(super) fn end_with_parent() -> io::Result<()> {
    watch(|| {
        let _ = io::Read::read_exact(&mut io::stdin().lock(), &mut [0]);
        end_unanswered()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    const LIMIT: usize = 64;
    const WAIT: Duration = Duration::from_secs(30);

    #[test]
    fn a_client_that_leaves_before_its_answer_ends_the_work() {
        let (reader, mut writer) = io::pipe().expect("pipe");
        let (gone, seen) = channel();
        let requests = ClientRequests::read(io::BufReader::new(reader), LIMIT, move || {
            gone.send(()).expect("report")
        })
        .expect("watch");
        writer.write_all(b"one\n").expect("request");
        assert_eq!(requests.next().expect("frame").expect("request"), b"one\n");
        drop(writer);
        seen.recv_timeout(WAIT)
            .expect("the unanswered request ends with its client");
    }

    #[test]
    fn a_client_that_leaves_after_its_answer_ends_the_session() {
        let (reader, mut writer) = io::pipe().expect("pipe");
        let (gone, seen) = channel();
        let requests = ClientRequests::read(io::BufReader::new(reader), LIMIT, move || {
            gone.send(()).expect("report")
        })
        .expect("watch");
        writer.write_all(b"one\n").expect("request");
        assert!(requests.next().expect("frame").is_some());
        requests.answered();
        drop(writer);
        assert!(requests.next().expect("a clean end").is_none());
        assert!(seen.try_recv().is_err(), "no work was abandoned");
    }
}
