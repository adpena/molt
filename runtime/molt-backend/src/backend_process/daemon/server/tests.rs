use super::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use super::super::super::config::BACKEND_DAEMON_PROTOCOL_VERSION;
use crate::backend_process::protocol::schema_generated::{SyntaxFactsRequest, SyntaxFactsSource};

static NONCE: AtomicU64 = AtomicU64::new(0);

#[test]
fn interrupted_poll_preserves_its_original_wait_budget() {
    let mut fds = std::array::from_fn(|_| libc::pollfd {
        fd: -1,
        events: 0,
        revents: 0,
    });
    let mut elapsed = [
        Duration::ZERO,
        Duration::from_millis(40),
        Duration::from_millis(120),
    ]
    .into_iter();
    let mut timeouts = Vec::new();
    let result = poll_for_wake(
        &mut fds,
        Some(Duration::from_millis(100)),
        || elapsed.next().expect("one clock read per interrupted wait"),
        |_, timeout| {
            timeouts.push(timeout);
            if timeouts.len() < 3 {
                Err(io::ErrorKind::Interrupted.into())
            } else {
                Ok(false)
            }
        },
    );
    assert!(matches!(result, Ok(Wake::Idle)));
    assert_eq!(timeouts, [100, 60, 0]);
    assert!(elapsed.next().is_none());
}

#[test]
fn poll_wait_ceil_and_disabled_deadline_have_no_busy_loop() {
    for (duration, expected) in [
        (Duration::ZERO, 0),
        (Duration::from_nanos(1), 1),
        (Duration::from_micros(999), 1),
        (Duration::from_millis(1), 1),
        (Duration::from_micros(1001), 2),
        (Duration::MAX, libc::c_int::MAX),
    ] {
        let mut fds = std::array::from_fn(|_| libc::pollfd {
            fd: -1,
            events: 0,
            revents: 0,
        });
        let result = poll_for_wake(
            &mut fds,
            Some(duration),
            || Duration::ZERO,
            |_, timeout| {
                assert_eq!(timeout, expected);
                Ok(false)
            },
        );
        assert!(matches!(result, Ok(Wake::Idle)));
    }
    let mut fds = std::array::from_fn(|_| libc::pollfd {
        fd: -1,
        events: 0,
        revents: 0,
    });
    let result = poll_for_wake(
        &mut fds,
        None,
        || panic!("unbounded waits need no clock"),
        |_, timeout| {
            assert_eq!(timeout, -1);
            Err(io::ErrorKind::PermissionDenied.into())
        },
    );
    assert_eq!(
        result.err().unwrap().kind(),
        io::ErrorKind::PermissionDenied
    );
}

/// A daemon bound in its own temporary directory, removed on drop.
struct TestDaemon {
    listener: UnixListener,
    woken: UnixStream,
    state: Arc<DaemonState>,
    socket: PathBuf,
    dir: PathBuf,
}

impl TestDaemon {
    fn bind() -> Self {
        // A Unix socket path holds at most 104 bytes on macOS, and a guarded
        // run's TMPDIR can be longer: like src/molt/backend_daemon_paths.py,
        // fall back to /tmp when the path would not fit.
        let leaf = format!(
            "mbd-idle-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        );
        let mut dir = std::env::temp_dir().join(&leaf);
        if dir.join("daemon.sock").as_os_str().len() >= 104 {
            dir = PathBuf::from("/tmp").join(&leaf);
        }
        std::fs::create_dir_all(&dir).expect("create the test directory");
        let socket = dir.join("daemon.sock");
        let listener = UnixListener::bind(&socket).expect("bind the daemon socket");
        listener.set_nonblocking(true).expect("nonblocking");
        let (wake, woken) = UnixStream::pair().expect("wake pair");
        let retirement = Retirement::new(socket.clone(), wake).expect("record the socket");
        let state = Arc::new(DaemonState::new(
            DaemonCache::new(Some(1024 * 1024)),
            None,
            1024 * 1024,
            1,
            1,
            retirement,
        ));
        Self {
            listener,
            woken,
            state,
            socket,
            dir,
        }
    }

    fn serve(&self, idle_timeout: Duration) -> io::Result<()> {
        self.serve_watching(Some(idle_timeout), SOCKET_WATCH_INTERVAL)
    }

    fn serve_watching(&self, idle_timeout: Option<Duration>, watch: Duration) -> io::Result<()> {
        serve(
            &self.listener,
            &self.woken,
            &self.state,
            idle_timeout,
            watch,
        )
    }
}

impl Drop for TestDaemon {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).expect("clean the test directory");
    }
}

#[test]
fn an_idle_daemon_retires_and_unlinks_its_socket() {
    let daemon = TestDaemon::bind();
    let started = Instant::now();
    daemon
        .serve(Duration::from_millis(200))
        .expect("the daemon serves until it retires");
    assert!(started.elapsed() >= Duration::from_millis(200));
    assert!(daemon.state.retiring());
    assert!(
        !daemon.socket.exists(),
        "a later build must start a fresh daemon"
    );
}

#[test]
fn a_replaced_socket_retires_the_daemon_and_keeps_the_successor() {
    let daemon = TestDaemon::bind();
    // Another daemon owns the path now, as after an external unlink.
    std::fs::remove_file(&daemon.socket).expect("unlink the first socket");
    let _successor = UnixListener::bind(&daemon.socket).expect("bind the successor");
    let started = Instant::now();
    // The idle timeout is far away: only the socket watch can retire it.
    daemon
        .serve_watching(Some(Duration::from_secs(600)), Duration::from_millis(20))
        .expect("the unreachable daemon retires");
    assert!(started.elapsed() < Duration::from_secs(60));
    assert!(daemon.state.retiring());
    assert!(
        daemon.socket.exists(),
        "retirement removed a successor's socket"
    );
}

#[test]
fn an_unlinked_socket_retires_the_daemon_after_its_accepted_work() {
    let daemon = TestDaemon::bind();
    // An accepted client that has not finished must still be served.
    let client = UnixStream::connect(&daemon.socket).expect("connect");
    std::thread::scope(|scope| {
        // No idle timeout at all: only the socket watch can retire it.
        let serving = scope.spawn(|| daemon.serve_watching(None, Duration::from_millis(20)));
        std::fs::remove_file(&daemon.socket).expect("unlink the socket");
        let deadline = Instant::now() + Duration::from_secs(60);
        while !daemon.state.retiring() {
            assert!(Instant::now() < deadline, "the watch never saw the unlink");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!serving.is_finished(), "a live connection must drain first");
        drop(client);
        serving
            .join()
            .expect("the serve thread")
            .expect("the daemon exits once its client leaves");
    });
}

/// Sends one request line on a fresh connection and reads one response line.
fn request(socket: &std::path::Path, line: &str) -> serde_json::Value {
    let mut stream = UnixStream::connect(socket).expect("connect");
    exchange(&mut stream, line)
}

/// Sends one request line and reads one response line, keeping the
/// connection open.
fn exchange(stream: &mut UnixStream, line: &str) -> serde_json::Value {
    use std::io::{BufRead, Write};
    stream.write_all(line.as_bytes()).expect("send");
    stream.write_all(b"\n").expect("send");
    let mut response = String::new();
    io::BufReader::new(stream.try_clone().expect("clone the stream"))
        .read_line(&mut response)
        .expect("read");
    serde_json::from_str(&response).expect("a JSON response")
}

/// A syntax-facts request for inline source with no store: real work that
/// needs no compile.
fn syntax_facts_request(source: &str) -> String {
    use sha2::{Digest, Sha256};
    let key: String = Sha256::digest(source.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let request = SyntaxFactsRequest {
        target_minor: 15,
        store: None,
        sources: vec![SyntaxFactsSource {
            key,
            path: None,
            text: Some(source.to_owned()),
            package: None,
            support_roots: Vec::new(),
        }],
    };
    serde_json::json!({
        "version": BACKEND_DAEMON_PROTOCOL_VERSION,
        "syntax_facts": request,
    })
    .to_string()
}

#[test]
fn ping_and_retire_answer_every_protocol_version() {
    let daemon = TestDaemon::bind();
    let other = BACKEND_DAEMON_PROTOCOL_VERSION + 1;
    std::thread::scope(|scope| {
        let serving = scope.spawn(|| daemon.serve(Duration::from_secs(600)));
        let pong = request(
            &daemon.socket,
            &format!("{{\"version\":{other},\"ping\":true}}"),
        );
        assert_eq!(pong["ok"], true, "{pong}");
        assert_eq!(pong["pong"], true, "{pong}");
        assert_eq!(
            pong["health"]["protocol_version"], BACKEND_DAEMON_PROTOCOL_VERSION,
            "the client learns this daemon's version from health"
        );
        // A job request at another version is still refused.
        let refused = request(
            &daemon.socket,
            &format!("{{\"version\":{other},\"jobs\":[]}}"),
        );
        assert_eq!(refused["ok"], false, "{refused}");
        let retired = request(&daemon.socket, "{\"retire\":true}");
        assert_eq!(retired["ok"], true, "{retired}");
        assert_eq!(retired["health"]["retiring"], true, "{retired}");
        serving
            .join()
            .expect("the serve thread")
            .expect("the retired daemon exits");
    });
    assert!(!daemon.socket.exists());
}

#[test]
fn health_probes_do_not_keep_an_idle_daemon_alive() {
    let timeout = Duration::from_millis(300);
    let daemon = TestDaemon::bind();
    let started = Instant::now();
    std::thread::scope(|scope| {
        let serving = scope.spawn(|| daemon.serve(timeout));
        // Probe far more often than the idle timeout, for far longer than it.
        let ping = format!("{{\"version\":{BACKEND_DAEMON_PROTOCOL_VERSION},\"ping\":true}}");
        while started.elapsed() < Duration::from_secs(20) && !daemon.state.retiring() {
            // A retiring daemon unlinks its socket; a refused connect is fine.
            if let Ok(mut stream) = UnixStream::connect(&daemon.socket) {
                use std::io::{BufRead, Write};
                stream.write_all(ping.as_bytes()).expect("send");
                stream.write_all(b"\n").expect("send");
                let mut response = String::new();
                io::BufReader::new(stream)
                    .read_line(&mut response)
                    .expect("read");
                assert!(response.contains("\"pong\":true"), "{response}");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        serving
            .join()
            .expect("the serve thread")
            .expect("the probed daemon retires when idle");
    });
    assert!(daemon.state.retiring());
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "probes reset the idle clock: {:?}",
        started.elapsed()
    );
}

#[test]
fn the_next_wait_never_exceeds_the_watch_interval() {
    let watch = Duration::from_secs(5);
    let hour = Duration::from_secs(3600);
    assert_eq!(next_wait(None, None, watch), watch);
    assert_eq!(next_wait(None, Some(hour), watch), watch);
    assert_eq!(next_wait(Some(hour), Some(hour), watch), Duration::ZERO);
    assert_eq!(
        next_wait(
            Some(Duration::from_secs(1)),
            Some(Duration::from_secs(3)),
            watch
        ),
        Duration::from_secs(2)
    );
    assert_eq!(next_wait(Some(Duration::ZERO), None, watch), watch);
}

#[test]
fn a_live_connection_keeps_an_idle_daemon_serving() {
    let timeout = Duration::from_millis(200);
    let daemon = TestDaemon::bind();
    // A client that connected, did work and has not finished holds the daemon.
    let mut client = UnixStream::connect(&daemon.socket).expect("connect");
    let released = std::thread::scope(|scope| {
        let serving = scope.spawn(|| daemon.serve(timeout));
        let facts = exchange(&mut client, &syntax_facts_request("X = 1\n"));
        assert_eq!(facts["ok"], true, "{facts}");
        std::thread::sleep(timeout * 5 / 2);
        assert!(
            !daemon.state.retiring(),
            "a live connection must not be retired"
        );
        let released = Instant::now();
        drop(client);
        serving
            .join()
            .expect("the serve thread")
            .expect("the daemon retires once the client leaves");
        released
    });
    // The idle period starts when the last connection ends.
    assert!(released.elapsed() >= timeout);
    assert!(!daemon.socket.exists());
}
