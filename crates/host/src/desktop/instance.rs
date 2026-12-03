//! One desktop app per data directory. The first launch holds a lock in the directory for its whole run
//! and listens on a loopback port; a later launch with the same directory asks it to show its window
//! and ends, before it opens anything there. No app runs on the directory without its lock: a launch
//! whose ask is not answered with the holder's proof that its window shows (the holder ending, its port
//! closed or taken by another program) waits for the lock to come free, and opens nothing if it does not.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, BufRead, BufReader, Read, Seek, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

/// Locked for the app's whole run; the system frees it when the process ends, however it ends.
const LOCK: &str = "desktop.lock";
/// The holder's port, process id, ask token and answer token. A launch locks it before it tries `LOCK`
/// and keeps it locked until it holds `LOCK` or gives up, so while one launch asks or waits, no other
/// reads the file or takes the directory.
const PORT: &str = "desktop.port";
/// How long a later launch waits for the running app to show its window, covering the app still
/// starting, and as long again for an app that is ending to end; the running app waits as long for a
/// connection's ask line.
const ANSWER_WAIT: Duration = Duration::from_secs(10);
/// Connections the running app reads asks from at once, each on a thread of its own; later ones are
/// hung up on.
const MOST_ASKING: usize = 8;
/// The running app's answer that its window shows, followed by its answer token. Nightlies before 1.3.0
/// read any first byte as this answer.
const SHOWN: &str = "shown";
/// The running app's answer that it is ending and shows no window.
const ENDING: &[u8] = b"ending\n";

/// What a launch found in its data directory.
pub enum Claim {
    /// This process is the directory's app until it ends.
    Held(Held),
    /// The app already running on the directory showed its window.
    Shown,
    /// The app running on the directory neither showed its window nor let the directory go.
    Unanswered,
}

/// The directory's app lock and the port later launches ask on.
pub struct Held {
    listener: TcpListener,
    /// What an ask carries.
    ask: String,
    /// What a `SHOWN` answer carries: never sent to a launch before it asks with `ask`, so another
    /// program on a stale port cannot say it.
    proof: String,
    /// How long a connection has to send its ask line.
    wait: Duration,
    /// Connections being read now, at most [`MOST_ASKING`].
    asking: Arc<AtomicUsize>,
    _lock: Locked,
}

/// A file this process locked. Dropped, it unlocks, which frees it at once: a process spawned meanwhile
/// holds a copy of the descriptor until its exec closes it, and a lock otherwise lasts while any copy is open.
struct Locked(File);

impl Drop for Locked {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// A later launch's ask to show the window. It waits for `answer`; dropped unanswered, as an app that is
/// ending drops it, it is told the app is ending.
pub struct Ask {
    stream: Option<TcpStream>,
    /// The `SHOWN` answer with its proof.
    shown: Arc<String>,
}

/// Takes `data` for this process, or asks the app that holds it to show its window.
pub fn claim(data: &Path) -> io::Result<Claim> {
    claim_waiting(data, ANSWER_WAIT, ANSWER_WAIT)
}

/// As [`claim`], a launch waiting `answer` for its answer and `end` for an app that did not show its
/// window to let the directory go; holding the directory, it gives each later launch `answer` to ask.
fn claim_waiting(data: &Path, answer: Duration, end: Duration) -> io::Result<Claim> {
    let port = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(data.join(PORT))?;
    port.lock()?;
    // Unlocked when this returns, however it returns.
    let mut port = Locked(port);
    let lock = OpenOptions::new().write(true).create(true).truncate(false).open(data.join(LOCK))?;
    let lock = match lock.try_lock() {
        Ok(()) => Locked(lock),
        Err(TryLockError::WouldBlock) => {
            let mut said = String::new();
            port.0.read_to_string(&mut said)?;
            match ask(&said, answer) {
                Asked::Shown => return Ok(Claim::Shown),
                Asked::Silent => return Ok(Claim::Unanswered),
                Asked::Gone => match lock_within(lock, end)? {
                    Some(lock) => lock,
                    None => return Ok(Claim::Unanswered),
                },
            }
        }
        Err(TryLockError::Error(e)) => return Err(e),
    };
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let (ask, proof) = (token(), token());
    port.0.set_len(0)?;
    port.0.rewind()?;
    write!(port.0, "{} {} {ask} {proof}", listener.local_addr()?.port(), std::process::id())?;
    Ok(Claim::Held(Held { listener, ask, proof, wait: answer, asking: Arc::default(), _lock: lock }))
}

/// What the holder of a directory answered an ask.
#[derive(Debug, PartialEq)]
enum Asked {
    /// Its window shows: it said so with its proof.
    Shown,
    /// Nothing within the wait: it runs on, busy.
    Silent,
    /// Anything else: it is ending, its port is closed, or another program has the port. The directory
    /// is free once its lock is.
    Gone,
}

/// Asks the holder that wrote `said` (its port file) to show its window.
fn ask(said: &str, wait: Duration) -> Asked {
    let mut parts = said.split(' ');
    let (Some(Ok(port)), Some(Ok(pid)), Some(ask)) = (parts.next().map(str::parse::<u16>), parts.next().map(str::parse::<u32>), parts.next()) else {
        return Asked::Gone;
    };
    // A nightly before 1.3.0 wrote no proof: it is asked, but its answer proves nothing.
    let shown = parts.next().map(|proof| format!("{SHOWN} {proof}\n"));
    allow_foreground(pid);
    let answer = || -> io::Result<Vec<u8>> {
        let mut stream = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), wait)?;
        stream.set_read_timeout(Some(wait))?;
        stream.write_all(format!("show {ask}\n").as_bytes())?;
        let mut said = Vec::new();
        let most = shown.as_ref().map_or(0, String::len).max(ENDING.len());
        BufReader::new(stream).take(most as u64).read_until(b'\n', &mut said)?;
        Ok(said)
    };
    match answer() {
        Ok(said) if shown.as_ref().is_some_and(|shown| said == shown.as_bytes()) => Asked::Shown,
        Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => Asked::Silent,
        _ => Asked::Gone,
    }
}

/// `lock`, taken once the app holding it lets it go, within `wait`; None if it still holds it then. A
/// thread waits in a blocking lock; given up on, it unlocks the file once it gets it.
fn lock_within(lock: File, wait: Duration) -> io::Result<Option<Locked>> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new().name("nori-instance-wait".into()).spawn(move || {
        let _ = tx.send(lock.lock().map(|()| Locked(lock)));
    })?;
    match rx.recv_timeout(wait) {
        Ok(locked) => locked.map(Some),
        Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(io::Error::other("the wait for the lock ended")),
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
    /// is read on a thread of its own, up to [`MOST_ASKING`] at once, so one that stays silent holds up
    /// no other launch. The lock stays with `self`.
    pub fn serve(&self, show: impl Fn(Ask) + Send + 'static) {
        let listener = match self.listener.try_clone() {
            Ok(l) => l,
            Err(e) => return nori_core::alog::info(&format!("desktop: later launches cannot reach this one: {e}")),
        };
        let line = Arc::new(format!("show {}", self.ask));
        let shown = Arc::new(format!("{SHOWN} {}\n", self.proof));
        let (show, wait, asking) = (Arc::new(parking_lot::Mutex::new(show)), self.wait, self.asking.clone());
        crate::spawn("nori-instance", move || {
            for stream in listener.incoming() {
                match stream {
                    Ok(stream) => {
                        // Over the cap, hung up on at once: that launch waits for the lock.
                        let Some(reading) = Reading::of(&asking) else { continue };
                        let (line, shown, show) = (line.clone(), shown.clone(), show.clone());
                        crate::spawn("nori-instance-ask", move || {
                            let _reading = reading;
                            if asked(&stream, &line, wait) {
                                nori_core::alog::info("desktop: another launch asked to show the window");
                                (show.lock())(Ask { stream: Some(stream), shown });
                            }
                        });
                    }
                    Err(e) => return nori_core::alog::info(&format!("desktop: later launches cannot reach this one: {e}")),
                }
            }
        });
    }
}

/// One of [`Held::asking`], counted while it lives.
struct Reading(Arc<AtomicUsize>);

impl Reading {
    /// A connection read from now on; None when [`MOST_ASKING`] are.
    fn of(asking: &Arc<AtomicUsize>) -> Option<Reading> {
        let reading = Reading(asking.clone());
        // Over the cap, the guard dropped takes its count back.
        (asking.fetch_add(1, Ordering::AcqRel) < MOST_ASKING).then_some(reading)
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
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
        let shown = self.shown.clone();
        self.tell(shown.as_bytes());
    }

    fn tell(&mut self, answer: &[u8]) {
        if let Some(mut stream) = self.stream.take() {
            let _ = stream.write_all(answer);
        }
    }
}

impl Drop for Ask {
    fn drop(&mut self) {
        self.tell(ENDING);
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
        claim_waiting(data, nori_testdir::STUCK, nori_testdir::STUCK)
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
            Claim::Unanswered => "unanswered",
        }
    }

    /// The port and token the holder of `data` wrote.
    fn written(data: &Path) -> (u16, String) {
        let said = std::fs::read_to_string(data.join(PORT)).unwrap();
        let parts: Vec<&str> = said.split(' ').collect();
        (parts[0].parse().unwrap(), parts[2].to_string())
    }

    /// Waits until `h` reads `connections`, which its accepting thread makes so.
    fn reading(h: &Held, connections: usize) {
        let until = std::time::Instant::now() + nori_testdir::STUCK;
        while h.asking.load(Ordering::Acquire) != connections {
            assert!(std::time::Instant::now() < until, "{connections} connections read");
            std::thread::yield_now();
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

    /// A launch on `data` that waits `end` for an app that is ending to end.
    fn launch_ending_within(data: &Path, end: Duration) -> io::Result<Claim> {
        claim_waiting(data, nori_testdir::STUCK, end)
    }

    /// A launch on `data` from a thread of its own; holding the directory, it answers every ask.
    fn launching(data: &Arc<nori_testdir::TempDir>) -> std::thread::JoinHandle<(Claim, Option<mpsc::Receiver<()>>)> {
        let data = data.clone();
        std::thread::spawn(move || {
            let claim = launch(&data).unwrap();
            let asks = if let Claim::Held(h) = &claim { Some(answering(h)) } else { None };
            (claim, asks)
        })
    }

    /// The app ends while a second launch, told so, waits; a third arrives meanwhile. The second takes the
    /// directory once the first has let it go, and shows its window to the third.
    #[test]
    fn a_launch_told_the_app_ends_takes_the_directory_once_it_has() {
        let data = Arc::new(nori_testdir::TempDir::new("instance"));
        let first = held(&data);
        let (tx, told) = mpsc::channel();
        first.serve(move |ask| {
            drop(ask);
            let _ = tx.send(());
        });
        let second = launching(&data);
        told.recv_timeout(nori_testdir::STUCK).unwrap();
        let third = launching(&data);
        drop(first);
        let (second, asks) = second.join().unwrap();
        let (third, _) = third.join().unwrap();
        assert_eq!([outcome(Ok(second)), outcome(Ok(third))], ["held", "shown"]);
        assert_eq!(asks.unwrap().try_iter().count(), 1);
    }

    /// An app that says it ends but runs on keeps the directory: the launch it told opens nothing.
    #[test]
    fn a_launch_told_the_app_ends_opens_nothing_while_it_runs_on() {
        let data = nori_testdir::TempDir::new("instance");
        let first = held(&data);
        first.serve(drop);
        assert_eq!(outcome(launch_ending_within(&data, Duration::from_millis(200))), "unanswered");
    }

    /// A holder whose port has closed holds the directory until it has ended.
    #[test]
    fn a_holder_whose_port_closed_keeps_the_directory_until_it_ends() {
        let data = nori_testdir::TempDir::new("instance");
        let Held { listener, _lock, .. } = held(&data);
        drop(listener);
        assert_eq!(outcome(launch_ending_within(&data, Duration::from_millis(200))), "unanswered");
        drop(_lock);
        assert_eq!(outcome(launch(&data)), "held");
    }

    /// The port file names a port another program listens on now: whatever it says, the launch takes the
    /// directory only once its holder has let it go.
    #[test]
    fn a_stranger_on_the_port_decides_nothing() {
        let says: [fn(&str) -> Vec<u8>; 4] = [
            // A running nightly's answer, and any program's newline.
            |_| b"\n".to_vec(),
            |_| b"e".to_vec(),
            |ask| ask.as_bytes().to_vec(),
            |_| Vec::new(),
        ];
        for (case, say) in says.into_iter().enumerate() {
            let data = Arc::new(nori_testdir::TempDir::new("instance"));
            let first = held(&data);
            let stranger = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let written = std::fs::read_to_string(data.join(PORT)).unwrap();
            let rest = written.split_once(' ').unwrap().1;
            std::fs::write(data.join(PORT), format!("{} {rest}", stranger.local_addr().unwrap().port())).unwrap();
            let launch = launching(&data);
            let (mut stream, _) = stranger.accept().unwrap();
            let mut ask = String::new();
            BufReader::new(&stream).read_line(&mut ask).unwrap();
            stream.write_all(&say(&ask)).unwrap();
            drop(stream);
            drop(first);
            assert_eq!(outcome(Ok(launch.join().unwrap().0)), "held", "case {case}");
        }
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
        assert_eq!(outcome(claim_waiting(&data, Duration::from_millis(200), nori_testdir::STUCK)), "unanswered");
    }

    /// A launch that asks only after the running app took its connection is answered.
    #[test]
    fn a_launch_slow_to_ask_is_answered() {
        let data = nori_testdir::TempDir::new("instance");
        let first = held(&data);
        let asks = answering(&first);
        let (port, token) = written(&data);
        let mut launch = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        reading(&first, 1);
        launch.write_all(format!("show {token}\n").as_bytes()).unwrap();
        launch.set_read_timeout(Some(nori_testdir::STUCK)).unwrap();
        let mut said = String::new();
        BufReader::new(launch).read_line(&mut said).unwrap();
        assert_eq!(said, format!("{SHOWN} {}\n", first.proof), "answered");
        assert_eq!(asks.try_iter().count(), 1);
    }

    /// Connections past the cap are hung up on at once, and a launch among them opens nothing while the
    /// app runs; once they
    /// go, launches are answered again.
    #[test]
    fn asks_past_the_cap_are_hung_up_on() {
        let data = nori_testdir::TempDir::new("instance");
        let first = held(&data);
        let asks = answering(&first);
        let (port, _) = written(&data);
        let silent: Vec<_> = (0..MOST_ASKING).map(|_| TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap()).collect();
        reading(&first, MOST_ASKING);
        assert_eq!(outcome(launch_ending_within(&data, Duration::from_millis(200))), "unanswered");
        drop(silent);
        reading(&first, 0);
        assert_eq!(outcome(launch(&data)), "shown");
        assert_eq!(asks.try_iter().count(), 1);
    }

    #[test]
    fn an_ask_without_the_token_is_ignored() {
        let data = nori_testdir::TempDir::new("instance");
        let first = held(&data);
        let asks = answering(&first);
        let (port, _) = written(&data);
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
        let (port, _) = written(&data);
        let _silent = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        assert_eq!(outcome(launch(&data)), "shown");
        assert_eq!(asks.try_iter().count(), 1);
    }
}
