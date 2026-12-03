//! One desktop app per data directory. The first launch holds a lock in the directory for its whole run
//! and listens on a loopback port; a later launch with the same directory asks it to show its window
//! and ends, before it opens anything there.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// Locked for the app's whole run; the system frees it when the process ends, however it ends.
const LOCK: &str = "desktop.lock";
/// The holder's port, process id and token. Every launch locks it before it tries `LOCK`, and the holder
/// keeps it locked until it is written, so a later launch never reads it half written.
const PORT: &str = "desktop.port";
/// How long a later launch waits for the running app to show its window, covering the app still
/// starting; the running app waits as long for a connection's ask line.
const ANSWER_WAIT: Duration = Duration::from_secs(10);

/// What a launch found in its data directory.
pub enum Claim {
    /// This process is the directory's app until it ends.
    Held(Held),
    /// The app already running on the directory showed its window.
    Shown,
    /// The app already running on the directory is ending and shows no window.
    Ending,
    /// The app already running on the directory did not answer.
    Unanswered,
}

/// The directory's app lock and the port later launches ask on.
pub struct Held {
    listener: TcpListener,
    token: String,
    /// How long a connection has to send its ask line.
    wait: Duration,
    _lock: DirectoryLock,
}

/// `LOCK`, locked. Dropped, it unlocks, which frees the directory at once: a process spawned meanwhile
/// holds a copy of the descriptor until its exec closes it, and a lock otherwise lasts while any copy is open.
struct DirectoryLock(File);

impl Drop for DirectoryLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// A later launch's ask to show the window. It waits for `answer`; dropped unanswered, as an app that is
/// ending drops it, it is told the app is ending.
pub struct Ask(TcpStream);

/// Takes `data` for this process, or asks the app that holds it to show its window.
pub fn claim(data: &Path) -> io::Result<Claim> {
    claim_waiting(data, ANSWER_WAIT)
}

/// As [`claim`], a launch waiting `wait` for its answer and, holding the directory, giving each later
/// launch as long to ask.
fn claim_waiting(data: &Path, wait: Duration) -> io::Result<Claim> {
    let mut port = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(data.join(PORT))?;
    port.lock()?;
    let lock = OpenOptions::new().write(true).create(true).truncate(false).open(data.join(LOCK))?;
    match lock.try_lock() {
        Ok(()) => {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
            let token = token();
            port.set_len(0)?;
            write!(port, "{} {} {token}", listener.local_addr()?.port(), std::process::id())?;
            port.unlock()?;
            Ok(Claim::Held(Held { listener, token, wait, _lock: DirectoryLock(lock) }))
        }
        Err(TryLockError::WouldBlock) => {
            let mut said = String::new();
            port.read_to_string(&mut said)?;
            port.unlock()?;
            Ok(ask(&said, wait))
        }
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// Asks the holder that wrote `said` (its port file) to show its window.
fn ask(said: &str, wait: Duration) -> Claim {
    let mut parts = said.split(' ');
    let (Some(Ok(port)), Some(Ok(pid)), Some(token)) = (parts.next().map(str::parse::<u16>), parts.next().map(str::parse::<u32>), parts.next()) else {
        return Claim::Unanswered;
    };
    allow_foreground(pid);
    let answer = || -> io::Result<usize> {
        let mut stream = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), wait)?;
        stream.set_read_timeout(Some(wait))?;
        stream.write_all(format!("show {token}\n").as_bytes())?;
        stream.read(&mut [0])
    };
    use io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionRefused, ConnectionReset};
    match answer() {
        Ok(1) => Claim::Shown,
        // Hung up on, or its port closed: the app holds the directory only until it has ended.
        Ok(_) => Claim::Ending,
        Err(e) if matches!(e.kind(), BrokenPipe | ConnectionAborted | ConnectionRefused | ConnectionReset) => Claim::Ending,
        Err(_) => Claim::Unanswered,
    }
}

/// Lets the running app take the foreground: this launch, started by the user, may; a process in the
/// background may not.
#[cfg(windows)]
fn allow_foreground(pid: u32) {
    // SAFETY: takes a process id and touches no memory of ours.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(pid) };
}

#[cfg(not(windows))]
fn allow_foreground(_: u32) {}

/// A random 64-bit value as hex: an ask must carry it, so only who can read the port file asks.
fn token() -> String {
    use std::hash::{BuildHasher, Hasher};
    format!("{:016x}", std::collections::hash_map::RandomState::new().build_hasher().finish())
}

impl Held {
    /// Hands each later launch's ask to `show`, from a thread that waits in `accept`. Each connection
    /// is read on a thread of its own, so one that stays silent holds up no other launch. The lock stays
    /// with `self`.
    pub fn serve(&self, show: impl Fn(Ask) + Send + 'static) {
        let listener = match self.listener.try_clone() {
            Ok(l) => l,
            Err(e) => return nori_core::alog::info(&format!("desktop: later launches cannot reach this one: {e}")),
        };
        let token = Arc::new(format!("show {}", self.token));
        let (show, wait) = (Arc::new(parking_lot::Mutex::new(show)), self.wait);
        crate::spawn("nori-instance", move || {
            for stream in listener.incoming() {
                match stream {
                    Ok(stream) => {
                        let (token, show) = (token.clone(), show.clone());
                        crate::spawn("nori-instance-ask", move || {
                            if asked(&stream, &token, wait) {
                                nori_core::alog::info("desktop: another launch asked to show the window");
                                (show.lock())(Ask(stream));
                            }
                        });
                    }
                    Err(e) => return nori_core::alog::info(&format!("desktop: later launches cannot reach this one: {e}")),
                }
            }
        });
    }
}

/// Whether `stream` says `line` within `wait`.
fn asked(stream: &TcpStream, line: &str, wait: Duration) -> bool {
    let mut said = String::new();
    let read = stream.set_read_timeout(Some(wait)).and_then(|()| BufReader::new(stream).take(line.len() as u64 + 1).read_line(&mut said));
    read.is_ok() && said.trim_end() == line
}

impl Ask {
    /// Tells the launch that asked that the window shows, so it ends.
    pub fn answer(mut self) {
        let _ = self.0.write_all(b"\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::sync::Barrier;

    /// A launch on `data` that waits for its answer, and as holder for each ask, as long as a busy
    /// machine may take.
    fn launch(data: &Path) -> io::Result<Claim> {
        claim_waiting(data, nori_testdir::STUCK)
    }

    fn held(data: &Path) -> Held {
        match launch(data).unwrap() {
            Claim::Held(h) => h,
            other => panic!("another app holds {}: {}", data.display(), outcome(Ok(other))),
        }
    }

    fn outcome(c: io::Result<Claim>) -> &'static str {
        match c.unwrap() {
            Claim::Held(_) => "held",
            Claim::Shown => "shown",
            Claim::Ending => "ending",
            Claim::Unanswered => "unanswered",
        }
    }

    /// Serves `h`, answering every ask and counting them on the returned channel.
    fn answering(h: &Held) -> mpsc::Receiver<()> {
        let (tx, rx) = mpsc::channel();
        h.serve(move |ask| {
            let _ = tx.send(());
            ask.answer();
        });
        rx
    }

    #[test]
    fn a_second_launch_shows_the_first() {
        let data = nori_testdir::TempDir::new("instance");
        let first = held(&data);
        let asks = answering(&first);
        assert_eq!(outcome(launch(&data)), "shown");
        assert_eq!(asks.try_iter().count(), 1);
    }

    #[test]
    fn another_directory_is_its_own() {
        let (a, b) = (nori_testdir::TempDir::new("instance"), nori_testdir::TempDir::new("instance"));
        let _first = held(&a);
        assert_eq!(outcome(launch(&b)), "held");
    }

    #[test]
    fn the_holder_gone_frees_the_directory() {
        let data = nori_testdir::TempDir::new("instance");
        let first = held(&data);
        // A process spawned meanwhile holds a copy of the lock's descriptor until its exec closes it.
        #[cfg(unix)]
        let _spawned = first._lock.0.try_clone().unwrap();
        drop(first);
        let second = held(&data);
        let asks = answering(&second);
        // The ask reaches the new holder's port, not the old one's.
        assert_eq!(outcome(launch(&data)), "shown");
        assert_eq!(asks.try_iter().count(), 1);
    }

    #[test]
    fn launches_at_once_give_one_holder() {
        let data = Arc::new(nori_testdir::TempDir::new("instance"));
        let start = Arc::new(Barrier::new(8));
        let launches: Vec<_> = (0..8)
            .map(|_| {
                let (data, start) = (data.clone(), start.clone());
                std::thread::spawn(move || {
                    start.wait();
                    let claim = launch(&data).unwrap();
                    if let Claim::Held(h) = &claim {
                        drop(answering(h));
                    }
                    claim
                })
            })
            .collect();
        // Every claim is kept until all have ended: a holder dropped early would free the directory.
        let claims: Vec<_> = launches.into_iter().map(|l| l.join().unwrap()).collect();
        let mut outcomes: Vec<_> = claims.into_iter().map(|c| outcome(Ok(c))).collect();
        outcomes.sort();
        assert_eq!(outcomes, ["held", "shown", "shown", "shown", "shown", "shown", "shown", "shown"]);
    }

    #[test]
    fn a_holder_that_does_not_answer_keeps_the_directory() {
        let data = nori_testdir::TempDir::new("instance");
        let _first = held(&data);
        assert_eq!(outcome(claim_waiting(&data, Duration::from_millis(200))), "unanswered");
    }

    #[test]
    fn a_holder_that_is_ending_says_so() {
        let data = nori_testdir::TempDir::new("instance");
        let first = held(&data);
        // An app whose window is gone drops the asks it still gets.
        let (tx, dropped) = mpsc::channel();
        first.serve(move |ask| {
            let _ = tx.send(());
            drop(ask);
        });
        assert_eq!(outcome(launch(&data)), "ending");
        assert_eq!(dropped.try_iter().count(), 1);
    }

    #[test]
    fn a_holder_whose_port_is_closed_is_ending() {
        let data = nori_testdir::TempDir::new("instance");
        let Held { listener, _lock, .. } = held(&data);
        drop(listener);
        assert_eq!(outcome(launch(&data)), "ending");
    }

    /// A launch that is slow to send its ask after connecting is still answered, not told the app is
    /// ending.
    #[test]
    fn a_launch_slow_to_ask_is_answered() {
        let data = nori_testdir::TempDir::new("instance");
        let first = held(&data);
        let asks = answering(&first);
        let said = std::fs::read_to_string(data.join(PORT)).unwrap();
        let mut parts = said.split(' ');
        let port = parts.next().unwrap().parse::<u16>().unwrap();
        let token = parts.nth(1).unwrap();
        let mut launch = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        // The holder waits for the ask as long as a launch waits for its answer: nothing ends the
        // connection meanwhile.
        launch.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let kind = launch.read(&mut [0]).map_err(|e| e.kind());
        assert!(matches!(kind, Err(io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)), "hung up on before it asked: {kind:?}");
        launch.write_all(format!("show {token}\n").as_bytes()).unwrap();
        launch.set_read_timeout(Some(nori_testdir::STUCK)).unwrap();
        assert_eq!(launch.read(&mut [0]).unwrap(), 1, "answered");
        assert_eq!(asks.try_iter().count(), 1);
    }

    #[test]
    fn an_ask_without_the_token_is_ignored() {
        let data = nori_testdir::TempDir::new("instance");
        let first = held(&data);
        let asks = answering(&first);
        let port = std::fs::read_to_string(data.join(PORT)).unwrap().split(' ').next().unwrap().parse::<u16>().unwrap();
        let mut stranger = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        stranger.write_all(b"show 0000000000000000\n").unwrap();
        assert_eq!(outcome(launch(&data)), "shown");
        assert_eq!(asks.try_iter().count(), 1);
        stranger.set_read_timeout(Some(nori_testdir::STUCK)).unwrap();
        assert_eq!(stranger.read(&mut [0]).unwrap(), 0, "the stranger is hung up on");
    }

    /// A connection that never asks holds up no later launch.
    #[test]
    fn a_silent_connection_holds_up_no_launch() {
        let data = nori_testdir::TempDir::new("instance");
        let first = held(&data);
        let asks = answering(&first);
        let port = std::fs::read_to_string(data.join(PORT)).unwrap().split(' ').next().unwrap().parse::<u16>().unwrap();
        let _silent = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        assert_eq!(outcome(launch(&data)), "shown");
        assert_eq!(asks.try_iter().count(), 1);
    }
}
