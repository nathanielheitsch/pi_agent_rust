//! Synthetic tokenizer experiment only. One fresh private directory per fleet.
//! No Pi configuration, session access, model requests, or production text.

use pi::token_count::{TokenTable, active_counter};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const LIMIT: usize = 8192;
const CLIENTS: usize = 32;
const TIMEOUT: Duration = Duration::from_secs(2);
const GRACE: Duration = Duration::from_secs(2);
const SOCKET: &str = ".pi-bench-token-v1.sock";

fn check_peer(stream: &UnixStream) -> io::Result<()> {
    if stream.peer_cred()?.uid != rustix::process::geteuid().as_raw() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    // BSD accept can inherit the listener's nonblocking mode.
    stream.set_nonblocking(false)?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    stream.set_read_timeout(Some(TIMEOUT))
}

fn connect(root: &Path) -> io::Result<UnixStream> {
    let meta = root.symlink_metadata()?;
    if !meta.is_dir()
        || meta.mode() & 0o077 != 0
        || meta.uid() != rustix::process::geteuid().as_raw()
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let path = root.join(SOCKET);
    // Bind elects exactly one launcher. The listening socket queues simultaneous
    // connects across exec; never unlink an occupied or stale path to take over.
    match UnixListener::bind(&path) {
        Ok(listener) => {
            let mut child = Command::new(std::env::current_exe()?)
                .arg("--bench-token-listener")
                .env_clear()
                .current_dir("/")
                .process_group(0)
                .stdin(OwnedFd::from(listener))
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            thread::Builder::new().spawn(move || {
                let _ = child.wait();
            })?;
        }
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::AddrInUse | io::ErrorKind::AlreadyExists
            ) => {}
        Err(err) => return Err(err),
    }
    // bind publishes the pathname before listen accepts connections. A losing
    // launcher can see ECONNREFUSED in that window. Bound retries for stale paths.
    let mut delay = 1;
    loop {
        match UnixStream::connect(&path) {
            Ok(stream) => {
                check_peer(&stream)?;
                return Ok(stream);
            }
            Err(err) if err.kind() == io::ErrorKind::ConnectionRefused && delay <= 16 => {
                thread::sleep(Duration::from_millis(delay));
                delay *= 2;
            }
            Err(err) => return Err(err),
        }
    }
}

fn request(stream: &mut UnixStream, text: &str, table: TokenTable) -> io::Result<(u64, u32)> {
    let tag = match table {
        TokenTable::O200k => 1,
        TokenTable::Cl100k => 2,
    };
    let len = u16::try_from(text.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
    let [hi, lo] = len.to_be_bytes();
    stream.write_all(&[1, tag, hi, lo])?;
    stream.write_all(text.as_bytes())?;
    let mut pid = [0; 4];
    let mut count = [0; 8];
    stream.read_exact(&mut pid)?;
    stream.read_exact(&mut count)?;
    let tokens = u64::from_be_bytes(count);
    if tokens > u64::from(len) || (tokens == 0) != text.is_empty() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok((tokens, u32::from_be_bytes(pid)))
}

/// Pin a failed client to local counting: no repeated connection stalls and
/// no need to keep two copies of an already-local table warm.
#[derive(Default)]
pub struct Client {
    stream: Option<UnixStream>,
    failed: bool,
}

impl Client {
    pub fn count(&mut self, root: &Path, text: &str, table: TokenTable) -> Option<(u64, u32)> {
        if self.failed || text.len() > LIMIT {
            return None;
        }
        let result = self
            .stream
            .take()
            .map_or_else(|| connect(root), Ok)
            .and_then(|mut stream| {
                let reply = request(&mut stream, text, table)?;
                self.stream = Some(stream);
                Ok(reply)
            });
        match result {
            Ok(reply) => Some(reply),
            Err(err) => {
                self.failed = true;
                eprintln!("fleet: local count after core error: {err}");
                None
            }
        }
    }
}

fn serve(stream: &mut UnixStream) -> io::Result<()> {
    check_peer(stream)?;
    let mut buf = [0; LIMIT];
    loop {
        // Between operations the connection itself is the lifetime lease.
        stream.set_read_timeout(None)?;
        let mut version = [0];
        stream.read_exact(&mut version)?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        let mut rest = [0; 3];
        stream.read_exact(&mut rest)?;
        let [tag, hi, lo] = rest;
        let table = match (version, tag) {
            ([1], 1) => TokenTable::O200k,
            ([1], 2) => TokenTable::Cl100k,
            _ => return Err(io::ErrorKind::InvalidData.into()),
        };
        let len = usize::from(u16::from_be_bytes([hi, lo]));
        let frame = buf.get_mut(..len).ok_or(io::ErrorKind::InvalidData)?;
        stream.read_exact(frame)?;
        let text = std::str::from_utf8(frame).map_err(|_| io::ErrorKind::InvalidData)?;
        let count = active_counter().count(text, table);
        stream.write_all(&std::process::id().to_be_bytes())?;
        stream.write_all(&count.to_be_bytes())?;
    }
}

pub fn run() -> io::Result<()> {
    let listener = UnixListener::from(rustix::io::dup(io::stdin())?);
    if !listener
        .local_addr()?
        .as_pathname()
        .is_some_and(|path| path.ends_with(SOCKET))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    listen(&listener, GRACE)
}

fn listen(listener: &UnixListener, grace: Duration) -> io::Result<()> {
    listener.set_nonblocking(true)?;
    let leases = Arc::new(());
    let mut last_active = Instant::now();
    let interval = Timespec::try_from(grace.min(Duration::from_millis(250)))
        .map_err(|_| io::ErrorKind::InvalidInput)?;
    loop {
        let mut fds = [PollFd::new(listener, PollFlags::IN)];
        if poll(&mut fds, Some(&interval))? > 0 {
            let (mut stream, _) = listener.accept()?;
            if Arc::strong_count(&leases) <= CLIENTS {
                let lease = Arc::clone(&leases);
                thread::Builder::new().spawn(move || {
                    let _ = serve(&mut stream);
                    drop(lease);
                })?;
            }
            last_active = Instant::now();
        } else if Arc::strong_count(&leases) > 1 {
            last_active = Instant::now();
        } else if last_active.elapsed() >= grace {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unknown_protocol_bad_utf8_and_oversized_frames() -> io::Result<()> {
        for frame in [
            [2, 1, 0, 0].as_slice(),
            &[1, 0, 0, 0],
            &[1, 1, 0, 1, 0xff],
            &[1, 2, 0xff, 0xff],
        ] {
            let (mut a, mut b) = UnixStream::pair()?;
            a.write_all(frame)?;
            assert_eq!(
                serve(&mut b).err().map(|err| err.kind()),
                Some(io::ErrorKind::InvalidData)
            );
        }
        Ok(())
    }

    #[test]
    fn disconnect_falls_back_without_reconnecting() -> io::Result<()> {
        let (a, b) = UnixStream::pair()?;
        drop(b);
        let mut client = Client {
            stream: Some(a),
            failed: false,
        };
        for _ in 0..2 {
            assert_eq!(client.count(Path::new(""), "test", TokenTable::O200k), None);
            assert!(client.failed);
        }
        Ok(())
    }

    #[test]
    fn both_tables_match_local_then_idle_server_exits() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("test.sock");
        let listener = UnixListener::bind(&path)?;
        let mut client = UnixStream::connect(&path)?;
        check_peer(&client)?;
        let worker = thread::spawn(move || listen(&listener, Duration::from_millis(50)));
        for table in [TokenTable::O200k, TokenTable::Cl100k] {
            let corpus = super::super::fleet_corpus();
            for text in ["", "<|endoftext|>", "日本語🦀", &corpus] {
                assert_eq!(
                    request(&mut client, text, table)?,
                    (active_counter().count(text, table), std::process::id())
                );
            }
        }
        drop(client);
        worker.join().map_err(|_| io::Error::other("listener"))?
    }
}
