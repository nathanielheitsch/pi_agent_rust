//! Measure changed entries before resolving a tail-relative window. Keep the
//! cumulative row ends even when the corresponding styled lines are evicted.

use super::{
    CardState, EntryRole, PiFtuiModel, TranscriptEntry, apply_compact_spacing, collapsed_thinking,
    push_card_block, push_role_block, wrap_body_block,
};
use ftui::text::{Line, Text};
use ftui_extras::markdown::{MarkdownRenderer, MarkdownTheme};
use std::collections::VecDeque;

type Rows = Vec<Line<'static>>;

#[derive(Default)]
struct Block {
    revision: u64,
    end: usize,
    rows: Option<Rows>,
    measured_on: u64,
}

#[derive(Default)]
pub(super) struct TranscriptLayout {
    width: u16,
    revision: Option<u64>,
    pass: u64,
    first_pending: Option<usize>,
    blocks: Vec<Block>,
    resident: VecDeque<usize>,
    row_count: usize,
}

impl TranscriptLayout {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    /// Retain at most a scrolling margin or the visible working set, whichever
    /// is larger. Never evict a visible block to make room for its neighbour.
    fn remember(&mut self, index: usize, rows: Rows, pinned: std::ops::Range<usize>) {
        const ROW_BUDGET: usize = 2048;
        let added = rows.len();
        self.row_count += added;
        if let Some(old) = self.blocks[index].rows.replace(rows) {
            self.row_count -= old.len();
            if old.len() >= added {
                return;
            }
        } else {
            self.resident.push_back(index);
        }
        while self.row_count > ROW_BUDGET {
            let Some(pos) = self.resident.iter().position(|i| !pinned.contains(i)) else {
                break;
            };
            let Some(victim) = self.resident.remove(pos) else {
                break;
            };
            if let Some(old) = self.blocks[victim].rows.take() {
                self.row_count -= old.len();
            }
        }
    }

    fn measure(&mut self, frame: &FrameLayout<'_>) -> usize {
        let model = frame.model;
        let count = model.transcript.len();
        if self.width != frame.width {
            self.clear();
            self.width = frame.width;
        }
        self.pass += 1;
        // Every append consumes exactly one revision. Mutating, merging or
        // removing a card consumes extra revisions, forcing a recheck of the
        // stored heights, not a re-render of the unchanged prefix.
        let appended = count.saturating_sub(self.blocks.len());
        let append_only = self
            .revision
            .is_some_and(|revision| model.transcript_revision - revision == appended as u64);
        let first = if append_only {
            self.first_pending.unwrap_or(self.blocks.len())
        } else {
            0
        };
        if count < self.blocks.len() {
            self.resident.retain(|&i| i < count);
            for block in self.blocks.drain(count..) {
                self.row_count -= block.rows.map_or(0, |rows| rows.len());
            }
        }
        self.first_pending = None;
        let mut rendered = 0;
        // Save each old boundary before changing it: subsequent unchanged
        // blocks keep their height even when a preceding block grew.
        let mut old_start = self.start(first);
        self.revision = Some(model.transcript_revision);
        for (index, entry) in model.transcript.iter().enumerate().skip(first) {
            let pending = entry.card == Some(CardState::Pending);
            if pending {
                // Spinner glyphs are frame-dependent, including their wrap.
                self.first_pending.get_or_insert(index);
            }
            let previous_end = self.blocks.get(index).map_or(0, |block| block.end);
            if !pending
                && self
                    .blocks
                    .get(index)
                    .is_some_and(|b| b.revision == entry.revision)
            {
                let height = previous_end - old_start;
                self.blocks[index].end = self.start(index) + height;
            } else {
                let rows = frame.block(entry);
                if index == self.blocks.len() {
                    self.blocks.push(Block::default());
                }
                self.blocks[index].revision = entry.revision;
                self.blocks[index].end = self.start(index) + rows.len();
                self.blocks[index].measured_on = self.pass;
                self.remember(index, rows, index..index + 1);
                rendered += 1;
            }
            old_start = previous_end;
        }
        rendered
    }

    fn start(&self, index: usize) -> usize {
        index.checked_sub(1).map_or(0, |i| self.blocks[i].end)
    }
}

struct FrameLayout<'a> {
    model: &'a PiFtuiModel,
    width: u16,
    compact: bool,
    md: MarkdownRenderer,
    theme: MarkdownTheme,
}

impl<'a> FrameLayout<'a> {
    fn new(model: &'a PiFtuiModel, width: u16) -> Self {
        let theme = MarkdownTheme::default();
        let md = MarkdownRenderer::new(theme.clone())
            .table_max_width(PiFtuiModel::table_width_for(width));
        Self {
            model,
            width,
            compact: model.markdown_spacing == crate::config::MarkdownSpacing::Compact,
            md,
            theme,
        }
    }

    fn block(&self, entry: &TranscriptEntry) -> Rows {
        let Some(state) = entry.card else {
            return self.role(entry.role, &entry.text);
        };
        let mut rows = Vec::new();
        push_card_block(
            &mut rows,
            state,
            &entry.text,
            entry.detail.as_ref(),
            entry.diff_styled,
            entry.group_count,
            &self.model.palette,
            self.model.spinner.current_frame,
            self.model.tools_expanded,
        );
        wrap_body_block(&mut rows, usize::from(self.width), &self.theme);
        rows
    }

    fn role(&self, role: EntryRole, text: &str) -> Rows {
        let summary;
        let text = if role == EntryRole::Thinking && !self.model.show_thinking {
            summary = collapsed_thinking(text);
            &summary
        } else {
            text
        };
        let mut rows = Vec::new();
        push_role_block(&mut rows, role, text, &self.model.palette, &self.md);
        if self.compact && role == EntryRole::Assistant {
            rows = apply_compact_spacing(&rows, &self.theme);
        }
        wrap_body_block(&mut rows, usize::from(self.width), &self.theme);
        rows
    }
}

impl PiFtuiModel {
    pub(super) fn conversation_window(
        &self,
        width: u16,
        visible: usize,
        scroll: usize,
    ) -> Text<'static> {
        let frame = FrameLayout::new(self, width);
        let mut cache = self.render_cache.borrow_mut();
        let mut rendered = cache.measure(&frame);
        let thinking = self.thinking.trim();
        let thoughts = if thinking.is_empty() {
            Vec::new()
        } else {
            frame.role(EntryRole::Thinking, thinking)
        };
        let mut reply = self.reply_layout.borrow_mut();
        let tail = reply.render(
            &self.streaming,
            width,
            frame.compact,
            &frame.md,
            &frame.theme,
        );
        let settled = cache.start(cache.blocks.len());
        let total = settled + thoughts.len() + tail.len();
        self.rendered_total_lines.set(total);
        let offset = total.saturating_sub(visible.saturating_add(scroll));
        let end = offset + visible.min(total - offset);
        let mut lines = Vec::with_capacity(end - offset);
        let mut append = |start: usize, rows: &[Line<'static>]| {
            let from = offset.saturating_sub(start).min(rows.len());
            let to = end.saturating_sub(start).min(rows.len());
            lines.extend_from_slice(&rows[from..to]);
        };
        let first = cache.blocks.partition_point(|b| b.end <= offset);
        let last = cache.blocks.partition_point(|b| b.end < end);
        for index in first..cache.blocks.len() {
            let start = cache.start(index);
            if start >= end {
                break;
            }
            if let Some(rows) = &cache.blocks[index].rows {
                append(start, rows);
            } else {
                let rows = frame.block(&self.transcript[index]);
                append(start, &rows);
                if cache.blocks[index].measured_on != cache.pass {
                    rendered += 1;
                }
                cache.remember(index, rows, first..last + 1);
            }
        }
        append(settled, &thoughts);
        append(settled + thoughts.len(), tail);
        self.render_stats
            .set((rendered, self.transcript.len() - rendered));
        Text::from_lines(lines)
    }

    #[cfg(test)]
    pub(super) fn conversation_text(&self, width: u16) -> Text<'static> {
        self.conversation_window(width, usize::MAX, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hint::black_box;
    use std::time::Instant;

    fn history(count: usize) -> PiFtuiModel {
        let mut model = PiFtuiModel::new(std::sync::mpsc::channel().1);
        for n in (0..count).rev() {
            model.push_entry(
                EntryRole::Assistant,
                format!("Answer **{n}**.\n\n{}", "More `text` here.\n\n".repeat(9)),
            );
        }
        model
    }

    fn check_windows(model: &PiFtuiModel, width: u16) {
        // A fresh, full, unindexed render. No cache, windowing or incremental
        // streaming logic is shared with the code under test.
        let frame = FrameLayout::new(model, width);
        let mut all: Rows = model
            .transcript
            .iter()
            .flat_map(|entry| frame.block(entry))
            .collect();
        if !model.thinking.trim().is_empty() {
            all.extend(frame.role(EntryRole::Thinking, model.thinking.trim()));
        }
        if !model.streaming.is_empty() {
            let rendered = frame.md.render_streaming(&model.streaming);
            let mut rows = if frame.compact {
                apply_compact_spacing(rendered.lines(), &frame.theme)
            } else {
                rendered.lines().to_vec()
            };
            wrap_body_block(&mut rows, usize::from(width), &frame.theme);
            all.extend(rows);
        }
        for scroll in [0, 1, 19, all.len() / 2, all.len(), 0] {
            let start = all.len().saturating_sub(27 + scroll);
            let window = model.conversation_window(width, 27, scroll);
            assert_eq!(window.lines(), &all[start..(start + 27).min(all.len())]);
            assert_eq!(model.rendered_total_lines.get(), all.len());
        }
    }

    #[test]
    fn viewport_tracks_revisions_evictions_and_active_reply() {
        let mut model = history(300);
        check_windows(&model, 45);
        assert!(model.render_cache.borrow().row_count <= 2048);
        model.transcript[150].text = "Changed height".repeat(160);
        model.transcript[150].revision = model.next_revision();
        check_windows(&model, 45);
        model.thinking.push_str("ongoing thoughts");
        model.streaming.push_str("First paragraph.\n\n");
        check_windows(&model, 45);
        model.streaming.push_str("中 **α**\n\n```rust\nlet x = 1;");
        check_windows(&model, 22);
        let size = model.streaming.len();
        model.flush_stream();
        model.streaming.push_str(&"z".repeat(size));
        check_windows(&model, 22);
        model.apply_conversation_reset(Vec::new(), None);
        check_windows(&model, 22);
    }

    #[test]
    fn grouped_read_preserves_history_and_large_visible_blocks_stay_hot() {
        let mut model = history(300);
        model.push_tool_card("a", "read", "read");
        model.finish_tool_card("a", "read", true, None, false);
        model.push_tool_card("b", "read", "read");
        let _ = model.conversation_window(80, 27, 0);
        model.finish_tool_card("b", "read", true, None, false);
        let _ = model.conversation_window(80, 27, 0);
        assert_eq!(model.render_stats.get(), (1, 300));
        model.push_entry(EntryRole::User, "line\n".repeat(2050));
        model.push_entry(EntryRole::User, "prompt".into());
        for _ in 0..2 {
            let _ = model.conversation_window(80, 27, 0);
        }
        assert_eq!(model.render_stats.get(), (0, 303));
    }

    #[test]
    fn chunked_reply_settles_like_a_single_message() {
        for text in [
            "A paragraph.\n\n```rust\nlet x = 1;",
            "中文 👋\n\nA | B\n---|---\n1 | 2\n",
            "Prose.\n\n$x$ **unfinished",
            "Code:\n\n```\nx\n```\n",
        ] {
            let mut model = history(0);
            for ch in text.chars() {
                model.streaming.push(ch);
                let _ = model.conversation_window(31, 12, 0);
            }
            model.flush_stream();
            assert_eq!(model.transcript.len(), 1);
            let expected = FrameLayout::new(&model, 31).role(EntryRole::Assistant, text);
            assert_eq!(model.conversation_text(31).lines(), expected);
        }
    }

    #[test]
    fn viewport_reaches_beyond_u16() {
        let mut model = history(0);
        for _ in 0..67 {
            model.push_entry(EntryRole::User, "line\n".repeat(1000));
        }
        model.push_entry(EntryRole::User, "tail marker".into());
        check_windows(&model, 40);
        assert!(model.rendered_total_lines.get() > usize::from(u16::MAX));
    }

    #[test]
    #[ignore = "manual performance comparison"]
    fn long_session_perf_active_window() {
        for count in [1000, 4000] {
            let mut model = history(count);
            let frame = FrameLayout::new(&model, 100);
            let blocks: Vec<_> = model.transcript.iter().map(|e| frame.block(e)).collect();
            let _ = model.conversation_window(100, 35, 0);
            for pair in 0..8 {
                model.push_tool_card("read", "read", "read");
                for state in ["append", "spinner", "group"] {
                    if state == "group" {
                        model.finish_tool_card("read", "read", true, None, false);
                    }
                    let measure = |sliced| {
                        let start = Instant::now();
                        let window = if sliced {
                            model.conversation_window(100, 35, 0)
                        } else {
                            let frame = FrameLayout::new(&model, 100);
                            let mut all = Vec::with_capacity(model.conversation_line_count());
                            for block in &blocks {
                                all.extend_from_slice(block);
                            }
                            for entry in &model.transcript[count..] {
                                all.extend(frame.block(entry));
                            }
                            Text::from_lines(all[all.len() - 35..].to_vec())
                        };
                        (start.elapsed().as_nanos(), black_box(window))
                    };
                    let first = pair % 2 == 1;
                    let (a, left) = measure(first);
                    let (b, right) = measure(!first);
                    assert_eq!(left.lines(), right.lines());
                    let (full, slice) = if first { (b, a) } else { (a, b) };
                    println!(
                        "active n={count} state={state} pair={pair} full_ns={full} slice_ns={slice}"
                    );
                }
            }
        }
    }

    #[test]
    #[ignore = "manual performance comparison"]
    fn long_session_perf_viewport() {
        for count in [1000, 4000] {
            let model = history(count);
            let frame = FrameLayout::new(&model, 100);
            let blocks: Vec<_> = model.transcript.iter().map(|e| frame.block(e)).collect();
            let full = || {
                // The previous warm path cloned all cached lines, then the
                // visible slice. Exclude cache setup from both measurements.
                let mut all = Vec::with_capacity(model.conversation_line_count());
                for block in &blocks {
                    all.extend_from_slice(block);
                }
                Text::from_lines(all[all.len() - 35..].to_vec())
            };
            let window = || model.conversation_window(100, 35, 0);
            assert_eq!(window().lines(), full().lines());
            for pair in 0..8 {
                let first = pair % 2 == 1;
                for sliced in [first, !first] {
                    let calls = if sliced { 512 } else { 4 };
                    let start = Instant::now();
                    for _ in 0..calls {
                        black_box(if sliced { window() } else { full() });
                    }
                    let ns = start.elapsed().as_nanos();
                    println!(
                        "viewport n={count} pair={pair} sliced={sliced} calls={calls} ns={ns}"
                    );
                }
            }
        }
    }
}
