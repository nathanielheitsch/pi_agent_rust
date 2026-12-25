//! Incremental layout of the active reply. Completed transcript entries have
//! their own cache; this one lives only until the reply is flushed or reset.

use super::{apply_compact_spacing, wrap_body_block};
use ftui::text::Line;
use ftui_extras::markdown::{MarkdownRenderer, MarkdownTheme};

/// A blank line commits an ordinary paragraph. Don't checkpoint lists, blocks,
/// references (a definition later in the document can resolve an earlier link),
/// or text that can change `render_streaming`'s synthetic closing delimiters.
/// Inline code and emphasis are safe when their completion counts are neutral.
fn independent_paragraph(text: &str) -> bool {
    text.starts_with(char::is_alphabetic)
        && !text.contains(['\n', '\r', '[', '<', '$', '\\'])
        && !text.contains("```")
        && text.matches('`').count().is_multiple_of(2)
        && text.matches('*').count().is_multiple_of(2)
        && text.matches("**").count().is_multiple_of(2)
}

/// Only checkpoint complete top-level fences. Even inside code, FTUI counts
/// delimiters across the entire source when synthesizing streaming closers.
/// Require the first backtick after the opener to start the exact closing
/// line, and a blank line after it. Blank lines *inside* code are harmless.
fn independent_fence(source: &str) -> Option<usize> {
    let (language, body) = source.strip_prefix("```")?.split_once('\n')?;
    if !language.bytes().all(|b| b.is_ascii_alphanumeric())
        || matches!(
            language.to_ascii_lowercase().as_str(),
            "mermaid" | "math" | "latex" | "tex"
        )
    {
        return None;
    }
    let (code, closing) = body.split_at(body.find('`')?);
    if !code.ends_with('\n') || code.contains(['\r', '[', '$', '*']) {
        return None;
    }
    let rest = closing.strip_prefix("```\n\n")?;
    Some(source.len() - rest.len())
}

#[derive(Default)]
pub(super) struct ReplyLayout {
    width: u16,
    compact: bool,
    rendered_bytes: usize,
    stable_bytes: usize,
    stable_rows: usize,
    after_fence: bool,
    rows: Vec<Line<'static>>,
}

impl ReplyLayout {
    /// The caller appends sanitized deltas and resets this cache whenever the
    /// buffer is cleared or taken. No prefix hashing or string copy per frame.
    pub(super) fn render(
        &mut self,
        source: &str,
        width: u16,
        compact: bool,
        md: &MarkdownRenderer,
        theme: &MarkdownTheme,
    ) -> &[Line<'static>] {
        if (self.width, self.compact) != (width, compact) {
            *self = Self {
                width,
                compact,
                ..Self::default()
            };
        }
        if self.rendered_bytes != source.len() {
            self.rows.truncate(self.stable_rows);
            let mut end = self.stable_bytes;
            let mut after_fence = self.after_fence;
            while end < source.len() {
                let tail = &source[end..];
                if let Some(len) = independent_fence(tail) {
                    end += len;
                    after_fence = true;
                } else if let Some((paragraph, _)) = tail.split_once("\n\n")
                    && independent_paragraph(paragraph)
                {
                    end += paragraph.len() + 2;
                    after_fence = false;
                } else {
                    break;
                }
            }
            // pulldown-cmark's reference expansion limit depends on total
            // document bytes. A stand-in changes that limit for long replies.
            if end > 0 && source[end..].contains('[') {
                self.rows.clear();
                self.stable_bytes = 0;
                self.stable_rows = 0;
                self.after_fence = false;
                end = 0;
            }
            if end > self.stable_bytes {
                self.append(&source[self.stable_bytes..end], md, theme);
                self.stable_bytes = end;
                self.stable_rows = self.rows.len();
                self.after_fence = after_fence;
            }
            if end < source.len() {
                self.append(&source[end..], md, theme);
            }
            self.rendered_bytes = source.len();
        }
        &self.rows
    }

    fn append(&mut self, fragment: &str, md: &MarkdownRenderer, theme: &MarkdownTheme) {
        // The renderer inserts inter-block spacing when the *next* block
        // starts. Preserve the preceding block's compact-spacing boundary
        // with a single stand-in row. Discard it *before* narrow wrapping.
        let continued = !self.rows.is_empty();
        let rendered = if !continued {
            md.render_streaming(fragment)
        } else if self.after_fence {
            md.render_streaming(&format!("```\nx\n```\n\n{fragment}"))
        } else {
            md.render_streaming(&format!("x\n\n{fragment}"))
        };
        let mut lines = if self.compact {
            apply_compact_spacing(rendered.lines(), theme)
        } else {
            rendered.lines().to_vec()
        };
        if continued {
            lines.remove(0);
        }
        wrap_body_block(&mut lines, usize::from(self.width), theme);
        self.rows.extend(lines);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hint::black_box;
    use std::time::Instant;

    fn fresh(
        source: &str,
        width: u16,
        compact: bool,
        md: &MarkdownRenderer,
        theme: &MarkdownTheme,
    ) -> Vec<Line<'static>> {
        let rendered = md.render_streaming(source);
        let mut lines = if compact {
            apply_compact_spacing(rendered.lines(), theme)
        } else {
            rendered.lines().to_vec()
        };
        wrap_body_block(&mut lines, usize::from(width), theme);
        lines
    }

    #[test]
    fn streaming_styled_rows_match_fresh_at_every_character() {
        let theme = MarkdownTheme::default();
        let md = MarkdownRenderer::new(theme.clone());
        let prefix = "First **bold** paragraph with `tokens`.\n\n日本語 and café 👋.\n\n";
        for suffix in [
            "Another paragraph.\n\n# Heading\n\nAfter.",
            "```rust\nfn x() {}\n```\n\n```unclosed",
            "a | b\n---|---\n1 | 2\n",
            "[foo]\n\n[foo]: https://example.org",
            "*em* $math$ and **unfinished",
            "Single\n----\n\n1. list\n2. item\n",
            "\n\n    indented\n\n> quote",
            "[^a]\n\n[^a]: note",
        ] {
            let source = format!("{prefix}{suffix}");
            for compact in [true, false] {
                let mut layout = ReplyLayout::default();
                for (i, c) in source.char_indices() {
                    let fragment = &source[..i + c.len_utf8()];
                    assert_eq!(
                        layout.render(fragment, 17, compact, &md, &theme),
                        fresh(fragment, 17, compact, &md, &theme),
                        "{fragment:?} compact={compact}"
                    );
                }
                if !suffix.contains('[') {
                    assert!(layout.stable_bytes >= prefix.len());
                }
                for (width, mode) in [(17, compact), (43, compact), (43, !compact)] {
                    assert_eq!(
                        layout.render(&source, width, mode, &md, &theme),
                        fresh(&source, width, mode, &md, &theme)
                    );
                }
            }
        }
    }

    #[test]
    fn streaming_fences_commit_only_complete_independent_blocks() {
        let theme = MarkdownTheme::default();
        let md = MarkdownRenderer::new(theme.clone());
        let code = "```rust\nfn example() {\n\n    café(\"日本語👋\");\n}\n```\n\n";
        for tail in [
            "Ordinary text.\n\nMore.",
            "```\na\n```\n\n# Heading",
            "```rust\nunclosed\n\nlet n = 1;",
            "````rust\nx\n```\n\ny\n````\n\n",
            "~~~js\nvar x;\n~~~\n\n",
            "```sh\necho $a * `date`\n```\n\n",
            "```math\nx\n```\n\n",
            "[x][r]\n\n[r]: https://example.org",
        ] {
            let source = format!("{code}{tail}");
            for (width, compact) in [(1, true), (12, true), (40, false)] {
                let mut layout = ReplyLayout::default();
                for (i, ch) in source.char_indices() {
                    let fragment = &source[..i + ch.len_utf8()];
                    assert_eq!(
                        layout.render(fragment, width, compact, &md, &theme),
                        fresh(fragment, width, compact, &md, &theme),
                        "{fragment:?} at {width}, compact={compact}"
                    );
                    if fragment.len() <= code.len() {
                        assert_eq!(layout.after_fence, fragment == code);
                    }
                }
                assert_eq!(
                    layout.render(&source, 35, !compact, &md, &theme),
                    fresh(&source, 35, !compact, &md, &theme)
                );
            }
        }
    }

    #[test]
    fn long_reference_expansion_uses_original_document_budget() {
        let theme = MarkdownTheme::default();
        let md = MarkdownRenderer::new(theme.clone());
        let mut layout = ReplyLayout::default();
        let prefix = "A short line.\n\n".repeat(8000);
        layout.render(&prefix, 90, true, &md, &theme);
        let links = "[x][r] ".repeat(110);
        let path = "a".repeat(980);
        let source = format!("{prefix}{links}\n\n[r]: https://example.org/{path}");
        assert_eq!(
            layout.render(&source, 90, true, &md, &theme),
            fresh(&source, 90, true, &md, &theme)
        );
    }

    #[test]
    #[ignore = "manual performance comparison"]
    fn long_session_perf_streaming_layout() {
        let theme = MarkdownTheme::default();
        let md = MarkdownRenderer::new(theme.clone());
        for (kind, part) in [
            ("prose", "The next iteration consumes another token.\n\n"),
            ("inline", "The **next** iteration calls `parse()`.\n\n"),
            ("fallback", "```rust\nfn example() {}\n```\n\n"),
        ] {
            for size in [8192_usize, 32768] {
                let source = part.repeat(size.div_ceil(part.len()));
                let run = |incremental: bool, verify: bool| {
                    let mut layout = ReplyLayout::default();
                    let start = Instant::now();
                    for end in (256..=size).step_by(256) {
                        let fragment = &source[..end];
                        if incremental {
                            let rows = layout.render(fragment, 100, true, &md, &theme);
                            if verify {
                                assert_eq!(rows, fresh(fragment, 100, true, &md, &theme));
                            }
                            black_box(rows);
                        } else {
                            black_box(fresh(fragment, 100, true, &md, &theme));
                        }
                    }
                    start.elapsed().as_nanos()
                };
                run(true, true);
                for pair in 0..8 {
                    let first = pair % 2 == 1;
                    for incremental in [first, !first] {
                        let ns = run(incremental, false);
                        println!(
                            "layout {kind} bytes={size} pair={pair} incremental={incremental} ns={ns}"
                        );
                    }
                }
            }
        }
    }
}
