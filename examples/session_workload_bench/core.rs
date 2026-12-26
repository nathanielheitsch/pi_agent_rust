//! Synthetic benchmark only. Same-UID peers with a fresh per-fleet key.
//! Never receives an agent session or user-supplied text.

use hmac::{Hmac, KeyInit, Mac};
use pi::token_count::{TokenTable, active_counter};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::net::{self, AddressFamily, SocketAddrUnix, SocketType};
use sha2::Sha256;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const LIMIT: usize = 16 * 1024;
const BATCH: usize = 64;
const MAX_BYTES: usize = 64 * 1024;
const CLIENTS: usize = 32;
const TIMEOUT: Duration = Duration::from_secs(2);
const GRACE: Duration = Duration::from_secs(2);
const KEY: &str = "PI_BENCH_CORE_KEY";
const PREFIX: &str = ".pi-bench-token-v2-";
const GENERATIONS: usize = 8;

fn remaining(end: Instant) -> io::Result<Duration> {
    end.checked_duration_since(Instant::now())
        .filter(|t| !t.is_zero())
        .ok_or_else(|| ErrorKind::TimedOut.into())
}

fn wait(stream: &UnixStream, flags: PollFlags, end: Instant) -> io::Result<()> {
    let timeout = Timespec::try_from(remaining(end)?).map_err(|_| ErrorKind::InvalidInput)?;
    if poll(&mut [PollFd::new(stream, flags)], Some(&timeout))? == 0 {
        return Err(ErrorKind::TimedOut.into());
    }
    Ok(())
}

// One absolute deadline, even for a peer that trickles individual bytes.
fn receive(mut stream: &UnixStream, mut buf: &mut [u8], end: Instant) -> io::Result<()> {
    while !buf.is_empty() {
        remaining(end)?;
        match stream.read(buf) {
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(n) => buf = buf.get_mut(n..).ok_or(ErrorKind::InvalidData)?,
            Err(e) if e.kind() == ErrorKind::WouldBlock => wait(stream, PollFlags::IN, end)?,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn send(mut stream: &UnixStream, mut buf: &[u8], end: Instant) -> io::Result<()> {
    while !buf.is_empty() {
        remaining(end)?;
        match stream.write(buf) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(n) => buf = buf.get(n..).ok_or(ErrorKind::InvalidData)?,
            Err(e) if e.kind() == ErrorKind::WouldBlock => wait(stream, PollFlags::OUT, end)?,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn identity(root: &Path) -> io::Result<Hmac<Sha256>> {
    let meta = root.symlink_metadata()?;
    if !meta.is_dir()
        || meta.mode() & 0o077 != 0
        || meta.uid() != rustix::process::geteuid().as_raw()
    {
        return Err(ErrorKind::PermissionDenied.into());
    }
    let key = std::env::var(KEY).map_err(|_| ErrorKind::PermissionDenied)?;
    if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ErrorKind::PermissionDenied.into());
    }
    let mut mac =
        Hmac::<Sha256>::new_from_slice(key.as_bytes()).map_err(|_| ErrorKind::InvalidInput)?;
    // Bind this run to the same protocol, directory and executable file.
    mac.update(PREFIX.as_bytes());
    for file in [meta, std::env::current_exe()?.metadata()?] {
        mac.update(&file.dev().to_be_bytes());
        mac.update(&file.ino().to_be_bytes());
    }
    Ok(mac)
}

fn authenticate(
    stream: &UnixStream,
    mut mac: Hmac<Sha256>,
    server: bool,
    end: Instant,
) -> io::Result<()> {
    if stream.peer_cred()?.uid != rustix::process::geteuid().as_raw() {
        return Err(ErrorKind::PermissionDenied.into());
    }
    stream.set_nonblocking(true)?;
    let mut local = [0; 32];
    getrandom::fill(&mut local).map_err(io::Error::other)?;
    let mut remote = [0; 32];
    send(stream, &local, end)?;
    receive(stream, &mut remote, end)?;
    let (client_nonce, server_nonce) = if server {
        (remote, local)
    } else {
        (local, remote)
    };
    mac.update(&client_nonce);
    mac.update(&server_nonce);
    let mut proof = mac.clone();
    proof.update(&[u8::from(server)]);
    send(stream, &proof.finalize().into_bytes(), end)?;
    let mut tag = [0; 32];
    receive(stream, &mut tag, end)?;
    mac.update(&[u8::from(!server)]);
    mac.verify_slice(&tag)
        .map_err(|_| ErrorKind::PermissionDenied.into())
}

fn dial(path: &Path, end: Instant) -> io::Result<UnixStream> {
    let stream = UnixStream::from(net::socket(AddressFamily::UNIX, SocketType::STREAM, None)?);
    rustix::io::fcntl_setfd(&stream, rustix::io::FdFlags::CLOEXEC)?;
    stream.set_nonblocking(true)?;
    match net::connect(&stream, &SocketAddrUnix::new(path)?) {
        Ok(()) => {}
        Err(rustix::io::Errno::INPROGRESS) => {
            wait(&stream, PollFlags::OUT, end)?;
            net::sockopt::socket_error(&stream)??;
        }
        Err(err) => return Err(err.into()),
    }
    Ok(stream)
}

fn launch(listener: UnixListener) -> io::Result<()> {
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--bench-token-listener")
        .env_clear()
        .env(
            KEY,
            std::env::var_os(KEY).ok_or(ErrorKind::PermissionDenied)?,
        )
        .current_dir("/")
        .process_group(0)
        .stdin(OwnedFd::from(listener))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    thread::Builder::new().spawn(move || {
        let _ = child.wait();
    })?;
    Ok(())
}

fn connect(root: &Path, end: Instant) -> io::Result<UnixStream> {
    let mac = identity(root)?;
    // Never unlink or replace an endpoint. Only a refused, owned socket
    // qualifies for advancing to another generation. Bind elects one launcher.
    let paths = (0..GENERATIONS).map(|id| root.join(format!("{PREFIX}{id}")));
    for path in paths {
        remaining(end)?;
        match UnixListener::bind(&path) {
            Ok(listener) => launch(listener)?,
            Err(err) if matches!(err.kind(), ErrorKind::AddrInUse | ErrorKind::AlreadyExists) => {
                let meta = path.symlink_metadata()?;
                if !meta.file_type().is_socket()
                    || meta.uid() != rustix::process::geteuid().as_raw()
                {
                    return Err(ErrorKind::PermissionDenied.into());
                }
            }
            Err(err) => return Err(err),
        }
        // A bind can be visible briefly before listen.
        for delay in [1, 2, 4, 8, 16, 0] {
            remaining(end)?;
            match dial(&path, end) {
                Ok(stream) => {
                    authenticate(&stream, mac, false, end)?;
                    return Ok(stream);
                }
                Err(err) if err.kind() == ErrorKind::ConnectionRefused => {
                    if delay == 0 {
                        break;
                    }
                    thread::sleep(remaining(end)?.min(Duration::from_millis(delay)));
                }
                Err(err) => return Err(err),
            }
        }
    }
    Err(ErrorKind::ConnectionRefused.into())
}

fn request(
    stream: &UnixStream,
    texts: &[&str],
    table: TokenTable,
    end: Instant,
) -> io::Result<(Vec<u64>, u32)> {
    let tag = match table {
        TokenTable::O200k => 1,
        TokenTable::Cl100k => 2,
    };
    let n = u8::try_from(texts.len()).map_err(|_| ErrorKind::InvalidInput)?;
    let mut frame = vec![tag, n];
    for text in texts {
        let len = u16::try_from(text.len()).map_err(|_| ErrorKind::InvalidInput)?;
        frame.extend_from_slice(&len.to_be_bytes());
    }
    for text in texts {
        frame.extend_from_slice(text.as_bytes());
    }
    send(stream, &frame, end)?;
    let mut reply = vec![0; 4 + 2 * texts.len()];
    receive(stream, &mut reply, end)?;
    let (pid, payload) = reply
        .split_first_chunk::<4>()
        .ok_or(ErrorKind::InvalidData)?;
    let pid = u32::from_be_bytes(*pid);
    let mut counts = Vec::with_capacity(texts.len());
    for (bytes, text) in payload.as_chunks::<2>().0.iter().zip(texts) {
        let tokens = u16::from_be_bytes(*bytes);
        if usize::from(tokens) > text.len() || (tokens == 0) != text.is_empty() {
            return Err(ErrorKind::InvalidData.into());
        }
        counts.push(u64::from(tokens));
    }
    Ok((counts, pid))
}

pub struct Client {
    root: PathBuf,
    stream: Option<UnixStream>,
    failed: bool,
}

impl Client {
    pub fn new(root: &Path) -> io::Result<Self> {
        identity(root)?;
        Ok(Self {
            root: root.canonicalize()?,
            stream: None,
            failed: false,
        })
    }

    // Retry an established transport loss once. Counts are idempotent; never
    // retry a bad proof, malformed response, timeout or failed initial connect.
    fn exchange(&mut self, texts: &[&str], table: TokenTable) -> io::Result<(Vec<u64>, u32)> {
        let end = Instant::now() + TIMEOUT;
        if let Some(stream) = self.stream.take() {
            match request(&stream, texts, table, end) {
                Err(err)
                    if matches!(
                        err.kind(),
                        ErrorKind::UnexpectedEof
                            | ErrorKind::BrokenPipe
                            | ErrorKind::ConnectionReset
                    ) => {}
                other => {
                    self.stream = Some(stream);
                    return other;
                }
            }
        }
        let stream = connect(&self.root, end)?;
        let result = request(&stream, texts, table, end)?;
        self.stream = Some(stream);
        Ok(result)
    }

    pub fn batch(&mut self, texts: &[&str], table: TokenTable) -> Option<(Vec<u64>, u32)> {
        if self.failed
            || texts.is_empty()
            || texts.len() > BATCH
            || texts.iter().any(|t| t.len() > LIMIT)
            || texts.iter().map(|t| t.len()).sum::<usize>() > MAX_BYTES
        {
            return None;
        }
        match self.exchange(texts, table) {
            Ok(reply) => Some(reply),
            Err(err) => {
                self.stream = None;
                self.failed = true;
                eprintln!("fleet: local count after core error: {err}");
                None
            }
        }
    }
}

fn serve(mut stream: &UnixStream, mac: &Hmac<Sha256>) -> io::Result<()> {
    authenticate(stream, mac.clone(), true, Instant::now() + TIMEOUT)?;
    let mut buf = vec![0; MAX_BYTES];
    loop {
        // Only an authenticated, idle lease can wait without a deadline.
        let mut tag = [0];
        stream.set_nonblocking(false)?;
        stream.read_exact(&mut tag)?;
        stream.set_nonblocking(true)?;
        let end = Instant::now() + TIMEOUT;
        let mut size = [0];
        receive(stream, &mut size, end)?;
        let table = match tag {
            [1] => TokenTable::O200k,
            [2] => TokenTable::Cl100k,
            _ => return Err(ErrorKind::InvalidData.into()),
        };
        let [n] = size;
        let n = usize::from(n);
        if !(1..=BATCH).contains(&n) {
            return Err(ErrorKind::InvalidData.into());
        }
        let mut lengths = [0; 2 * BATCH];
        let header = lengths.get_mut(..2 * n).ok_or(ErrorKind::InvalidData)?;
        receive(stream, header, end)?;
        let mut sizes = [0; BATCH];
        let mut total = 0;
        for (size, bytes) in sizes.iter_mut().zip(header.as_chunks::<2>().0) {
            *size = usize::from(u16::from_be_bytes(*bytes));
            if *size > LIMIT {
                return Err(ErrorKind::InvalidData.into());
            }
            total += *size;
        }
        let frame = buf.get_mut(..total).ok_or(ErrorKind::InvalidData)?;
        receive(stream, frame, end)?;
        let mut data = &*frame;
        let mut reply = std::process::id().to_be_bytes().to_vec();
        for len in sizes.into_iter().take(n) {
            remaining(end)?;
            let (body, rest) = data.split_at_checked(len).ok_or(ErrorKind::InvalidData)?;
            data = rest;
            let text = std::str::from_utf8(body).map_err(|_| ErrorKind::InvalidData)?;
            let count = u16::try_from(active_counter().count(text, table))
                .map_err(|_| ErrorKind::InvalidData)?;
            reply.extend_from_slice(&count.to_be_bytes());
        }
        send(stream, &reply, end)?;
    }
}

pub fn run() -> io::Result<()> {
    let listener = UnixListener::from(rustix::io::dup(io::stdin())?);
    let addr = listener.local_addr()?;
    let path = addr.as_pathname().ok_or(ErrorKind::InvalidInput)?;
    if !(0..GENERATIONS).any(|i| path.ends_with(format!("{PREFIX}{i}"))) {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mac = identity(path.parent().ok_or(ErrorKind::InvalidInput)?)?;
    listen(&listener, GRACE, &mac)
}

fn listen(listener: &UnixListener, grace: Duration, mac: &Hmac<Sha256>) -> io::Result<()> {
    listener.set_nonblocking(true)?;
    let leases = Arc::new(mac.clone());
    let mut last_active = Instant::now();
    let interval = Timespec::try_from(grace.min(Duration::from_millis(250)))
        .map_err(|_| ErrorKind::InvalidInput)?;
    loop {
        let mut fds = [PollFd::new(listener, PollFlags::IN)];
        if poll(&mut fds, Some(&interval))? > 0 {
            let (stream, _) = listener.accept()?;
            if Arc::strong_count(&leases) <= CLIENTS {
                let lease = Arc::clone(&leases);
                thread::Builder::new().spawn(move || {
                    let _ = serve(&stream, &lease);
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

    fn fixture(key: u8) -> io::Result<Hmac<Sha256>> {
        Hmac::<Sha256>::new_from_slice(&[key; 32]).map_err(|_| ErrorKind::InvalidInput.into())
    }

    #[test]
    fn rejects_wrong_identity_before_requests() -> io::Result<()> {
        let (a, b) = UnixStream::pair()?;
        let worker = thread::spawn(move || serve(&b, &fixture(1)?));
        let result = authenticate(&a, fixture(2)?, false, Instant::now() + TIMEOUT);
        assert_eq!(
            result.err().map(|err| err.kind()),
            Some(ErrorKind::PermissionDenied)
        );
        drop(a);
        assert!(worker.join().is_ok_and(|result| result.is_err()));
        Ok(())
    }

    #[test]
    fn rejects_unknown_table_bad_utf8_empty_and_oversized_batches() -> io::Result<()> {
        for frame in [
            [3, 1].as_slice(),
            &[1, 0],
            &[1, 65],
            &[1, 1, 0, 1, 0xff],
            &[2, 1, 0xff, 0xff],
            &[1, 5, 64, 0, 64, 0, 64, 0, 64, 0, 0, 1],
        ] {
            let (a, b) = UnixStream::pair()?;
            let worker = thread::spawn(move || serve(&b, &fixture(1)?));
            let end = Instant::now() + TIMEOUT;
            authenticate(&a, fixture(1)?, false, end)?;
            send(&a, frame, end)?;
            drop(a);
            let result = worker.join().map_err(|_| io::Error::other("server"))?;
            assert_eq!(
                result.err().map(|err| err.kind()),
                Some(ErrorKind::InvalidData)
            );
        }
        Ok(())
    }

    #[test]
    fn stalled_peer_times_out_and_bad_batch_never_reaches_transport() -> io::Result<()> {
        let (a, _b) = UnixStream::pair()?;
        a.set_nonblocking(true)?;
        let end = Instant::now() + Duration::from_millis(10);
        let result = receive(&a, &mut [0], end);
        assert_eq!(result.err().map(|e| e.kind()), Some(ErrorKind::TimedOut));
        let mut client = Client {
            root: PathBuf::new(),
            stream: Some(a),
            failed: false,
        };
        let oversized = "a".repeat(LIMIT + 1);
        for texts in [vec![""; BATCH + 1], vec![oversized.as_str()]] {
            assert!(client.batch(&texts, TokenTable::O200k).is_none());
            assert!(!client.failed);
        }
        Ok(())
    }

    #[test]
    fn disconnect_with_no_valid_root_pins_local_fallback() -> io::Result<()> {
        let (a, b) = UnixStream::pair()?;
        drop(b);
        let mut client = Client {
            root: PathBuf::new(),
            stream: Some(a),
            failed: false,
        };
        for _ in 0..2 {
            assert!(client.batch(&["test"], TokenTable::O200k).is_none());
            assert!(client.failed);
        }
        Ok(())
    }

    #[test]
    fn both_tables_match_local_then_idle_server_exits() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("test.sock");
        let listener = UnixListener::bind(&path)?;
        let client = dial(&path, Instant::now() + TIMEOUT)?;
        let worker =
            thread::spawn(move || listen(&listener, Duration::from_millis(50), &fixture(1)?));
        authenticate(&client, fixture(1)?, false, Instant::now() + TIMEOUT)?;
        let corpus = super::super::fleet_corpus();
        for table in [TokenTable::O200k, TokenTable::Cl100k] {
            let texts = ["", "<|endoftext|>", "日本語🦀", &corpus, "a", "b"];
            let expected: Vec<_> = texts
                .iter()
                .map(|t| active_counter().count(t, table))
                .collect();
            assert_eq!(
                request(&client, &texts, table, Instant::now() + TIMEOUT)?,
                (expected, std::process::id())
            );
        }
        drop(client);
        worker.join().map_err(|_| io::Error::other("listener"))?
    }
}
