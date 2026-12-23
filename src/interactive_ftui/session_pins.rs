//! Sessions pinned to the top of the `/resume` list (OMP `/pin`).
//!
//! The pinned session ids live in `<agent dir>/pinned-sessions.json` as a
//! JSON array. A missing or unreadable file means nothing is pinned, and a
//! pin whose session no longer exists changes nothing.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

const PINS_FILE: &str = "pinned-sessions.json";

fn pins_path(agent_dir: &Path) -> PathBuf {
    agent_dir.join(PINS_FILE)
}

/// The pinned session ids.
pub fn load_pinned(agent_dir: &Path) -> HashSet<String> {
    std::fs::read_to_string(pins_path(agent_dir))
        .ok()
        .and_then(|text| serde_json::from_str::<Vec<String>>(&text).ok())
        .map(|ids| ids.into_iter().collect())
        .unwrap_or_default()
}

/// Pin `session_id`, or unpin it if it was pinned; returns whether it is
/// pinned now. The file is replaced atomically (write a temp file, rename).
pub fn toggle_pin(agent_dir: &Path, session_id: &str) -> std::io::Result<bool> {
    use std::io::Write as _;
    std::fs::create_dir_all(agent_dir)?;
    let mut pinned = load_pinned(agent_dir);
    if !pinned.remove(session_id) {
        pinned.insert(session_id.to_string());
    }
    let mut ids: Vec<&String> = pinned.iter().collect();
    ids.sort();
    let json = serde_json::to_string_pretty(&ids).map_err(std::io::Error::other)?;
    let path = pins_path(agent_dir);
    let tmp = agent_dir.join(format!("{PINS_FILE}.{}.tmp", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(&tmp)?.write_all(json.as_bytes())?;
    std::fs::rename(&tmp, &path)?;
    Ok(pinned.contains(session_id))
}

/// Stable partition: pinned sessions first, each group keeping the caller's
/// order (recency).
pub fn sort_pinned_first<T, S: std::hash::BuildHasher>(
    items: Vec<T>,
    pinned: &HashSet<String, S>,
    id: impl Fn(&T) -> &str,
) -> Vec<T> {
    if pinned.is_empty() {
        return items;
    }
    let (mut top, rest): (Vec<T>, Vec<T>) = items
        .into_iter()
        .partition(|item| pinned.contains(id(item)));
    top.extend(rest);
    top
}

pub(super) fn index_for(session_dir: Option<&Path>) -> crate::session_index::SessionIndex {
    use crate::session_index::SessionIndex;
    session_dir.map_or_else(SessionIndex::new, SessionIndex::for_sessions_root)
}

/// The `/resume` picker rows for `cwd`, newest first with pinned sessions
/// on top and marked, as `(label, session path)`.
///
/// Read from the session index each time, so sessions saved and pins set
/// during this run show up. Index failures degrade to an empty list.
pub fn resume_entries(
    cwd: &str,
    pins_dir: &Path,
    index: &crate::session_index::SessionIndex,
) -> Vec<(String, String)> {
    let pinned = load_pinned(pins_dir);
    sort_pinned_first(
        index.list_existing_sessions(cwd).unwrap_or_default(),
        &pinned,
        |meta| meta.id.as_str(),
    )
    .into_iter()
    .map(|meta| {
        let pin = if pinned.contains(&meta.id) {
            "📌 "
        } else {
            ""
        };
        let label = match &meta.name {
            Some(name) => format!("{pin}{name} · {} msgs", meta.message_count),
            None => format!("{pin}{} · {} msgs", meta.id, meta.message_count),
        };
        (label, meta.path)
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_toggle_persist_and_sort_first() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(load_pinned(dir.path()).is_empty());
        assert!(toggle_pin(dir.path(), "b").expect("pin b"));
        assert!(toggle_pin(dir.path(), "d").expect("pin d"));
        assert_eq!(
            load_pinned(dir.path()),
            HashSet::from([String::from("b"), String::from("d")])
        );
        assert!(!toggle_pin(dir.path(), "d").expect("unpin d"));
        let pinned = load_pinned(dir.path());
        assert_eq!(pinned, HashSet::from([String::from("b")]));

        let sessions = vec!["a", "b", "c", "gone"];
        assert_eq!(
            sort_pinned_first(sessions, &pinned, |s| *s),
            ["b", "a", "c", "gone"]
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(pins_path(dir.path()))
                .expect("stat")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // A corrupt file reads as nothing pinned rather than failing.
        std::fs::write(pins_path(dir.path()), "not json").expect("write");
        assert!(load_pinned(dir.path()).is_empty());
    }

    #[test]
    fn resume_picker_reads_current_workspace_and_pins_on_each_open() {
        let dir = tempfile::tempdir().expect("tempdir");
        let index = crate::session_index::SessionIndex::for_sessions_root(dir.path());
        let rows = || resume_entries("/demo", dir.path(), &index);
        std::fs::write(dir.path().join("unindexed.jsonl"), b"").expect("standalone file");
        assert!(rows().is_empty());
        assert!(!dir.path().join("session-index.sqlite").exists());

        for (id, cwd, modified) in [
            ("old", "/demo", 1),
            ("new", "/demo", 2),
            ("other", "/alt", 3),
        ] {
            index
                .upsert_session_meta(crate::session_index::SessionMeta {
                    path: format!("/{id}.jsonl"),
                    id: id.to_string(),
                    cwd: cwd.to_string(),
                    timestamp: "2026-01-01T00:00:00.000Z".to_string(),
                    message_count: 2,
                    last_modified_ms: modified,
                    size_bytes: 1,
                    name: None,
                })
                .expect("seed session index");
        }
        let sessions = rows();
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].1, "/new.jsonl");
        assert!(toggle_pin(dir.path(), "old").expect("pin old"));
        let pinned = rows();
        assert_eq!(pinned.len(), 2);
        assert_eq!(pinned[0].0, "📌 old · 2 msgs");
        assert_eq!(pinned[0].1, "/old.jsonl");
        assert_eq!(pinned[1], sessions[0]);
    }
}
