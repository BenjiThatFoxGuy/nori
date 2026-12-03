//! Pipes to another program, each run by an action `<what>:<name>`; what each heard comes back as a
//! notice named `<what>`.

use nori_plugin_sdk::notices::{show, Tone};
use nori_plugin_sdk::pipes::Pipe;

use crate::lan::said;

/// The names it may open.
pub const PIPES: &[&str] = &["nori-test-*", "nori-exact"];

pub fn action(id: &str) {
    let Some((what, name)) = id.split_once(':') else { return };
    let heard = match what {
        // Says "ping" and says the answer.
        "pipe" => said(Pipe::connect(name, 2000), |p| said(p.write(b"ping"), |()| said(p.read(64, 5000), |b| String::from_utf8_lossy(&b).into_owned()))),
        // Waits for an answer that never comes.
        "pipe-quiet" => said(Pipe::connect(name, 2000), |p| said(p.read(64, 50), |b| format!("{} bytes", b.len()))),
        _ => return,
    };
    show(Tone::Info, what, &[heard]);
}
