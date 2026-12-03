//! Pipes over the test plugin (fixture/src/pipes.rs): the Unix sockets of other programs, by the names
//! its manifest lists, in the folders the host looks in. Windows' named pipes are checked in pipes.rs.
#![cfg(unix)]

use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use nori_plugins::testing::{fixture, FIXTURE as ID};
use nori_plugins::{Plugins, Side, Value};

/// Looks for pipes in `folders`, and notes the notices.
struct Session {
    folders: Vec<PathBuf>,
    notices: Mutex<Vec<(String, Vec<String>)>>,
}

impl Side for Session {
    fn stored(&self, _: &str) -> Option<Value> {
        None
    }
    fn effective(&self, _: &str) -> Option<Value> {
        None
    }
    fn laid(&self, _: &str) {}
    fn status(&self, _: &str, _: &str, _: &str, _: &[String]) {}
    fn shown(&self, _: &str, _: &str, _: bool, _: bool) {}
    fn notice(&self, _: &str, _: bool, words: &str, args: &[String]) {
        self.notices.lock().unwrap().push((words.to_string(), args.to_vec()));
    }
    fn pipe_folders(&self) -> Vec<PathBuf> {
        self.folders.clone()
    }
}

/// How a test program answers on its socket.
#[derive(Clone, Copy)]
enum Answer {
    /// Reads "ping", writes this.
    Says(&'static str),
    /// Reads "ping" and closes.
    Closes,
    /// Keeps each connection open and says nothing.
    Quiet,
}

/// A program listening at `path`.
fn program(path: &Path, answer: Answer) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let listener = UnixListener::bind(path).unwrap();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let mut ping = [0; 4];
            match answer {
                Answer::Says(words) if conn.read_exact(&mut ping).is_ok() && &ping == b"ping" => conn.write_all(words.as_bytes()).unwrap(),
                Answer::Closes => drop(conn.read_exact(&mut ping)),
                _ => held.push(conn),
            }
        }
    });
}

/// Runs `<what>:<name>` and waits for it; what it said.
fn act(plugins: &Plugins, session: &Session, what: &str, name: &str) -> String {
    plugins.act(ID.into(), format!("{what}:{name}"));
    let w = plugins.worker(ID).unwrap();
    assert_eq!(nori_tasks::block_on(w.call(|_, _| Ok(1))), Some(1));
    let notices = session.notices.lock().unwrap();
    notices.iter().rev().find(|(w, _)| w == what).map(|(_, a)| a[0].clone()).unwrap_or_else(|| panic!("{what}:{name} said nothing"))
}

#[test]
fn a_plugin_opens_only_the_pipes_its_manifest_names_where_programs_keep_them() {
    // Short names: a socket's path takes at most 104 bytes on macOS.
    let dir = nori_testdir::TempDir::new("pp");
    let (run, tmp) = (dir.join("r"), dir.join("t"));
    program(&tmp.join("nori-test-1"), Answer::Says("later folder"));
    program(&run.join("nori-test-2"), Answer::Says("first folder"));
    program(&tmp.join("nori-test-2"), Answer::Says("second folder"));
    program(&run.join("app/org.x/nori-test-3"), Answer::Says("flatpak"));
    program(&run.join("snap.x/nori-exact"), Answer::Says("snap"));
    program(&run.join("nori-test-4"), Answer::Closes);
    program(&run.join("nori-test-q"), Answer::Quiet);
    program(&run.join("other-ipc-0"), Answer::Says("not listed"));
    let session = Arc::new(Session { folders: vec![run.clone(), tmp], notices: Mutex::default() });
    let plugins = Plugins::open(dir.join("plugins"), session.clone());
    plugins.install(&fixture("")).unwrap();
    plugins.turn(ID.into(), true);

    let absolute = run.join("nori-test-2");
    for (name, heard) in [
        ("nori-test-1", "later folder"),
        ("nori-test-2", "first folder"),
        ("nori-test-3", "flatpak"),
        ("nori-exact", "snap"),
        ("nori-test-4", ""),
        ("nori-test-9", "ErrorKind::NotFound"),
        ("other-ipc-0", "ErrorKind::Refused"),
        ("nori-test-../other-ipc-0", "ErrorKind::Refused"),
        ("app/org.x/nori-test-3", "ErrorKind::Refused"),
        (absolute.to_str().unwrap(), "ErrorKind::Refused"),
        ("nori-test-*", "ErrorKind::Refused"),
    ] {
        assert_eq!(act(&plugins, &session, "pipe", name), heard, "{name}");
    }
    assert_eq!(act(&plugins, &session, "pipe-quiet", "nori-test-q"), "ErrorKind::Timeout", "a read waits only as long as asked");
}
