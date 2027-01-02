//! Persistence regressions for explicit workdir attachment (bd-yutps).
#![recursion_limit = "256"]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use pi::model::{Message, UserContent, UserMessage};
use pi::sdk::{SessionOptions, create_agent_session};
use pi::session::Session;
use pi::session_workdir::{
    WORKDIR_BINDING_TYPE, attach_session_workdir, check_session_workdir, inspect_session_workdir,
    require_session_workdir,
};
use serde_json::json;

fn run_async<T>(future: impl std::future::Future<Output = T>) -> T {
    let reactor = asupersync::runtime::reactor::create_reactor().expect("reactor");
    let runtime = asupersync::runtime::RuntimeBuilder::current_thread()
        .with_reactor(reactor)
        .build()
        .expect("runtime");
    runtime.block_on(Box::pin(future))
}

async fn round_trip(root: &Path, extension: &str) {
    let original = root.join("original");
    let replacement = root.join("replacement");
    std::fs::create_dir(&original).expect("original directory");
    let path = root.join(format!("session.{extension}"));
    let mut session = Session::in_memory();
    session.header.cwd = original.to_str().expect("UTF-8 original").to_owned();
    session.session_dir = Some(root.to_path_buf());
    session.path = Some(path.clone());
    session.save().await.expect("initial save");
    let original_id = session.header.id.clone();
    let original_parent = session.header.parent_session.clone();
    std::fs::rename(&original, &replacement).expect("move workspace");

    assert!(require_session_workdir(&session).is_err());
    assert!(attach_session_workdir(&mut session, &replacement).expect("explicit attach"));
    session.save().await.expect("save attachment");
    drop(session);

    let mut reopened = Session::open(path.to_str().expect("UTF-8 path"))
        .await
        .expect("reopen");
    check_session_workdir(&reopened, &replacement).expect("binding survives persistence");
    assert_eq!(reopened.header.id, original_id);
    assert_eq!(reopened.header.parent_session, original_parent);
    assert_eq!(
        reopened.header.cwd,
        original.to_str().expect("UTF-8 original")
    );
    assert_eq!(reopened.path.as_deref(), Some(path.as_path()));
    let state = inspect_session_workdir(&reopened).expect("inspect");
    assert_eq!(state.original_cwd, original);
    assert_eq!(
        state.bound_cwd,
        replacement.canonicalize().expect("canonical replacement")
    );
    assert!(!attach_session_workdir(&mut reopened, &replacement).expect("idempotent attach"));
    assert_eq!(reopened.entries.iter().filter(|entry| matches!(
        entry,
        pi::session::SessionEntry::Custom(custom) if custom.custom_type == WORKDIR_BINDING_TYPE
    )).count(), 1);
}

#[test]
fn jsonl_attachment_survives_save_and_reopen() {
    let root = tempfile::tempdir().expect("tempdir");
    run_async(round_trip(root.path(), "jsonl"));
}

#[cfg(feature = "sqlite-sessions")]
#[test]
fn sqlite_attachment_survives_save_and_reopen() {
    let root = tempfile::tempdir().expect("tempdir");
    run_async(round_trip(root.path(), "sqlite"));
}

#[test]
fn rejected_target_leaves_persisted_jsonl_unchanged() {
    let root = tempfile::tempdir().expect("tempdir");
    run_async(async {
        let path = root.path().join("unchanged.jsonl");
        let mut session = Session::in_memory();
        session.header.cwd = root.path().to_str().expect("UTF-8 workdir").to_owned();
        session.session_dir = Some(root.path().to_path_buf());
        session.path = Some(path.clone());
        session.save().await.expect("initial save");
        let before = std::fs::read(&path).expect("original bytes");
        assert!(attach_session_workdir(&mut session, &root.path().join("not-found")).is_err());
        assert_eq!(std::fs::read(&path).expect("after bytes"), before);
        assert!(session.entries.is_empty());
    });
}

fn resumed_sdk_options(path: &Path) -> SessionOptions {
    SessionOptions {
        provider: Some("openai".to_string()),
        model: Some("gpt-4o".to_string()),
        api_key: Some("workdir-fixture-key".to_string()),
        session_path: Some(path.to_path_buf()),
        // The default is an ephemeral session (`no_session: true`), which by
        // design ignores `session_path` and bypasses saved-workdir recovery.
        no_session: false,
        enabled_tools: Some(vec!["read".to_string(), "write".to_string()]),
        ..SessionOptions::default()
    }
}

/// Supervised lazy-child environment and cases.
///
/// The two "binding outside the lazy active path" regressions need a session
/// above the V2 lazy hydration threshold, whose production default is 10,000
/// entries. A fixture of that size costs ~10,001 durable V2 segment appends
/// (`SessionStoreV2::append_entry` fsyncs per entry) — measured at tens of
/// seconds per test, which dominated this file's gate tail.
///
/// The lazy-selection branch under test (`entry_count > threshold` in
/// `select_v2_open_mode_for_resume`) is scale-independent, and the 10,000
/// constant itself is covered by unit tests of the selection logic in
/// `src/session.rs`. Each lazy case therefore runs in a supervised child
/// process of this binary with `PI_SESSION_V2_LAZY_THRESHOLD` scaled down and
/// builds an equally valid small fixture (binding + archive entries + a
/// branch user message). Everything the cases verify is preserved: lazy
/// `ActivePath` selection, the binding's exclusion from the partially hydrated
/// runtime view, saved-metadata discovery on resume, saved-workspace secrets
/// blocking, and workspace/additional-root restoration. The child owns its
/// environment, so the parent process and every other test keep the
/// production default.
const LAZY_CHILD_ENV: &str = "PI_SESSION_WORKDIR_LAZY_CHILD";
const LAZY_CHILD_THRESHOLD_ENV: &str = "PI_SESSION_V2_LAZY_THRESHOLD";
const LAZY_CHILD_THRESHOLD: &str = "5";
/// Archive entries above the child threshold: the fixture total (binding +
/// archives + user message) must exceed the threshold so resume selects the
/// lazy `ActivePath` hydration.
const LAZY_CHILD_ARCHIVE_ENTRIES: usize = 10;

/// Small lazy fixture metadata rooted inside a test-owned temp dir.
struct SmallLazyFixture {
    path: PathBuf,
    workspace: PathBuf,
    additional: PathBuf,
    original: PathBuf,
    session_id: String,
    original_cwd: String,
    selected_leaf: Option<String>,
    entry_count: usize,
}

fn build_small_lazy_fixture(root: &Path) -> SmallLazyFixture {
    let workspace = root.join("workspace");
    std::fs::create_dir_all(workspace.join(".pi")).expect("replacement workspace");
    let additional = root.join("additional-workspace");
    std::fs::create_dir(&additional).expect("additional workspace");
    let second = root.join("second-attachment");
    std::fs::create_dir(&second).expect("second attachment workspace");
    std::fs::write(workspace.join("probe.txt"), "saved workspace content")
        .expect("workspace probe");
    std::fs::write(
        workspace.join("AGENTS.md"),
        "WORKDIR_FIXTURE: use the recovered project context.",
    )
    .expect("project instructions");
    std::fs::write(
        workspace.join(".pi/settings.json"),
        r#"{"secrets":{"mode":"block","extra_patterns":["WORKDIR-[0-9]{6}"]}}"#,
    )
    .expect("project configuration");

    let original = root.join("moved-away");
    let path = root.join("saved.jsonl");
    let mut source = Session::in_memory();
    source.header.cwd = original.to_str().expect("UTF-8 original").to_owned();
    source.path = Some(path.clone());
    source.session_dir = Some(root.to_path_buf());
    source.set_additional_roots(&[
        additional.clone(),
        root.join("missing-additional-workspace"),
    ]);
    attach_session_workdir(&mut source, &workspace).expect("explicit attachment");
    // Keep the binding on an omitted branch: relying on the decoded runtime
    // view would incorrectly select the missing original directory.
    for index in 0..LAZY_CHILD_ARCHIVE_ENTRIES {
        source.append_custom_entry("fixture_archive".to_string(), Some(json!(index)));
    }
    source.reset_leaf();
    source.append_model_message(Message::User(UserMessage {
        content: UserContent::Text("resume this branch".to_string()),
        timestamp: 1,
    }));
    let fixture = SmallLazyFixture {
        original_cwd: source.header.cwd.clone(),
        session_id: source.header.id.clone(),
        selected_leaf: source.leaf_id().map(str::to_owned),
        entry_count: source.entries.len(),
        path,
        workspace: workspace.canonicalize().expect("canonical workspace"),
        additional,
        original,
    };
    run_async(async {
        source.save().await.expect("save lazy source");
    });
    pi::session::create_v2_sidecar_from_jsonl(&fixture.path).expect("create V2 sidecar");
    fixture
}

/// Run one lazy case in a supervised child of this binary with the scaled-
/// down lazy threshold. The child writes its trace to a log; the deadline
/// bounds nontermination and is not a performance threshold.
fn supervise_lazy_child(test_name: &str, case: &str) {
    let log = tempfile::NamedTempFile::new().expect("child diagnostic log");
    let output = log.reopen().expect("open diagnostic output");
    let mut child = std::process::Command::new(std::env::current_exe().expect("test executable"))
        .args(["--exact", test_name, "--nocapture"])
        .env(LAZY_CHILD_ENV, case)
        .env(LAZY_CHILD_THRESHOLD_ENV, LAZY_CHILD_THRESHOLD)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(
            output.try_clone().expect("clone output handle"),
        ))
        .stderr(std::process::Stdio::from(output))
        .spawn()
        .expect("spawn supervised lazy child");
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll supervised child") {
            break status;
        }
        if started.elapsed() > Duration::from_secs(120) {
            let _ = child.kill();
            let _ = child.wait();
            let trace = std::fs::read_to_string(log.path()).unwrap_or_default();
            panic!("lazy child {case} failed to return; last phase identifies the stall:\n{trace}");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let trace = std::fs::read_to_string(log.path()).expect("read child trace");
    assert!(
        status.success(),
        "lazy child {case} failed: {status}\n{trace}"
    );
}

/// The resume assertion suite shared by the non-lazy SDK tests and the copied
/// lazy fixture: resuming by path alone must recover the saved workdir
/// binding, its project configuration, and its additional roots.
#[allow(clippy::too_many_lines)]
async fn assert_sdk_resume_binds_saved_workspace(
    path: &Path,
    workspace: &Path,
    additional: &Path,
    original: &Path,
    source_id: &str,
    source_cwd: &str,
) {
    let process_cwd = std::env::current_dir().expect("process cwd");
    let mut options = resumed_sdk_options(path);
    options.workspace_trusted = true;
    let mut handle = create_agent_session(options)
        .await
        .expect("resume bound workspace");
    assert_eq!(std::env::current_dir().expect("unchanged cwd"), process_cwd);
    assert!(
        handle
            .session()
            .agent
            .system_prompt()
            .expect("system prompt")
            .contains("WORKDIR_FIXTURE")
    );
    assert!(
        handle
            .session_mut()
            .agent
            .secrets_transform_outbound_text("WORKDIR-123456")
            .is_err(),
        "project configuration must come from the saved workspace"
    );
    let tools = handle.session().agent.shared_tools().snapshot();
    let read = tools
        .get("read")
        .expect("read tool")
        .execute("workdir-read", json!({"path": "probe.txt"}), None)
        .await
        .expect("read in bound workspace");
    assert!(!read.is_error);
    assert!(
        serde_json::to_string(&read)
            .unwrap()
            .contains("saved workspace content")
    );
    let write = tools
        .get("write")
        .expect("write tool")
        .execute(
            "workdir-write",
            json!({"path": "continued.txt", "content": "continued in the attached workspace"}),
            None,
        )
        .await
        .expect("write in bound workspace");
    assert!(!write.is_error);
    assert_eq!(
        std::fs::read_to_string(workspace.join("continued.txt")).expect("bound output"),
        "continued in the attached workspace"
    );
    assert_eq!(
        handle
            .workspace()
            .expect("restored workspace")
            .additional_roots(),
        vec![
            additional
                .canonicalize()
                .expect("canonical additional root")
        ]
    );
    let extra_output = additional.join("continued.txt");
    let write = tools
        .get("write")
        .expect("write tool")
        .execute(
            "workdir-additional-write",
            json!({"path": extra_output, "content": "continued in the restored additional root"}),
            None,
        )
        .await
        .expect("write in restored additional root");
    assert!(!write.is_error);
    handle
        .remove_workspace_root(&additional)
        .await
        .expect("revoke root");
    assert!(
        tools
            .get("write")
            .expect("write tool")
            .execute(
                "workdir-revoked-write",
                json!({"path": extra_output, "content": "must not be written"}),
                None,
            )
            .await
            .is_err(),
        "restored tool handles must observe root revocation immediately"
    );
    assert_eq!(
        std::fs::read_to_string(&extra_output).expect("additional output"),
        "continued in the restored additional root"
    );
    assert!(!original.exists());
    let header = handle
        .with_session(|session| session.header.clone())
        .await
        .unwrap();
    assert_eq!(header.id, source_id);
    assert_eq!(header.cwd, source_cwd, "original provenance stays intact");
    assert!(handle.shutdown_owned_resources().await.completed_cleanly());
}

// The resume assertion suite this drives is inherently a large future in
// debug builds; the same shape is already baseline-warned across this file's
// unchanged tests, and the suite must stay one awaitable unit.
#[allow(clippy::large_futures)]
async fn sdk_resumes_attached_workspace(root: &Path, extension: &str) {
    let replacement = root.join("replacement");
    let additional = root.join("additional-workspace");
    std::fs::create_dir_all(replacement.join(".pi")).expect("replacement workspace");
    std::fs::create_dir(&additional).expect("additional workspace");
    std::fs::write(replacement.join("probe.txt"), "saved workspace content")
        .expect("workspace probe");
    std::fs::write(
        replacement.join("AGENTS.md"),
        "WORKDIR_FIXTURE: use the recovered project context.",
    )
    .expect("project instructions");
    std::fs::write(
        replacement.join(".pi/settings.json"),
        r#"{"secrets":{"mode":"block","extra_patterns":["WORKDIR-[0-9]{6}"]}}"#,
    )
    .expect("project configuration");
    let path = root.join(format!("saved.{extension}"));
    let original = root.join("moved-away");
    let mut source = Session::in_memory();
    source.header.cwd = original.to_str().expect("UTF-8 original").to_owned();
    source.path = Some(path.clone());
    source.session_dir = Some(root.to_path_buf());
    source.set_additional_roots(&[
        additional.clone(),
        root.join("missing-additional-workspace"),
    ]);
    attach_session_workdir(&mut source, &replacement).expect("explicit attachment");
    source.reset_leaf();
    source.append_model_message(Message::User(UserMessage {
        content: UserContent::Text("resume this branch".to_string()),
        timestamp: 1,
    }));
    let source_id = source.header.id.clone();
    let source_cwd = source.header.cwd.clone();
    source.save().await.expect("save source session");
    assert_sdk_resume_binds_saved_workspace(
        &path,
        &replacement,
        &additional,
        &original,
        &source_id,
        &source_cwd,
    )
    .await;
}

/// Child case: SDK resume must find the workdir binding even though the
/// partially hydrated runtime view omits it.
fn sdk_resume_lazy_child() {
    let root = tempfile::tempdir().expect("lazy resume root");
    let fixture = build_small_lazy_fixture(root.path());

    // The small fixture still selects lazy ActivePath hydration: a partial
    // open hydrates the active branch only, and the binding stays outside it.
    let partial = run_async(async {
        Session::open(fixture.path.to_str().expect("UTF-8 path"))
            .await
            .expect("lazy native open")
    });
    assert!(
        partial.entries.len() < fixture.entry_count,
        "fixture must exercise a partially hydrated runtime"
    );
    assert!(!partial.entries.iter().any(|entry| matches!(
        entry,
        pi::session::SessionEntry::Custom(custom)
            if custom.custom_type == WORKDIR_BINDING_TYPE
    )));

    run_async(assert_sdk_resume_binds_saved_workspace(
        &fixture.path,
        &fixture.workspace,
        &fixture.additional,
        &fixture.original,
        &fixture.session_id,
        &fixture.original_cwd,
    ));
}

/// Child case: explicit reattachment must hydrate the latest binding that is
/// outside the active path, and the saved metadata must resolve to it.
fn explicit_reattachment_lazy_child() {
    let root = tempfile::tempdir().expect("reattach root");
    let fixture = build_small_lazy_fixture(root.path());
    let second = root.path().join("second-attachment");
    run_async(async {
        let mut partial = Session::open(fixture.path.to_str().expect("UTF-8 path"))
            .await
            .expect("open partial source");
        assert!(partial.entries.len() < fixture.entry_count);
        assert!(attach_session_workdir(&mut partial, &second).expect("reattach lazy session"));
        assert_eq!(partial.entries.len(), fixture.entry_count + 1);
        let pi::session::SessionEntry::Custom(binding) = partial.entries.last().unwrap() else {
            unreachable!("attachment must be a custom entry");
        };
        assert_eq!(binding.base.parent_id, fixture.selected_leaf);
        assert_eq!(binding.custom_type, WORKDIR_BINDING_TYPE);
        assert_eq!(
            binding.data.as_ref().expect("binding data")["previousCwd"],
            fixture.workspace.display().to_string()
        );
        assert_eq!(partial.header.cwd, fixture.original_cwd);
        partial.save().await.expect("persist latest attachment");
        let saved = pi::session_workdir::inspect_saved_session_workdir(&fixture.path)
            .await
            .expect("saved attachment metadata");
        assert_eq!(
            saved
                .resolve_runtime_cwd(None)
                .expect("resolve reattachment"),
            second.canonicalize().unwrap()
        );
    });
}

#[test]
fn sdk_resume_uses_saved_workspace_for_configuration_and_real_tools() {
    let root = tempfile::tempdir().expect("tempdir");
    run_async(sdk_resumes_attached_workspace(root.path(), "jsonl"));
}

#[test]
fn sdk_resume_finds_a_workdir_binding_outside_the_lazy_active_path() {
    if let Ok(case) = std::env::var(LAZY_CHILD_ENV) {
        match case.as_str() {
            "resume" => sdk_resume_lazy_child(),
            other => panic!("unknown lazy child case: {other}"),
        }
        return;
    }
    supervise_lazy_child(
        "sdk_resume_finds_a_workdir_binding_outside_the_lazy_active_path",
        "resume",
    );
}

#[test]
fn explicit_reattachment_hydrates_the_latest_binding_outside_the_active_path() {
    if let Ok(case) = std::env::var(LAZY_CHILD_ENV) {
        match case.as_str() {
            "reattach" => explicit_reattachment_lazy_child(),
            other => panic!("unknown lazy child case: {other}"),
        }
        return;
    }
    supervise_lazy_child(
        "explicit_reattachment_hydrates_the_latest_binding_outside_the_active_path",
        "reattach",
    );
}

#[cfg(feature = "sqlite-sessions")]
#[test]
fn sdk_resume_uses_saved_sqlite_workspace_for_real_tools() {
    let root = tempfile::tempdir().expect("tempdir");
    run_async(sdk_resumes_attached_workspace(root.path(), "sqlite"));
}

#[test]
fn sdk_resume_rejects_other_or_missing_workspaces_before_project_startup() {
    let root = tempfile::tempdir().expect("tempdir");
    run_async(async {
        let bound = root.path().join("bound");
        let unrelated = root.path().join("unrelated");
        std::fs::create_dir(&bound).expect("bound workspace");
        std::fs::create_dir_all(unrelated.join(".pi")).expect("unrelated workspace");
        // A cwd check after config loading would return a parse error instead
        // of the named mismatch, or could start project extensions first.
        std::fs::write(unrelated.join(".pi/settings.json"), "{invalid config")
            .expect("malformed unrelated config");
        let path = root.path().join("saved.jsonl");
        let mut source = Session::in_memory();
        source.header.cwd = bound.to_str().expect("UTF-8 bound").to_owned();
        source.path = Some(path.clone());
        source.session_dir = Some(root.path().to_path_buf());
        source.save().await.expect("save source");
        let original_bytes = std::fs::read(&path).expect("source bytes");
        for use_workspace_handle in [false, true] {
            let mut options = resumed_sdk_options(&path);
            options.workspace_trusted = true;
            if use_workspace_handle {
                options.workspace = Some(pi::workspace::WorkspaceHandle::single(&unrelated));
            } else {
                options.working_directory = Some(unrelated.clone());
            }
            let error = create_agent_session(options)
                .await
                .err()
                .expect("reject mismatch");
            assert!(
                error.to_string().contains("PI_SESSION_WORKDIR_MISMATCH"),
                "{error}"
            );
            assert_eq!(
                std::fs::read(&path).expect("source unchanged"),
                original_bytes
            );
        }
        std::fs::rename(&bound, root.path().join("moved-bound")).expect("move workspace");
        let error = create_agent_session(resumed_sdk_options(&path))
            .await
            .err()
            .expect("reject missing workspace");
        assert!(
            error.to_string().contains("PI_SESSION_WORKDIR_UNAVAILABLE"),
            "{error}"
        );
        assert_eq!(
            std::fs::read(&path).expect("source unchanged"),
            original_bytes
        );
    });
}

#[test]
fn sdk_new_explicit_session_file_records_the_requested_workspace() {
    let root = tempfile::tempdir().expect("tempdir");
    run_async(async {
        let workspace = root.path().join("workspace");
        std::fs::create_dir(&workspace).expect("workspace");
        let path = root.path().join("new.jsonl");
        let mut options = resumed_sdk_options(&path);
        options.working_directory = Some(workspace.clone());
        let handle = create_agent_session(options)
            .await
            .expect("create explicit session");
        assert_eq!(
            handle
                .with_session(|session| session.header.cwd.clone())
                .await
                .unwrap(),
            workspace.to_str().expect("UTF-8 workspace")
        );
        assert!(handle.shutdown_owned_resources().await.completed_cleanly());
        let saved = Session::open(path.to_str().expect("UTF-8 path"))
            .await
            .expect("reopen new session");
        check_session_workdir(&saved, &workspace).expect("new session bound to SDK cwd");
    });
}

#[test]
fn sdk_explicit_workspace_roots_survive_save_and_resume_without_a_handle() {
    let root = tempfile::tempdir().expect("tempdir");
    run_async(async {
        let primary = root.path().join("primary");
        let additional = root.path().join("additional");
        std::fs::create_dir(&primary).expect("primary workspace");
        std::fs::create_dir(&additional).expect("additional workspace");
        let probe = additional.join("probe.txt");
        std::fs::write(&probe, "persisted additional workspace").expect("additional probe");
        let path = root.path().join("explicit-roots.jsonl");
        let mut workspace = pi::workspace::WorkspaceHandle::single(&primary);
        workspace.add_root(&additional);
        let mut options = resumed_sdk_options(&path);
        options.working_directory = Some(primary.clone());
        options.workspace = Some(workspace);
        let handle = create_agent_session(options)
            .await
            .expect("new SDK session");
        {
            let cx = pi::agent_cx::AgentCx::for_request();
            let mut stored = handle
                .session()
                .session
                .lock(cx.cx())
                .await
                .expect("session lock");
            stored.save().await.expect("save explicit workspace roots");
        }
        drop(handle);

        let resumed = create_agent_session(resumed_sdk_options(&path))
            .await
            .expect("resume with only the saved path");
        assert_eq!(
            resumed
                .workspace()
                .expect("restored handle")
                .additional_roots(),
            vec![
                additional
                    .canonicalize()
                    .expect("canonical additional root")
            ]
        );
        let tools = resumed.session().agent.shared_tools().snapshot();
        let read = tools
            .get("read")
            .expect("read tool")
            .execute("read-restored-explicit-root", json!({"path": probe}), None)
            .await
            .expect("read restored additional workspace");
        assert!(!read.is_error);
        assert!(
            serde_json::to_string(&read)
                .expect("read output")
                .contains("persisted additional workspace")
        );
    });
}
