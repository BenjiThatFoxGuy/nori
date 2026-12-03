//! Pipes for plugins: another program on this computer, by a name the manifest's `pipes` lists. On
//! Windows a named pipe, `\\.\pipe\<name>`. On Linux and macOS a Unix stream socket of that name in the
//! folders other programs put theirs ([`folders`]), or in a Flatpak app's (`app/<id>/`) or a Snap's
//! (`snap.<name>/`) own folder there, where a sandboxed program (Discord's Flatpak) keeps it. None on
//! Android, where another app's socket is out of reach. Blocking, on the plugin's own thread.

use std::io::ErrorKind;
use std::path::PathBuf;

use wasmtime::component::Resource;

use crate::runtime::nori::plugin::pipes;
use crate::runtime::{types, Host};
use crate::sockets::{error, table, wait};

/// The most bytes one read returns.
const READ_MOST: u32 = 64 << 10;

pub struct Pipe(platform::Stream);

/// Where other programs put their sockets, in the order they look: `$XDG_RUNTIME_DIR`, `$TMPDIR`,
/// `$TMP`, `$TEMP`, then `/tmp`.
pub(crate) fn folders() -> Vec<PathBuf> {
    let set = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"].iter().filter_map(std::env::var_os).filter(|v| !v.is_empty());
    let mut out: Vec<PathBuf> = Vec::new();
    for folder in set.map(PathBuf::from).chain([PathBuf::from("/tmp")]) {
        if !out.contains(&folder) {
            out.push(folder);
        }
    }
    out
}

fn failed(e: std::io::Error) -> types::Error {
    match e.kind() {
        ErrorKind::NotFound => error(types::ErrorKind::NotFound, "no such pipe"),
        ErrorKind::Unsupported => error(types::ErrorKind::Unsupported, "no pipes on this platform"),
        _ => crate::sockets::failed(e),
    }
}

impl pipes::Host for Host {}

impl pipes::HostPipe for Host {
    fn connect(&mut self, name: String, timeout_ms: u32) -> Result<Resource<Pipe>, types::Error> {
        if !self.manifest.opens(&name) {
            return Err(error(types::ErrorKind::Refused, format!("{name:?} is not among its pipes")));
        }
        let folders = self.side.pipe_folders();
        let stream = self.mark.waiting(|| platform::connect(&name, &folders, wait(timeout_ms))).map_err(failed)?;
        self.table.push(Pipe(stream)).map_err(table)
    }

    fn read(&mut self, p: Resource<Pipe>, max: u32, timeout_ms: u32) -> Result<Vec<u8>, types::Error> {
        let mark = self.mark.clone();
        let pipe = self.table.get_mut(&p).map_err(table)?;
        let mut got = vec![0; max.min(READ_MOST) as usize];
        let n = mark.waiting(|| pipe.0.read(&mut got, wait(timeout_ms))).map_err(failed)?;
        got.truncate(n);
        Ok(got)
    }

    fn write(&mut self, p: Resource<Pipe>, bytes: Vec<u8>) -> Result<(), types::Error> {
        self.table.get_mut(&p).map_err(table)?.0.write(&bytes).map_err(failed)
    }

    fn drop(&mut self, p: Resource<Pipe>) -> wasmtime::Result<()> {
        self.table.delete(p)?;
        Ok(())
    }
}

#[cfg(all(unix, not(target_os = "android")))]
mod platform {
    use std::io::{self, ErrorKind, Read, Write};
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    pub struct Stream(UnixStream);

    /// The socket `name` at the first of its places in `folders` that takes it.
    pub fn connect(name: &str, folders: &[PathBuf], wait: Duration) -> io::Result<Stream> {
        let mut last = io::Error::from(ErrorKind::NotFound);
        for path in folders.iter().flat_map(|f| places(f, name)) {
            match open(&path, wait) {
                Ok(s) => return Ok(Stream(s)),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Where `name` is in `folder`: in it, then in each Flatpak app's folder, then each Snap's.
    fn places(folder: &Path, name: &str) -> Vec<PathBuf> {
        let within = |dir: &Path, keep: fn(&str) -> bool| {
            let mut found: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| keep(&e.file_name().to_string_lossy())).map(|e| e.path().join(name)).collect();
            found.sort();
            found
        };
        let mut out = vec![folder.join(name)];
        out.extend(within(&folder.join("app"), |_| true));
        out.extend(within(folder, |n| n.starts_with("snap.")));
        out.retain(|p| p.exists());
        out
    }

    fn open(path: &Path, wait: Duration) -> io::Result<UnixStream> {
        use socket2::{Domain, SockAddr, Socket, Type};
        let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
        socket.connect_timeout(&SockAddr::unix(path)?, wait)?;
        Ok(UnixStream::from(std::os::fd::OwnedFd::from(socket)))
    }

    impl Stream {
        /// Up to `buf`'s length; 0 at the end of the stream.
        pub fn read(&mut self, buf: &mut [u8], wait: Duration) -> io::Result<usize> {
            self.0.set_read_timeout(Some(wait))?;
            self.0.read(buf)
        }

        pub fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
            self.0.write_all(bytes)
        }
    }
}

#[cfg(target_os = "android")]
mod platform {
    use std::io;
    use std::path::PathBuf;
    use std::time::Duration;

    /// None opens: another app's socket is out of reach on Android.
    pub enum Stream {}

    pub fn connect(_: &str, _: &[PathBuf], _: Duration) -> io::Result<Stream> {
        Err(io::ErrorKind::Unsupported.into())
    }

    impl Stream {
        pub fn read(&mut self, _: &mut [u8], _: Duration) -> io::Result<usize> {
            match *self {}
        }

        pub fn write(&mut self, _: &[u8]) -> io::Result<()> {
            match *self {}
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::fs::{File, OpenOptions};
    use std::io::{self, ErrorKind};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{GetLastError, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_MORE_DATA, ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, HANDLE, WAIT_TIMEOUT};
    use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, SECURITY_IDENTIFICATION};
    use windows_sys::Win32::System::Pipes::WaitNamedPipeW;
    use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

    /// A named pipe opened for overlapped I/O, which a read can wait on with a timeout, and the event its
    /// reads and writes signal.
    pub struct Stream {
        pipe: File,
        done: OwnedHandle,
    }

    /// `\\.\pipe\<name>`, waiting up to `wait` while each of its instances is taken.
    pub fn connect(name: &str, _: &[PathBuf], wait: Duration) -> io::Result<Stream> {
        let path = format!(r"\\.\pipe\{name}");
        let wide: Vec<u16> = std::ffi::OsStr::new(&path).encode_wide().chain([0]).collect();
        let until = Instant::now() + wait;
        let pipe = loop {
            // Identification only: the program at the other end can't act as this user.
            match OpenOptions::new().read(true).write(true).custom_flags(FILE_FLAG_OVERLAPPED).security_qos_flags(SECURITY_IDENTIFICATION).open(&path) {
                Ok(pipe) => break pipe,
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                    // 0 would be the pipe's default wait, and u32::MAX forever.
                    let left = until.saturating_duration_since(Instant::now()).as_millis().min(u32::MAX as u128 - 1) as u32;
                    if left == 0 {
                        return Err(ErrorKind::TimedOut.into());
                    }
                    // SAFETY: `wide` is a NUL-terminated UTF-16 string.
                    if unsafe { WaitNamedPipeW(wide.as_ptr(), left) } == 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                Err(e) => return Err(e),
            }
        };
        // SAFETY: no security attributes and no name; a manual-reset event, as overlapped I/O wants.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: just made, and owned by nothing else.
        Ok(Stream { pipe, done: unsafe { OwnedHandle::from_raw_handle(event) } })
    }

    fn millis(wait: Duration) -> u32 {
        wait.as_millis().min(u32::MAX as u128 - 1) as u32
    }

    impl Stream {
        fn handle(&self) -> HANDLE {
            self.pipe.as_raw_handle()
        }

        fn overlapped(&self) -> OVERLAPPED {
            // SAFETY: OVERLAPPED is plain data, all zeros before an I/O starts.
            let mut o: OVERLAPPED = unsafe { std::mem::zeroed() };
            o.hEvent = self.done.as_raw_handle();
            o
        }

        /// The bytes the I/O of `o` moved, once it is over.
        fn finished(&self, o: &OVERLAPPED) -> io::Result<usize> {
            let mut n = 0u32;
            // SAFETY: `o` started an I/O on this handle; this waits for its end.
            if unsafe { GetOverlappedResult(self.handle(), o, &mut n, 1) } == 0 {
                // SAFETY: reads this thread's last error.
                let e = unsafe { GetLastError() };
                // A message longer than the buffer (a message-mode pipe): the rest comes with the next read.
                if e != ERROR_MORE_DATA {
                    return Err(io::Error::from_raw_os_error(e as i32));
                }
            }
            Ok(n as usize)
        }

        /// Whether the call that began an I/O, answering `began`, began it: done, or on its way.
        fn started(began: i32) -> io::Result<()> {
            if began != 0 {
                return Ok(());
            }
            // SAFETY: reads this thread's last error.
            match unsafe { GetLastError() } {
                ERROR_IO_PENDING | ERROR_MORE_DATA => Ok(()),
                e => Err(io::Error::from_raw_os_error(e as i32)),
            }
        }

        /// Up to `buf`'s length; 0 at the end of the stream.
        pub fn read(&mut self, buf: &mut [u8], wait: Duration) -> io::Result<usize> {
            let mut o = self.overlapped();
            let len = buf.len().min(u32::MAX as usize) as u32;
            // SAFETY: `buf` and `o` outlive the read: it is over, or cancelled and waited for, before this returns.
            let began = unsafe { ReadFile(self.handle(), buf.as_mut_ptr(), len, std::ptr::null_mut(), &mut o) };
            let read = Self::started(began).and_then(|()| {
                // SAFETY: the event belongs to this pipe.
                if unsafe { WaitForSingleObject(self.done.as_raw_handle(), millis(wait)) } != WAIT_TIMEOUT {
                    return self.finished(&o);
                }
                // SAFETY: cancels only this read, which `finished` then waits out.
                unsafe { CancelIoEx(self.handle(), &o) };
                match self.finished(&o) {
                    Err(e) if e.raw_os_error() == Some(ERROR_OPERATION_ABORTED as i32) => Err(ErrorKind::TimedOut.into()),
                    // Over before the cancel came.
                    other => other,
                }
            });
            match read {
                Err(e) if e.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) => Ok(0),
                other => other,
            }
        }

        pub fn write(&mut self, mut bytes: &[u8]) -> io::Result<()> {
            while !bytes.is_empty() {
                let mut o = self.overlapped();
                let len = bytes.len().min(u32::MAX as usize) as u32;
                // SAFETY: `bytes` and `o` outlive the write: `finished` waits for its end.
                let began = unsafe { WriteFile(self.handle(), bytes.as_ptr(), len, std::ptr::null_mut(), &mut o) };
                Self::started(began)?;
                match self.finished(&o)? {
                    0 => return Err(ErrorKind::WriteZero.into()),
                    n => bytes = &bytes[n..],
                }
            }
            Ok(())
        }
    }

    /// The host's side of a named pipe against a program serving one; tests/pipes.rs runs a plugin over
    /// Unix sockets.
    #[cfg(test)]
    mod tests {
        use std::io::{ErrorKind, Read, Write};
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::io::FromRawHandle;
        use std::sync::mpsc;
        use std::time::Duration;

        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
        use windows_sys::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_TYPE_BYTE, PIPE_WAIT};

        const WAIT: Duration = Duration::from_secs(5);

        /// A program serving one instance of pipe `name`: once a client is on, it answers "ping" with
        /// `answer` (or says nothing), then holds the pipe until the sender it hands back is dropped.
        fn program(name: &str, answer: Option<&'static [u8]>) -> mpsc::Sender<()> {
            let wide: Vec<u16> = std::ffi::OsStr::new(&format!(r"\\.\pipe\{name}")).encode_wide().chain([0]).collect();
            // SAFETY: a NUL-terminated name, no security attributes; one blocking byte-mode instance.
            let handle = unsafe { CreateNamedPipeW(wide.as_ptr(), PIPE_ACCESS_DUPLEX, PIPE_TYPE_BYTE | PIPE_WAIT, 1, 4096, 4096, 0, std::ptr::null()) };
            assert_ne!(handle, INVALID_HANDLE_VALUE, "{}", std::io::Error::last_os_error());
            // SAFETY: just made, owned by nothing else; opened without overlapped I/O, as File reads.
            let mut pipe = unsafe { std::fs::File::from_raw_handle(handle) };
            let (hold, held) = mpsc::channel();
            std::thread::spawn(move || {
                use std::os::windows::io::AsRawHandle;
                // SAFETY: waits for a client on this pipe; one already on answers ERROR_PIPE_CONNECTED, which is as good.
                unsafe { ConnectNamedPipe(pipe.as_raw_handle(), std::ptr::null_mut()) };
                if let Some(words) = answer {
                    let mut ping = [0; 4];
                    pipe.read_exact(&mut ping).unwrap();
                    assert_eq!(&ping, b"ping");
                    pipe.write_all(words).unwrap();
                }
                let _ = held.recv();
            });
            hold
        }

        fn name(what: &str) -> String {
            format!("nori-test-{what}-{}", std::process::id())
        }

        #[test]
        fn a_named_pipe_exchanges_bytes_and_ends() {
            let named = name("talk");
            let hold = program(&named, Some(b"pong"));
            let mut pipe = super::connect(&named, &[], WAIT).unwrap();
            pipe.write(b"ping").unwrap();
            let mut got = [0; 16];
            let n = pipe.read(&mut got, WAIT).unwrap();
            assert_eq!(&got[..n], b"pong");
            drop(hold);
            assert_eq!(pipe.read(&mut got, WAIT).unwrap(), 0, "the program gone, the stream ends");
        }

        #[test]
        fn a_read_waits_only_as_long_as_asked() {
            let named = name("quiet");
            let _hold = program(&named, None);
            let mut pipe = super::connect(&named, &[], WAIT).unwrap();
            let mut got = [0; 16];
            assert_eq!(pipe.read(&mut got, Duration::from_millis(50)).map_err(|e| e.kind()), Err(ErrorKind::TimedOut));
        }

        #[test]
        fn a_pipe_nobody_serves_is_not_found_and_a_taken_one_times_out() {
            assert_eq!(super::connect(&name("none"), &[], WAIT).map(|_| ()).map_err(|e| e.kind()), Err(ErrorKind::NotFound));
            let named = name("taken");
            let _hold = program(&named, None);
            let _first = super::connect(&named, &[], WAIT).unwrap();
            assert_eq!(super::connect(&named, &[], Duration::from_millis(50)).map(|_| ()).map_err(|e| e.kind()), Err(ErrorKind::TimedOut), "its one instance is taken");
        }
    }
}
