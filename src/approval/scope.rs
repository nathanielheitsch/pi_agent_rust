//! Syntax checks for relative paths in a submitted plan. No access grants.

const MAX_PATH_BYTES: usize = 1024;
const MAX_COMPONENTS: usize = 64;

pub(super) fn validate_path(path: &str) -> Result<&str, &'static str> {
    let invalid = "files contains an unsupported, ambiguous or over-budget relative path";
    if path.is_empty()
        || path.len() > MAX_PATH_BYTES
        || path.trim() != path
        || path.chars().any(char::is_control)
        || path.contains([
            '\\', ':', '~', '$', '?', '[', ']', '{', '}', '\"', '\'', '`', '#',
        ])
    {
        return Err(invalid);
    }
    let path = path.strip_prefix("./").unwrap_or(path);
    let pattern = path.strip_suffix('/').unwrap_or(path);
    let components: Vec<_> = pattern.split('/').collect();
    if components.is_empty() || components.len() > MAX_COMPONENTS {
        return Err(invalid);
    }
    if components.iter().any(|part| {
        part.is_empty()
            || *part == "."
            || *part == ".."
            || part.ends_with(['.', ' '])
            || (*part != "**" && part.contains("**"))
            || reserved_device(part)
    }) {
        return Err(invalid);
    }
    Ok(path)
}

fn reserved_device(component: &str) -> bool {
    let stem = component.split('.').next().unwrap_or_default();
    let upper = stem.to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || upper
            .strip_prefix("COM")
            .or_else(|| upper.strip_prefix("LPT"))
            .is_some_and(|number| {
                matches!(number, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
            })
}

#[cfg(test)]
mod tests {
    use super::super::append_files_declaration;
    use serde_json::json;

    #[test]
    fn files_input_preserves_globs_directory_paths_and_visible_format() {
        let plan = "Goal: inspect files. Steps: review them and verify.";
        let result =
            append_files_declaration(plan, &json!(["src/**/*.rs", "docs/*/", "exact/file.txt"]))
                .unwrap();
        assert!(result.ends_with("Files: [\"src/**/*.rs\",\"docs/*/\",\"exact/file.txt\"]"));
    }

    #[test]
    fn files_input_rejects_parent_traversal() {
        assert!(append_files_declaration("Plan text", &json!(["src/../secret"])).is_err());
    }
}
