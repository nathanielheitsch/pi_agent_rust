//! Render explicit plan file lists as part of the text presented for review.

use serde_json::Value;

#[path = "approval/scope.rs"]
mod paths;

const MAX_ENTRIES: usize = 128;

pub(super) fn append_files_declaration(plan: &str, files: &Value) -> Result<String, &'static str> {
    let files = files
        .as_array()
        .ok_or("files must be an array of relative path strings")?;
    if files.is_empty() || files.len() > MAX_ENTRIES {
        return Err("files must contain between 1 and 128 entries");
    }
    let mut entries = Vec::with_capacity(files.len());
    for file in files {
        let entry = file.as_str().ok_or("every files entry must be a string")?;
        entries.push(paths::validate_path(entry)?);
    }
    let declaration = serde_json::to_string(&entries).map_err(|_| "cannot encode files")?;
    if plan.len() + "\n\nFiles: ".len() + declaration.len() > super::MAX_PLAN_BYTES {
        return Err("plan plus files exceeds the 256 KiB UTF-8 limit");
    }
    if plan.lines().any(|line| {
        line.trim()
            .split_once(':')
            .is_some_and(|(key, _)| key.eq_ignore_ascii_case("files"))
    }) {
        return Err("use files or one top-level Files: declaration, not both");
    }
    Ok(format!("{plan}\n\nFiles: {declaration}"))
}
