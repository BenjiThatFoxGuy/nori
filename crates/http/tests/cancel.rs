//! A song let go while its request waits on a server that sends nothing more.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;

use nori_engine::{Loader, Waits};
use nori_http::Http;
use nori_player::pipeline::Patience;
use nori_testdir::STUCK;

#[derive(Debug, PartialEq)]
enum Heard {
    /// The server stopped sending.
    Holding,
    HungUp,
}

/// Answers with a head (when `answers`) and no body bytes, then holds until the client hangs up.
fn server(answers: bool, heard: Sender<Heard>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let (mut c, _) = listener.accept().unwrap();
        let mut got = Vec::new();
        let mut b = [0; 1];
        while !got.ends_with(b"\r\n\r\n") && c.read(&mut b).is_ok_and(|n| n > 0) {
            got.push(b[0]);
        }
        if answers {
            let _ = c.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000000\r\n\r\n");
        }
        let _ = heard.send(Heard::Holding);
        hold(c);
        let _ = heard.send(Heard::HungUp);
    });
    port
}

fn hold(mut c: TcpStream) {
    while c.read(&mut [0; 64]).is_ok_and(|n| n > 0) {}
}

#[test]
fn letting_a_song_go_ends_its_blocked_request_at_once() {
    for answers in [false, true] {
        let (heard_to, heard) = channel();
        let url = format!("http://127.0.0.1:{}/song", server(answers, heard_to));
        // No stall ends the request while the test waits: only letting the song go can.
        let waits = Waits { stall_ms: 10 * STUCK.as_millis() as u64, ..Waits::default() };
        let loader = Loader::start_within(&Arc::default(), Http::new(), url, [0; 5], None, None, None, None, waits, Patience::Full);
        assert_eq!(heard.recv_timeout(STUCK), Ok(Heard::Holding));
        // Whether the client's read has begun or not, letting go shuts its socket.
        drop(loader);
        assert_eq!(heard.recv_timeout(STUCK), Ok(Heard::HungUp), "answers: {answers}");
    }
}
