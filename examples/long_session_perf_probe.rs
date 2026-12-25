//! Offline production-PTY arm of the `long_session_perf_` suite (bd-c25jr).
//!
//! On a quiet host, with two prebuilt, same-profile FTUI Pi binaries:
//! ```sh
//! cargo run --locked --offline --example long_session_perf_probe -- \
//!   --baseline /absolute/path/to/baseline-pi --candidate /absolute/path/to/candidate-pi \
//!   --binary-profile release --binary-features default --pairs 8 --quiet-host \
//!   > /absolute/private/archive/pty.json
//! ```
//! Use `--sizes 20 --pairs 1` for a diagnostic smoke run. Run the private
//! render/streaming, request-byte, and RPC-stats oracles separately:
//! `cargo test --locked --offline --lib long_session_perf_ -- --ignored --nocapture --test-threads=1`.
//! The PTY arm checks visible landmarks and draft echoes, not full frame parity.

#![forbid(unsafe_code)]

#[cfg(not(unix))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("this probe requires a Unix PTY and stty")
}

#[cfg(unix)]
fn main() -> anyhow::Result<()> {
    unix::run()
}

#[cfg(unix)]
mod unix {
    use std::fs::{self, File};
    use std::io::{self, BufWriter, Read, Write};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
    use std::thread;
    use std::time::{Duration, Instant};

    use anyhow::{Context, Result, anyhow, ensure};
    use clap::Parser;
    use pi::perf_build;
    use portable_pty::{Child, CommandBuilder, ExitStatus, MasterPty, PtySize, native_pty_system};
    use rustix::fs::{Mode, OFlags, open};
    use rustix::process::{Pid, Signal, kill_process_group};
    use serde::Serialize;
    use serde_json::{Value, json};
    use sysinfo::{Pid as SysPid, ProcessRefreshKind, ProcessesToUpdate, System};

    const STAMP: &str = "2026-01-01T12:00:00.000Z";
    const STAMP_MS: i64 = 1_767_268_800_000;
    const TAIL: &str = "HISTORYTAIL";
    const EMPTY_PROMPT: &str = "Type a message";
    const KEYS: &str = "αβγδεζηθικλμνξοπρστυφχψω";
    const PARAGRAPH: &str =
        "This **function** reads one token at a time and keeps a small stack.\n\n";
    const PTY_SIZE: PtySize = PtySize {
        rows: 40,
        cols: 120,
        pixel_width: 0,
        pixel_height: 0,
    };
    const POLL: Duration = Duration::from_millis(5);
    const SETTLE: Duration = Duration::from_millis(180);
    const KEY_PAUSE: Duration = Duration::from_millis(35);
    const KEY_TIMEOUT: Duration = Duration::from_millis(1500);
    const EXIT_TIMEOUT: Duration = Duration::from_secs(3);
    const MAX_OUTPUT_PER_WAIT: usize = 2 * 1024 * 1024;
    static INTERRUPTED: AtomicBool = AtomicBool::new(false);

    fn check_interrupt() -> Result<()> {
        ensure!(!INTERRUPTED.load(Ordering::Relaxed), "probe interrupted");
        Ok(())
    }

    #[derive(Debug, Parser)]
    #[command(about = "Compare two trusted FTUI Pi executables without sending a prompt")]
    struct Args {
        /// Baseline Pi executable (already built).
        #[arg(long)]
        baseline: PathBuf,
        /// Candidate Pi executable (already built).
        #[arg(long)]
        candidate: PathBuf,
        /// Baseline source identity; recorded as supplied, not inferred from the file.
        #[arg(long)]
        baseline_commit: Option<String>,
        /// Candidate source identity; recorded as supplied, not inferred from the file.
        #[arg(long)]
        candidate_commit: Option<String>,
        /// Shared Cargo build profile used for the compared binaries.
        #[arg(long)]
        binary_profile: Option<String>,
        /// Shared feature set used for the compared binaries.
        #[arg(long)]
        binary_features: Option<String>,
        /// Even message counts; a 35-paragraph variant is added at 4000.
        #[arg(long, value_delimiter = ',', default_value = "0,20,500,1000,2000,4000")]
        sizes: Vec<usize>,
        /// AB/BA pairs per workload. Use at least eight for evidence.
        #[arg(long, default_value_t = 8, value_parser = clap::value_parser!(u16).range(1..=100))]
        pairs: u16,
        /// Maximum seconds from launch to the rendered history marker.
        #[arg(long, default_value_t = 15, value_parser = clap::value_parser!(u64).range(1..=120))]
        startup_timeout_secs: u64,
        /// Attest that the host is quiet and no quality gate/build is running.
        #[arg(long, required = true)]
        quiet_host: bool,
    }

    #[derive(Debug, Clone, Copy, Serialize)]
    struct Shape {
        entries: usize,
        older_paragraphs: usize,
    }

    fn shapes(sizes: &[usize]) -> Result<Vec<Shape>> {
        let mut ordered = sizes.to_vec();
        ordered.sort_unstable();
        ordered.dedup();
        ensure!(!ordered.is_empty(), "specify at least one size");
        let mut shapes = Vec::new();
        for entries in ordered {
            ensure!(
                entries <= 20_000 && entries.is_multiple_of(2),
                "size {entries}: expected an even message count from 0 through 20000"
            );
            shapes.push(Shape {
                entries,
                older_paragraphs: 5,
            });
            if entries == 4000 {
                shapes.push(Shape {
                    entries,
                    older_paragraphs: 35,
                });
            }
        }
        Ok(shapes)
    }

    fn messages(shape: Shape) -> impl Iterator<Item = Value> {
        (1..=shape.entries).map(move |i| {
            // Display text for the final 20 is independent of total size and
            // paragraph count. Keep numbering and IDs in the prefix so the
            // session remains a realistic parent-linked append-only history.
            let distance = shape.entries - i;
            let label = if distance < 20 {
                format!("tail-{:02}", 20 - distance)
            } else {
                i.to_string()
            };
            let message = if i % 2 == 1 {
                json!({"role":"user", "content":format!("Question about the function {label}"), "timestamp":STAMP_MS})
            } else {
                let count = if distance < 20 { 5 } else { shape.older_paragraphs };
                let end = if distance == 0 { TAIL } else { "End" };
                let body = format!(
                    "## Results for {label}\n\n{}- item one\n- item two\n\n{end}",
                    PARAGRAPH.repeat(count)
                );
                json!({
                    "role":"assistant", "api":"openai-completions", "provider":"openai", "model":"gpt-4o",
                    "usage":{"input":0, "output":0, "cacheRead":0, "cacheWrite":0, "totalTokens":0,
                             "cost":{"input":0, "output":0, "cacheRead":0, "cacheWrite":0, "total":0}},
                    "content":[{"type":"text", "text":body}], "stopReason":"stop", "timestamp":STAMP_MS
                })
            };
            json!({
                "type":"message", "id":i.to_string(), "parentId":(i > 1).then(|| (i - 1).to_string()),
                "timestamp":STAMP, "message":message
            })
        })
    }

    fn write_fixture(path: &Path, cwd: &Path, shape: Shape) -> Result<()> {
        let header = json!({
            "type":"session", "version":3, "id":"1d48bdc0-b658-4092-b3f2-15ddff15a463",
            "timestamp":STAMP, "cwd":cwd.to_str().context("fixture cwd must be UTF-8")?,
            "leafId":(shape.entries != 0).then(|| shape.entries.to_string())
        });
        let mut file = BufWriter::new(File::create_new(path)?);
        for row in std::iter::once(header).chain(messages(shape)) {
            serde_json::to_writer(&mut file, &row)?;
            file.write_all(b"\n")?;
        }
        file.flush()?;
        Ok(())
    }

    struct ReapPty {
        child: Box<dyn Child + Send + Sync>,
        group: Pid,
        status: Option<ExitStatus>,
    }

    impl ReapPty {
        fn new(mut child: Box<dyn Child + Send + Sync>) -> Result<Self> {
            let Some(group) = child
                .process_id()
                .and_then(|id| i32::try_from(id).ok())
                .and_then(Pid::from_raw)
            else {
                let _ = child.kill();
                child.wait()?;
                return Err(anyhow!("PTY child did not supply a process ID"));
            };
            Ok(Self {
                child,
                group,
                status: None,
            })
        }

        fn poll(&mut self) -> io::Result<Option<&ExitStatus>> {
            if self.status.is_none() {
                self.status = self.child.try_wait()?;
                if self.status.is_some() {
                    // portable-pty creates a new session/process group on Unix.
                    // Retire any descendants still in that group after exit.
                    let _ = kill_process_group(self.group, Signal::KILL);
                }
            }
            Ok(self.status.as_ref())
        }

        fn wait_until(&mut self, deadline: Instant) -> Result<ExitStatus> {
            loop {
                if let Some(status) = self.poll()? {
                    return Ok(status.clone());
                }
                ensure!(
                    Instant::now() < deadline,
                    "Pi did not quit before the deadline"
                );
                thread::sleep(POLL);
            }
        }
    }

    impl Drop for ReapPty {
        fn drop(&mut self) {
            if self.status.is_none() {
                let _ = kill_process_group(self.group, Signal::KILL);
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
    }

    fn disable_kernel_echo(master: &dyn MasterPty) -> Result<()> {
        let path = master
            .tty_name()
            .context("PTY did not supply its slave path")?;
        // NOCTTY keeps the probe's own controlling terminal untouched; stty
        // acts on this explicitly opened slave, never on inherited stdin.
        let fd = open(
            path,
            OFlags::RDONLY | OFlags::NOCTTY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let program = if Path::new("/bin/stty").is_file() {
            "/bin/stty"
        } else {
            "/usr/bin/stty"
        };
        let mut child = Command::new(program)
            .args(["-echo", "-echonl"])
            .env_clear()
            .stdin(Stdio::from(File::from(fd)))
            .stdout(Stdio::null())
            .spawn()
            .context("start stty on the PTY slave")?;
        let deadline = Instant::now() + EXIT_TIMEOUT;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    ensure!(status.success(), "stty failed: {status}");
                    return verify_no_echo(master);
                }
                Ok(None) if Instant::now() < deadline => thread::sleep(POLL),
                result => {
                    let _ = child.kill();
                    child.wait()?;
                    result.context("poll stty")?;
                    return Err(anyhow!("stty exceeded its deadline"));
                }
            }
        }
    }

    fn verify_no_echo(master: &dyn MasterPty) -> Result<()> {
        let termios = master
            .get_termios()
            .context("read PTY terminal attributes")?;
        ensure!(
            !termios
                .local_flags
                .iter_names()
                .any(|(name, _)| matches!(name, "ECHO" | "ECHONL")),
            "kernel terminal echo is enabled; refusing to time input"
        );
        Ok(())
    }

    struct Chunk {
        observed: Instant,
        bytes: Vec<u8>,
    }

    fn read_output(mut reader: Box<dyn Read + Send>) -> Result<Receiver<io::Result<Chunk>>> {
        let (send, recv) = mpsc::sync_channel(32);
        thread::Builder::new()
            .name("pi-pty-output".to_string())
            .spawn(move || {
                let mut buffer = [0; 8192];
                loop {
                    let bytes = match reader.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(n) => &buffer[..n],
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                        Err(err) => {
                            let _ = send.send(Err(err));
                            break;
                        }
                    };
                    let chunk = Chunk {
                        observed: Instant::now(),
                        bytes: bytes.to_vec(),
                    };
                    if send.send(Ok(chunk)).is_err() {
                        break;
                    }
                }
            })?;
        Ok(recv)
    }

    fn receive(
        output: &Receiver<io::Result<Chunk>>,
        needle: Option<&str>,
        start: Instant,
        deadline: Instant,
    ) -> Result<Option<Instant>> {
        let mut suffix = Vec::new();
        let mut bytes_seen = 0;
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            check_interrupt()?;
            match output.recv_timeout(remaining.min(Duration::from_millis(100))) {
                Ok(chunk) => {
                    let chunk = chunk.context("PTY output ended")?;
                    if chunk.observed < start {
                        continue;
                    }
                    bytes_seen += chunk.bytes.len();
                    ensure!(
                        bytes_seen <= MAX_OUTPUT_PER_WAIT,
                        "too much PTY output waiting for {needle:?}"
                    );
                    if let Some(needle) = needle {
                        let bytes = needle.as_bytes();
                        suffix.extend_from_slice(&chunk.bytes);
                        if suffix.windows(bytes.len()).any(|window| window == bytes) {
                            return Ok(Some(chunk.observed));
                        }
                        let discard = suffix.len().saturating_sub(bytes.len() - 1);
                        suffix.drain(..discard);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(anyhow!("PTY closed while waiting for {needle:?}"));
                }
            }
        }
        ensure!(
            needle.is_none(),
            "deadline waiting for {needle:?}; received {bytes_seen} bytes"
        );
        Ok(None)
    }

    fn rss(system: &mut System, pid: SysPid) -> Result<u64> {
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            true,
            ProcessRefreshKind::nothing().with_memory(),
        );
        let bytes = system
            .process(pid)
            .context("RSS sample: Pi is no longer running")?
            .memory();
        ensure!(bytes != 0, "RSS sample unavailable for Pi");
        Ok(bytes)
    }

    #[derive(Serialize)]
    struct Arm {
        launch_to_marker_ns: u64,
        echo_ns: Vec<u64>,
        rss_bytes: Vec<u64>,
        exit_code: u32,
    }

    fn nanos(duration: Duration) -> u64 {
        u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
    }

    fn launch(
        binary: &Path,
        root: &Path,
        workspace: &Path,
        fixture: &Path,
    ) -> Result<CommandBuilder> {
        let mut cmd = CommandBuilder::new(binary);
        cmd.env_clear();
        cmd.cwd(workspace);
        for (key, dir) in [
            ("HOME", "home"),
            ("TMPDIR", "tmp"),
            ("PI_CODING_AGENT_DIR", "profile"),
            ("XDG_CONFIG_HOME", "xdg-config"),
            ("XDG_CACHE_HOME", "xdg-cache"),
            ("XDG_DATA_HOME", "xdg-data"),
            ("XDG_STATE_HOME", "xdg-state"),
        ] {
            let path = root.join(dir);
            fs::create_dir(&path)?;
            cmd.env(key, path);
        }
        let sessions = root.join("sessions");
        fs::create_dir(&sessions)?;
        let session = sessions.join("fixture.jsonl");
        fs::copy(fixture, &session)?;
        cmd.env("PATH", "/usr/bin:/bin");
        cmd.env("TERM", "xterm-256color");
        cmd.env("LANG", "en_US.UTF-8");
        cmd.env("PI_SKIP_VERSION_CHECK", "1");
        cmd.env("OPENAI_API_KEY", "unused-local-probe-key");
        // Defense in depth, not a sandbox: Pi reads endpoint overrides from
        // models.json. The trial never presses Enter or submits a request.
        fs::write(
            root.join("profile/models.json"),
            r#"{"providers":{"openai":{"baseUrl":"http://127.0.0.1:1/v1","models":[]}}}"#,
        )?;
        cmd.args([
            "--ftui",
            "--no-migrations",
            "--no-mcp",
            "--no-context-files",
            "--no-skills",
            "--no-prompt-templates",
            "--no-themes",
            "--no-tools",
            "--provider",
            "openai",
            "--model",
            "gpt-4o",
            "--session-dir",
        ]);
        cmd.arg(&sessions);
        cmd.arg("--session");
        cmd.arg(session);
        Ok(cmd)
    }

    fn trial(
        binary: &Path,
        workspace: &Path,
        fixture: &Path,
        marker: &str,
        timeout: Duration,
    ) -> Result<Arm> {
        let parent = workspace.parent().context("pair directory")?;
        // Recreate the same named workspace for each arm, so the fixture
        // header stays identical without carrying over any workspace state.
        let isolated_workspace = tempfile::Builder::new()
            .prefix("workspace")
            .rand_bytes(0)
            .tempdir_in(parent)?;
        check_interrupt()?;
        let root = tempfile::Builder::new().prefix("arm-").tempdir_in(parent)?;
        let command = launch(binary, root.path(), isolated_workspace.path(), fixture)?;
        let pair = native_pty_system().openpty(PTY_SIZE)?;
        disable_kernel_echo(pair.master.as_ref())?;
        let reader = pair.master.try_clone_reader()?;
        let mut writer = pair.master.take_writer()?;
        // Declare after writer: portable-pty may emit newline/VEOF on writer
        // drop. The guard must kill/reap first on *every* failure path so an
        // unsent draft can never become a submitted prompt.
        let launched = Instant::now();
        let mut child = ReapPty::new(pair.slave.spawn_command(command)?)?;
        drop(pair.slave);
        let output = read_output(reader)?;
        let ready = receive(&output, Some(marker), launched, launched + timeout)?
            .context("missing marker observation")?;
        let launch_to_marker_ns = nanos(ready.duration_since(launched));
        let now = Instant::now();
        receive(&output, None, now, now + SETTLE)?;
        let mut system = System::new();
        let pid = SysPid::from_u32(u32::try_from(child.group.as_raw_nonzero().get())?);
        let mut rss_bytes = vec![rss(&mut system, pid)?];
        let mut echo_ns = Vec::with_capacity(KEYS.chars().count());
        for (index, key) in KEYS.chars().enumerate() {
            verify_no_echo(pair.master.as_ref())?;
            let mut utf8 = [0; 4];
            let expected = key.encode_utf8(&mut utf8);
            let start = Instant::now();
            writer.write_all(expected.as_bytes())?;
            let seen = receive(&output, Some(expected), start, start + KEY_TIMEOUT)?
                .context("missing key observation")?;
            echo_ns.push(nanos(seen.duration_since(start)));
            let now = Instant::now();
            receive(&output, None, now, now + KEY_PAUSE)?;
            if (index + 1).is_multiple_of(8) {
                rss_bytes.push(rss(&mut system, pid)?);
            }
        }
        // No Enter, request, tool, or provider action is sent. Ctrl+C clears
        // the nonempty draft; the following two Ctrl+C events can quit Pi.
        ensure!(child.poll()?.is_none(), "Pi exited before the quit test");
        for _ in 0..3 {
            writer.write_all(b"\x03")?;
            let deadline = Instant::now() + Duration::from_millis(110);
            loop {
                if child.poll()?.is_some() || Instant::now() >= deadline {
                    break;
                }
                thread::sleep(POLL);
            }
            if child.poll()?.is_some() {
                break;
            }
        }
        let status = child.wait_until(Instant::now() + EXIT_TIMEOUT)?;
        ensure!(status.success(), "Pi quit test failed: {status}");
        drop(output);
        drop(child);
        drop(writer);
        drop(pair.master);
        root.close()?;
        isolated_workspace.close()?;
        Ok(Arm {
            launch_to_marker_ns,
            echo_ns,
            rss_bytes,
            exit_code: status.exit_code(),
        })
    }

    #[derive(Serialize)]
    struct Pair {
        index: u16,
        order: &'static str,
        baseline: Arm,
        candidate: Arm,
    }

    #[derive(Debug, PartialEq, Eq, Serialize)]
    struct Quantiles {
        samples: usize,
        p50: u64,
        p95: u64,
        p99: u64,
    }

    fn quantiles(mut values: Vec<u64>) -> Quantiles {
        values.sort_unstable();
        let n = values.len();
        // Nearest-rank; raw samples are also retained for independent analysis.
        let at = |p: usize| values[n.saturating_mul(p).div_ceil(100).saturating_sub(1)];
        Quantiles {
            samples: n,
            p50: at(50),
            p95: at(95),
            p99: at(99),
        }
    }

    fn summarize<'a>(arms: impl Iterator<Item = &'a Arm> + Clone) -> Value {
        json!({
            "launch_to_marker_ns": quantiles(arms.clone().map(|a| a.launch_to_marker_ns).collect()),
            "echo_ns_pooled": quantiles(arms.clone().flat_map(|a| a.echo_ns.iter().copied()).collect()),
            "echo_ns_per_arm_p50": quantiles(arms.clone().map(|a| quantiles(a.echo_ns.clone()).p50).collect()),
            "sampled_peak_rss_bytes": quantiles(arms.map(|a| a.rss_bytes.iter().copied().max().unwrap_or(0)).collect()),
        })
    }

    fn compare(args: &Args, shape: Shape, root: &Path) -> Result<Value> {
        let shape_root = tempfile::tempdir_in(root)?;
        let workspace = shape_root.path().join("workspace");
        let fixture = shape_root.path().join("fixture.jsonl");
        write_fixture(&fixture, &workspace, shape)?;
        let marker = if shape.entries == 0 {
            EMPTY_PROMPT
        } else {
            TAIL
        };
        let timeout = Duration::from_secs(args.startup_timeout_secs);
        for binary in [&args.baseline, &args.candidate] {
            trial(binary, &workspace, &fixture, marker, timeout)
                .with_context(|| format!("{shape:?}, warmup {}", binary.display()))?;
        }
        let mut pairs = Vec::with_capacity(usize::from(args.pairs));
        for index in 0..args.pairs {
            let measure = |binary: &Path, arm: &str| {
                trial(binary, &workspace, &fixture, marker, timeout)
                    .with_context(|| format!("{shape:?}, pair {index}, {arm}"))
            };
            let (order, baseline, candidate) = if index % 2 == 0 {
                (
                    "AB",
                    measure(&args.baseline, "baseline")?,
                    measure(&args.candidate, "candidate")?,
                )
            } else {
                let candidate = measure(&args.candidate, "candidate")?;
                ("BA", measure(&args.baseline, "baseline")?, candidate)
            };
            pairs.push(Pair {
                index,
                order,
                baseline,
                candidate,
            });
        }
        Ok(json!({
            "shape": shape,
            "fixture_sha256": perf_build::sha256_file(&fixture)?,
            "fixture_bytes": fixture.metadata()?.len(),
            "warmups_per_binary": 1,
            "completed_arms": pairs.iter().flat_map(|p| [&p.baseline, &p.candidate])
                .filter(|a| a.exit_code == 0 && a.echo_ns.len() == KEYS.chars().count()).count(),
            "baseline": summarize(pairs.iter().map(|pair| &pair.baseline)),
            "candidate": summarize(pairs.iter().map(|pair| &pair.candidate)),
            "raw_pairs": pairs,
        }))
    }

    pub fn run() -> Result<()> {
        let mut args = Args::parse();
        ctrlc::set_handler(|| INTERRUPTED.store(true, Ordering::Relaxed))
            .context("install interrupt cleanup handler")?;
        args.baseline = args.baseline.canonicalize().context("resolve --baseline")?;
        args.candidate = args
            .candidate
            .canonicalize()
            .context("resolve --candidate")?;
        let baseline_sha = perf_build::sha256_file(&args.baseline)?;
        let candidate_sha = perf_build::sha256_file(&args.candidate)?;
        ensure!(baseline_sha != candidate_sha, "identical binaries");
        if args.pairs >= 8 {
            ensure!(
                [&args.binary_profile, &args.binary_features]
                    .iter()
                    .all(|field| field.as_ref().is_some_and(|s| !s.trim().is_empty())),
                "declare shared --binary-profile and --binary-features for evidence runs"
            );
        }
        // Avoid inheriting TMPDIR for the trial roots as well as for the children.
        let root = tempfile::Builder::new()
            .prefix("pi-long-session-")
            .tempdir_in("/tmp")?;
        let mut workloads = Vec::new();
        let canonical_root = root.path().canonicalize()?;
        for shape in shapes(&args.sizes)? {
            workloads.push(compare(&args, shape, &canonical_root)?);
        }
        let exe = std::env::current_exe()?;
        let report = json!({
            "schema":"pi.long_session_perf.pty.v1",
            "host":{"os":std::env::consts::OS, "arch":std::env::consts::ARCH,
                    "quiet_host_attested":args.quiet_host, "load_average":System::load_average().one},
            "probe_build":{"commit":option_env!("VERGEN_GIT_SHA"), "dirty":option_env!("VERGEN_GIT_DIRTY"),
                           "rustc":option_env!("VERGEN_RUSTC_SEMVER"), "profile":perf_build::profile_from_target_path(&exe),
                           "features":perf_build::compiled_feature_set(),
                           "target_dir":exe.ancestors().nth(3)},
            "binary_build_declared":{"profile":args.binary_profile,"features":args.binary_features},
            "baseline":{"path":args.baseline,"sha256":baseline_sha,"commit_declared":args.baseline_commit},
            "candidate":{"path":args.candidate,"sha256":candidate_sha,"commit_declared":args.candidate_commit},
            "controls":{"pairs_per_workload":args.pairs, "diagnostic_only":args.pairs < 8,
                        "rows":PTY_SIZE.rows,"cols":PTY_SIZE.cols,"keys":KEYS,
                        "startup_timeout_secs":args.startup_timeout_secs,
                        "settle_ms":SETTLE.as_millis(),"inter_key_pause_ms":KEY_PAUSE.as_millis(),
                        "key_timeout_ms":KEY_TIMEOUT.as_millis(), "rss_after_keys":[0,8,16,24]},
            "workloads":workloads,
        });
        root.close()?;
        let mut stdout = io::stdout().lock();
        serde_json::to_writer_pretty(&mut stdout, &report)?;
        writeln!(stdout)?;
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn tail_payload_is_identical_at_both_sizes_and_paragraph_counts() {
            let tail = |entries, older_paragraphs| {
                messages(Shape {
                    entries,
                    older_paragraphs,
                })
                .skip(entries - 20)
                .map(|row| row["message"].clone())
                .collect::<Vec<_>>()
            };
            assert_eq!(tail(20, 5), tail(1000, 5));
            assert_eq!(tail(20, 5), tail(4000, 35));
            assert_eq!(tail(4000, 5), tail(4000, 35));
        }

        #[test]
        fn quantiles_use_nearest_rank() {
            assert_eq!(
                quantiles((1..=100).rev().collect()),
                Quantiles {
                    samples: 100,
                    p50: 50,
                    p95: 95,
                    p99: 99
                },
            );
        }
    }
}
