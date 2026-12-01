use super::*;

fn record(id: &str, parent: Option<&str>, content: Value) -> Value {
    json!({
        "type":"message", "id":id, "parentId":parent,
        "timestamp":"2026-10-13T00:00:00Z",
        "message":{"role":"user", "content":content, "timestamp":0}
    })
}

fn source(root: &Path, records: &[Value], leaf: &str) -> PathBuf {
    let path = root.join("source.jsonl");
    let mut header = serde_json::to_value(Session::in_memory().header).unwrap();
    header["id"] = json!("original-session");
    header["cwd"] = json!(root.to_str().unwrap());
    header["leafId"] = json!(leaf);
    header["parentSession"] = json!("old-grandparent.jsonl");
    let mut bytes = serde_json::to_vec(&header).unwrap();
    bytes.push(b'\n');
    for record in records {
        serde_json::to_writer(&mut bytes, record).unwrap();
        bytes.push(b'\n');
    }
    std::fs::write(&path, bytes).unwrap();
    path
}

fn rows(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn assistant(id: &str, parent: &str, calls: &[&str]) -> Value {
    let content: Vec<_> = calls
        .iter()
        .map(|call| {
            json!({
                "type":"toolCall", "id":call, "name":"read", "arguments":{"path":"photo.png"}
            })
        })
        .collect();
    json!({
        "type":"message", "id":id, "parentId":parent,
        "timestamp":"2026-10-13T00:00:00Z",
        "message":{
            "role":"assistant", "content":content, "provider":"fixture", "model":"fixture",
            "api":"openai-completions", "stopReason":"toolUse", "timestamp":0,
            "usage":crate::model::Usage::default()
        }
    })
}

fn tool_result(id: &str, parent: &str, call: &str) -> Value {
    json!({
        "type":"message", "id":id, "parentId":parent,
        "timestamp":"2026-10-13T00:00:00Z",
        "message":{
            "role":"toolResult", "toolCallId":call, "toolName":"read", "isError":false,
            "content":[{"type":"image", "mimeType":"image/png", "data":"not-inspected"}],
            "timestamp":0
        }
    })
}

#[test]
fn fork_preserves_all_branches_global_metadata_and_forward_parents_with_new_identity() {
    let directory = tempfile::tempdir().unwrap();
    let global = json!({
        "type":"custom", "id":"global", "timestamp":"2026-10-13T00:00:00Z",
        "customType":"extension-state", "data":{"keep":true}
    });
    let records = [
        record("chosen", Some("root"), json!("chosen 日本語")),
        record("other", Some("root"), json!("other branch")),
        record(
            "root",
            None,
            json!([
                {"type":"text", "text":"original text"},
                {"type":"media", "mimeType":"audio/wav", "data":{"missing":true}}
            ]),
        ),
        global.clone(),
    ];
    let source = source(directory.path(), &records, "chosen");
    let original = std::fs::read(&source).unwrap();
    let report = Session::recover_text(&source).unwrap();
    let output = directory.path().join("recovered.jsonl");
    let id = Session::fork_recovered_text(&source, &output, None).unwrap();
    let copied = rows(&output);
    assert_ne!(id, "original-session");
    assert_eq!(copied[0]["id"], id);
    assert!(copied[0].get("parentSession").is_none());
    assert_eq!(copied[0]["cwd"], directory.path().to_str().unwrap());
    assert_eq!(copied[1]["id"], "root");
    assert_eq!(copied[2], records[0]);
    assert_eq!(copied[3], records[1]);
    assert_eq!(copied[4], global);
    assert_eq!(copied[1]["message"]["content"][0]["text"], "original text");
    assert_eq!(copied[1]["message"]["content"][1]["type"], "text");
    let notice = copied.last().unwrap();
    assert_eq!(copied[0]["leafId"], notice["id"]);
    assert_eq!(notice["parentId"], "chosen");
    assert_eq!(notice["message"]["customType"], PROVENANCE);
    assert_eq!(
        notice["message"]["details"]["sourceSha256"],
        report.source_sha256()
    );
    assert_eq!(
        notice["message"]["details"]["sourceSessionId"],
        "original-session"
    );
    assert_eq!(notice["message"]["details"]["omittedAttachments"], 1);
    assert!(
        notice["message"]["content"]
            .as_str()
            .unwrap()
            .contains("not newly verified")
    );
    let native: Vec<_> = copied[1..]
        .iter()
        .map(|row| SessionEntry::deserialize(row).unwrap())
        .collect();
    crate::session::validate_session_entry_graph(&native).unwrap();
    assert_eq!(std::fs::read(&source).unwrap(), original);
    assert!(!crate::session::attachments::sidecar_path(&source).exists());
    assert!(!crate::session::attachments::sidecar_path(&output).exists());
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 2);
}

#[test]
fn explicit_branch_and_root_select_without_discarding_any_history() {
    let directory = tempfile::tempdir().unwrap();
    let source = source(
        directory.path(),
        &[
            record("one", None, json!("one")),
            record("two", Some("one"), json!("two")),
        ],
        "two",
    );
    for (name, selection, expected) in [
        ("saved.jsonl", None, json!("two")),
        ("earlier.jsonl", Some("one"), json!("one")),
        ("root.jsonl", Some(""), Value::Null),
    ] {
        let output = directory.path().join(name);
        Session::fork_recovered_text(&source, &output, selection).unwrap();
        let copied = rows(&output);
        assert_eq!(copied.len(), 4);
        assert_eq!(copied.last().unwrap()["parentId"], expected);
        assert_eq!(copied[1]["id"], "one");
        assert_eq!(copied[2]["id"], "two");
    }
}

#[test]
fn complete_parallel_tools_keep_ids_arguments_results_and_visible_media_omissions() {
    let directory = tempfile::tempdir().unwrap();
    let records = [
        record("start", None, json!("inspect photos")),
        assistant("calls", "start", &["call-a", "call-b"]),
        tool_result("second", "calls", "call-b"),
        tool_result("first", "second", "call-a"),
    ];
    let source = source(directory.path(), &records, "first");
    let output = directory.path().join("copy.jsonl");
    Session::fork_recovered_text(&source, &output, None).unwrap();
    let copied = rows(&output);
    assert_eq!(
        copied[2], records[1],
        "historical tool call is not rewritten or re-executed"
    );
    assert_eq!(copied[3]["message"]["toolCallId"], "call-b");
    assert_eq!(copied[4]["message"]["toolCallId"], "call-a");
    for result in &copied[3..5] {
        assert_eq!(result["message"]["content"][0]["type"], "text");
        assert!(
            result["message"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("not inspected")
        );
    }
}

#[test]
fn unfinished_duplicate_and_unmatched_tool_batches_refuse_without_fabrication() {
    let cases = [
        vec![assistant("calls", "start", &["a"])],
        vec![assistant("calls", "start", &["a", "a"])],
        vec![
            assistant("calls", "start", &["a"]),
            tool_result("wrong", "calls", "b"),
        ],
        vec![tool_result("orphan", "start", "a")],
        vec![
            assistant("calls", "start", &["a"]),
            record("later", Some("calls"), json!("next")),
        ],
    ];
    for tail in cases {
        let directory = tempfile::tempdir().unwrap();
        let mut records = vec![record("start", None, json!("request"))];
        records.extend(tail);
        let leaf = records.last().unwrap()["id"].as_str().unwrap();
        let source = source(directory.path(), &records, leaf);
        let original = std::fs::read(&source).unwrap();
        let output = directory.path().join("copy.jsonl");
        assert!(Session::fork_recovered_text(&source, &output, None).is_err());
        assert!(!output.exists());
        assert_eq!(std::fs::read(&source).unwrap(), original);
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
        // Choosing a complete ancestor is explicit; the incomplete branch is
        // still retained as history, never repaired with a fictional result.
        Session::fork_recovered_text(&source, &output, Some("start")).unwrap();
        assert_eq!(rows(&output).last().unwrap()["parentId"], "start");
    }
}

#[test]
fn missing_selection_bad_extension_and_malformed_source_publish_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let source = source(directory.path(), &[record("id", None, json!("text"))], "id");
    for (name, selected) in [("copy.jsonl", Some("unknown")), ("wrong.sqlite", None)] {
        let output = directory.path().join(name);
        assert!(Session::fork_recovered_text(&source, &output, selected).is_err());
        assert!(!output.exists());
    }
    let malformed = directory.path().join("malformed.jsonl");
    std::fs::write(&malformed, b"{not json}\n").unwrap();
    let output = directory.path().join("malformed-copy.jsonl");
    assert!(Session::fork_recovered_text(&malformed, &output, None).is_err());
    assert!(!output.exists());
    assert_eq!(std::fs::read(&malformed).unwrap(), b"{not json}\n");
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 2);
}

#[test]
fn source_existing_copy_and_hardlink_are_never_replaced() {
    let directory = tempfile::tempdir().unwrap();
    let source = source(directory.path(), &[record("id", None, json!("keep"))], "id");
    let original = std::fs::read(&source).unwrap();
    assert!(Session::fork_recovered_text(&source, &source, None).is_err());
    let alias = directory.path().join("alias.jsonl");
    std::fs::hard_link(&source, &alias).unwrap();
    assert!(Session::fork_recovered_text(&source, &alias, None).is_err());
    let output = directory.path().join("copy.jsonl");
    Session::fork_recovered_text(&source, &output, None).unwrap();
    let copied = std::fs::read(&output).unwrap();
    assert!(Session::fork_recovered_text(&source, &output, Some("")).is_err());
    assert_eq!(std::fs::read(&output).unwrap(), copied);
    assert_eq!(std::fs::read(&source).unwrap(), original);
    assert_eq!(std::fs::read(alias).unwrap(), original);
}

#[test]
fn existing_and_late_sidecars_refuse_without_touching_their_contents() {
    for kind in ["blobs", "v2", "lock"] {
        let directory = tempfile::tempdir().unwrap();
        let source = source(directory.path(), &[record("id", None, json!("keep"))], "id");
        let output = directory.path().join("copy.jsonl");
        let sidecar = match kind {
            "blobs" => crate::session::attachments::sidecar_path(&output),
            "v2" => crate::session_store_v2::v2_sidecar_path(&output),
            _ => output.with_extension("jsonl.lock"),
        };
        std::fs::write(&sidecar, b"retain old artifact").unwrap();
        assert!(Session::fork_recovered_text(&source, &output, None).is_err());
        assert!(!output.exists());
        assert_eq!(std::fs::read(sidecar).unwrap(), b"retain old artifact");
    }
    let directory = tempfile::tempdir().unwrap();
    let source = source(directory.path(), &[record("id", None, json!("keep"))], "id");
    let report = Session::recover_text(source).unwrap();
    let owner = AgentCx::for_request();
    let prepared = PreparedCopy::new(&report, None, &owner).unwrap();
    let output = directory.path().join("late.jsonl");
    let sidecar = crate::session::attachments::sidecar_path(&output);
    let result = publish_new_file(&output, &owner, require_unused_sidecars, |file| {
        prepared.write(&report, file, &owner)?;
        std::fs::write(&sidecar, b"late artifact")?;
        Ok(())
    });
    assert!(result.is_err());
    assert!(!output.exists());
    assert_eq!(std::fs::read(sidecar).unwrap(), b"late artifact");
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 2);
}

#[test]
fn cancellation_after_preparation_does_not_publish_the_copy() {
    let directory = tempfile::tempdir().unwrap();
    let source = source(directory.path(), &[record("id", None, json!("keep"))], "id");
    let report = Session::recover_text(source).unwrap();
    let owner = AgentCx::for_request();
    let prepared = PreparedCopy::new(&report, None, &owner).unwrap();
    owner.cancel_with(
        asupersync::types::CancelKind::User,
        Some("abandon recovery fork"),
    );
    let output = directory.path().join("copy.jsonl");
    assert!(prepared.publish(&report, &output, &owner).is_err());
    assert!(!output.exists());
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[test]
fn folded_copy_cancellation_after_final_validation_publishes_nothing() {
    use crate::session_recovery::tests::{folded_session, session_records, transcript};

    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.jsonl");
    let output = directory.path().join("copy.jsonl");
    let (header, records) = session_records(&folded_session());
    let original = transcript(&source, &header, &records);
    let report = Session::recover_text(&source).unwrap();
    let owner = AgentCx::for_request();
    let prepared =
        PreparedCopy::new(&report, None, &owner).expect("complete final candidate validated");
    owner.cancel_with(
        asupersync::types::CancelKind::User,
        Some("cancel folded copy"),
    );
    assert!(prepared.publish(&report, &output, &owner).is_err());
    assert!(!output.exists());
    assert_eq!(std::fs::read(&source).unwrap(), original);
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn copy_is_private_and_dangling_destination_or_blob_links_are_preserved() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    let directory = tempfile::tempdir().unwrap();
    let source = source(directory.path(), &[record("id", None, json!("keep"))], "id");
    let output = directory.path().join("copy.jsonl");
    Session::fork_recovered_text(&source, &output, None).unwrap();
    assert_eq!(
        std::fs::metadata(&output).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let absent = directory.path().join("absent");
    let link = directory.path().join("linked.jsonl");
    symlink(&absent, &link).unwrap();
    assert!(Session::fork_recovered_text(&source, &link, None).is_err());
    let output = directory.path().join("stale.jsonl");
    let sidecar = crate::session::attachments::sidecar_path(&output);
    symlink(&absent, &sidecar).unwrap();
    assert!(Session::fork_recovered_text(&source, &output, None).is_err());
    assert!(!output.exists());
    assert!(!absent.exists());
    assert!(
        std::fs::symlink_metadata(link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(
        std::fs::symlink_metadata(sidecar)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

fn run_async<T>(future: impl std::future::Future<Output = T>) -> T {
    asupersync::runtime::RuntimeBuilder::current_thread()
        .build()
        .expect("recovery test runtime")
        .block_on(future)
}

#[test]
fn valid_v4_recovered_copy_reopens_unfolds_and_preserves_source_and_archive() {
    use crate::session_recovery::tests::{folded_session, session_records, transcript};

    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.jsonl");
    let output = directory.path().join("recovered.jsonl");
    let mut session = folded_session();
    session.header.cwd = directory.path().to_string_lossy().into_owned();
    let fold_id = session.newest_active_fold_id().unwrap();
    let (header, records) = session_records(&session);
    let original = transcript(&source, &header, &records);
    let original_fold = records.last().unwrap();
    session
        .unfold_latest(&fold_id)
        .expect("original full projection");
    let expected = serde_json::to_value(session.to_messages_for_current_path()).unwrap();

    Session::fork_recovered_text(&source, &output, None).expect("recover folded v4");
    let copied = rows(&output);
    assert_eq!(copied[0]["version"], 4);
    assert_eq!(&copied[records.len()], original_fold);
    let mut reopened =
        run_async(Session::open(output.to_str().unwrap())).expect("open recovered v4");
    assert_eq!(reopened.fold_replay_failure(), None);
    assert_eq!(
        reopened.newest_active_fold_id().as_deref(),
        Some(fold_id.as_str())
    );
    reopened
        .unfold_latest(&fold_id)
        .expect("unfold recovered archive");
    let restored = reopened.to_messages_for_current_path();
    let expected_len = expected.as_array().unwrap().len();
    assert_eq!(
        serde_json::to_value(&restored[..expected_len]).unwrap(),
        expected
    );
    assert_eq!(
        restored.len(),
        expected_len + 1,
        "only the recovery notice is new"
    );
    assert!(
        serde_json::to_string(restored.last().unwrap())
            .unwrap()
            .contains("text-only recovery copy")
    );
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 2);
    run_async(reopened.save()).expect("persist unfolded recovery copy");
    let resumed = run_async(Session::open(output.to_str().unwrap())).expect("reopen unfolded copy");
    assert_eq!(resumed.fold_replay_failure(), None);
    assert_eq!(
        serde_json::to_value(resumed.to_messages_for_current_path()).unwrap(),
        serde_json::to_value(restored).unwrap()
    );
    assert_eq!(std::fs::read(&source).unwrap(), original);
    // Native save deliberately retains its advisory lock; recovery itself
    // published exactly two files above, with no staging or sidecar debris.
    let mut files = std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    files.sort();
    assert_eq!(
        files,
        ["recovered.jsonl", "recovered.jsonl.lock", "source.jsonl"]
    );
}

#[test]
fn invalid_fold_sources_publish_no_copy_or_staging_and_never_touch_source() {
    use crate::session_recovery::tests::{invalid_fold_cases, transcript};

    for (name, header, records, expected) in invalid_fold_cases() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.jsonl");
        let output = directory.path().join("recovered.jsonl");
        let original = transcript(&source, &header, &records);
        let error = Session::fork_recovered_text(&source, &output, None).expect_err(name);
        let message = error.to_string();
        assert!(message.contains(expected), "{name}: {message}");
        assert!(!output.exists(), "{name}");
        assert_eq!(std::fs::read(&source).unwrap(), original, "{name}");
        assert_eq!(
            std::fs::read_dir(directory.path()).unwrap().count(),
            1,
            "{name}"
        );
    }
}

#[test]
fn explicit_invalid_nonterminal_selection_refuses_before_staging_the_notice() {
    use crate::session_recovery::tests::{repaired_terminal_with_invalid_ancestor, transcript};

    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.jsonl");
    let output = directory.path().join("recovered.jsonl");
    let (header, records, invalid_leaf) = repaired_terminal_with_invalid_ancestor();
    let original = transcript(&source, &header, &records);
    Session::recover_text(&source).expect("the complete graph's terminal path is valid");
    let error = Session::fork_recovered_text(&source, &output, Some(&invalid_leaf))
        .expect_err("notice cannot make an invalid retained window legal");
    assert!(error.to_string().contains("PI_FOLD_INTEGRITY"));
    assert!(!output.exists());
    assert_eq!(std::fs::read(&source).unwrap(), original);
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[test]
fn v4_root_selection_preserves_all_fold_branches_without_changing_version() {
    use crate::session_recovery::tests::{folded_session, session_records, transcript};

    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.jsonl");
    let output = directory.path().join("recovered.jsonl");
    let (header, records) = session_records(&folded_session());
    let original = transcript(&source, &header, &records);
    Session::fork_recovered_text(&source, &output, Some("")).expect("explicit root");
    let copied = rows(&output);
    assert_eq!(copied[0]["version"], 4);
    assert_eq!(copied.last().unwrap()["parentId"], Value::Null);
    assert_eq!(&copied[1..=records.len()], &records);
    let reopened = run_async(Session::open(output.to_str().unwrap())).expect("root copy opens");
    assert_eq!(reopened.newest_active_fold_id(), None);
    assert_eq!(reopened.to_messages_for_current_path().len(), 1);
    assert_eq!(std::fs::read(&source).unwrap(), original);
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 2);
}

#[test]
fn media_omission_outside_archive_preserves_valid_v4_fold_and_never_opens_sidecars() {
    use crate::session_recovery::tests::{folded_session, session_records, transcript, user};

    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.jsonl");
    let output = directory.path().join("recovered.jsonl");
    let session = folded_session();
    let (mut header, mut records) = session_records(&session);
    let fold = records.last().unwrap().clone();
    records.push(user(
        "media-tail",
        session.leaf_id(),
        json!([
            {"type":"text", "text":"native suffix"},
            {"type":"media", "mimeType":"audio/wav", "data":{"missing":true}}
        ]),
    ));
    header["leafId"] = json!("media-tail");
    let original = transcript(&source, &header, &records);
    let report = Session::recover_text(&source).expect("omit suffix media");
    assert_eq!(report.omissions().len(), 1);
    Session::fork_recovered_text(&source, &output, None).expect("v4 media recovery copy");
    let copied = rows(&output);
    assert_eq!(copied[0]["version"], 4);
    assert_eq!(
        copied.iter().find(|row| row["type"] == "context_fold"),
        Some(&fold)
    );
    let mut reopened =
        run_async(Session::open(output.to_str().unwrap())).expect("copy opens without media");
    reopened.unfold_latest("").expect("archive still unfolds");
    assert_eq!(reopened.fold_replay_failure(), None);
    let text = serde_json::to_string(&reopened.to_messages_for_current_path()).unwrap();
    assert!(text.contains("media omitted by read-only session recovery"));
    assert!(text.contains("old private prefix"));
    assert_eq!(std::fs::read(&source).unwrap(), original);
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 2);
}

#[test]
fn recovery_notice_is_counted_in_the_complete_candidate_work_budget() {
    use crate::session_recovery::tests::{session_records, transcript};

    const SHARED_MESSAGES: usize = 256;
    const TERMINALS: usize = 318;
    const WORK_LIMIT: usize = 1_000_000;
    // Canonical charges: 4 per indexed row, 11 per fold source path step,
    // 12 per fold-bearing terminal step, 2 per fold-free root terminal.
    let base_work = 4 * (SHARED_MESSAGES + 1 + TERMINALS)
        + 11 * (SHARED_MESSAGES + 1)
        + 12 * TERMINALS * (SHARED_MESSAGES + 2);
    let independent_roots = (WORK_LIMIT - base_work) / 6;
    let source_work = base_work + 6 * independent_roots;
    let notice_work = 4 + 12 * (SHARED_MESSAGES + 2);
    assert_eq!(source_work, 999_999);
    assert!(source_work + notice_work > WORK_LIMIT);

    let mut session = Session::in_memory();
    session.header.version = Some(crate::session::context_fold::FOLD_SESSION_VERSION);
    for index in 0..SHARED_MESSAGES {
        session.append_message(crate::session::SessionMessage::User {
            content: crate::model::UserContent::Text(format!(
                "shared turn {index} {}",
                "text ".repeat(10)
            )),
            timestamp: Some(0),
        });
    }
    session
        .fold_oldest(
            1,
            &crate::compaction::CompactionPrivacy::from_settings(None),
        )
        .unwrap();
    let fold_id = session.leaf_id().unwrap().to_string();
    for index in 0..TERMINALS {
        assert!(session.navigate_to(&fold_id));
        session.append_message(crate::session::SessionMessage::User {
            content: crate::model::UserContent::Text(format!("terminal {index}")),
            timestamp: Some(0),
        });
    }
    for index in 0..independent_roots {
        session.reset_leaf();
        session.append_message(crate::session::SessionMessage::User {
            content: crate::model::UserContent::Text(format!("independent root {index}")),
            timestamp: Some(0),
        });
    }
    assert!(session.navigate_to(&fold_id));
    crate::session::validate_session_entry_graph(&session.entries).unwrap();
    crate::session::context_fold::validate_entries(session.header.version, &session.entries)
        .expect("production validator admits the source, not just the accounting estimate");
    let (header, records) = session_records(&session);
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.jsonl");
    let destination = directory.path().join("copy.jsonl");
    let original = transcript(&source, &header, &records);
    Session::recover_text(&source).expect("source is recoverable at the production cap");

    // Independently verify the real validator's boundary with a notice-shaped
    // row, before exercising the publication path against that same boundary.
    session.append_message(crate::session::SessionMessage::User {
        content: crate::model::UserContent::Text("notice-shaped terminal".to_string()),
        timestamp: Some(0),
    });
    let error =
        crate::session::context_fold::validate_entries(session.header.version, &session.entries)
            .expect_err("one additional terminal exceeds the canonical aggregate budget");
    assert!(error.to_string().contains("PI_FOLD_LIMIT"));
    let error = Session::fork_recovered_text(&source, &destination, None)
        .expect_err("the real recovery notice must also count before staging");
    assert!(error.to_string().contains("PI_FOLD_LIMIT"));
    assert!(!destination.exists());
    assert_eq!(std::fs::read(&source).unwrap(), original);
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
}
