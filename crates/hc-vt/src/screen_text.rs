// Derived from herdr crates/ghostty-vt/src/lib.rs
// `screen_text_rows_range`/`grid_ref_*` helpers (Apache-2.0).
//! Absolute screen-row cell reads for copy-mode motions and search.
//! Rows are addressed in screen coordinates (scrollback plus viewport,
//! the same space `read_text_screen` uses); each row reports its cells
//! plus the soft-wrap flags that join it into a logical line.
//!
//! Grid references are snapshots — valid only until the next mutating
//! terminal call — so every row is resolved and copied inside one call.

use std::mem;

use crate::data::Wide;
use crate::ffi;
use crate::vt::{Error, Vt};

/// The codepoint libghostty-vt writes into cells that hold a kitty image
/// placement placeholder — rendered text treats it as blank.
pub const KITTY_UNICODE_PLACEHOLDER: u32 = 0x10EEEE;

/// Notice prepended when [`Vt::export_scrollback_tail`] omits older lines to
/// stay within its UTF-8 byte budget.
pub const SCROLLBACK_TRUNCATION_HEADER: &str =
    "[hc-tui: older scrollback omitted due to size limit]";

/// Plain-text tail snapshot of a VT's active screen (scrollback + viewport, or
/// only the alternate screen when active), bounded in UTF-8 bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrollbackSnapshot {
    pub text: String,
    pub truncated: bool,
    pub total_lines: usize,
    /// 1-based line number of the final populated line, suitable for jumping
    /// an editor cursor near the latest output.
    pub last_non_empty_line: Option<usize>,
}

/// One screen row's cell text with its soft-wrap metadata.
#[derive(Debug, Clone)]
pub struct ScreenTextRow {
    pub cells: Vec<ScreenTextCell>,
    /// The row is joined to the next (this row ran to the last column).
    pub soft_wrapped: bool,
    /// The row continues the previous soft-wrapped row.
    pub wrap_continuation: bool,
}

/// One cell's grapheme cluster as codepoints, with its wide-cell tag.
#[derive(Debug, Clone)]
pub struct ScreenTextCell {
    pub wide: Wide,
    pub graphemes: Vec<u32>,
}

fn screen_point(x: u16, y: u32) -> ffi::Point {
    ffi::Point {
        tag: ffi::POINT_TAG_SCREEN,
        value: ffi::PointValue {
            coordinate: ffi::PointCoordinate { x, y },
        },
    }
}

fn ok(rc: i32) -> Result<(), Error> {
    if rc == ffi::SUCCESS {
        Ok(())
    } else {
        Err(Error::Ghostty(rc))
    }
}

impl Vt {
    /// Rows in the screen buffer: scrollback plus viewport.
    pub fn total_rows(&self) -> Result<usize, Error> {
        let mut out: usize = 0;
        unsafe {
            ok(ffi::ghostty_terminal_get(
                self.raw,
                ffi::DATA_TOTAL_ROWS,
                (&raw mut out).cast(),
            ))?;
        }
        Ok(out)
    }

    /// Copy the cells of `[start_row, end_row_exclusive)` in absolute
    /// screen rows. Rows outside the buffer clamp to the buffer edge.
    pub fn screen_text_rows_range(
        &self,
        start_row: usize,
        end_row_exclusive: usize,
    ) -> Result<Vec<ScreenTextRow>, Error> {
        let total_rows = self.total_rows()?;
        let start_row = start_row.min(total_rows);
        let end_row_exclusive = end_row_exclusive.min(total_rows).max(start_row);
        let (cols, _) = self.size()?;
        let mut rows = Vec::with_capacity(end_row_exclusive.saturating_sub(start_row));
        let mut scratch = Vec::with_capacity(8);
        for y in start_row..end_row_exclusive {
            let Some(y) = u32::try_from(y).ok() else {
                break;
            };
            let mut grid_ref = self.grid_ref(screen_point(0, y))?;
            let (soft_wrapped, wrap_continuation) = grid_ref_wrap_state(&grid_ref)?;
            let mut cells = Vec::with_capacity(usize::from(cols));
            for x in 0..cols {
                grid_ref.x = x;
                let wide = grid_ref_wide(&grid_ref)?;
                grid_ref_graphemes_into(&grid_ref, &mut scratch)?;
                cells.push(ScreenTextCell {
                    wide,
                    graphemes: scratch.clone(),
                });
            }
            rows.push(ScreenTextRow {
                cells,
                soft_wrapped,
                wrap_continuation,
            });
        }
        Ok(rows)
    }

    /// Export a bounded UTF-8 tail snapshot of the active screen (scrollback
    /// plus viewport on the main screen, or only the active alternate screen
    /// without ever switching screens).
    ///
    /// Soft-wrapped rows are rejoined into logical lines, trailing spaces on
    /// each line and trailing blank viewport lines are trimmed, wide-cell
    /// spacers and Kitty placeholder codepoints are normalized, and the
    /// backward walk stops early so huge scrollbacks stay bounded in memory
    /// and CPU.
    pub fn export_scrollback_tail(&self, max_bytes: usize) -> Result<ScrollbackSnapshot, Error> {
        let total_rows = self.total_rows()?;
        let (cols, _) = self.size()?;
        if total_rows == 0 || cols == 0 {
            return Ok(ScrollbackSnapshot {
                text: String::new(),
                truncated: false,
                total_lines: 0,
                last_non_empty_line: None,
            });
        }

        let mut rev_lines: Vec<String> = Vec::new();
        let mut scratch: Vec<u32> = Vec::with_capacity(8);
        let mut used_bytes: usize = 0;
        let mut seen_non_empty = false;
        let mut truncated = false;
        let mut cursor_row = total_rows;

        while cursor_row > 0 {
            let mut parts: Vec<String> = Vec::new();
            let mut part_bytes: usize = 0;
            let mut hit_single_line_cap = false;

            while cursor_row > 0 {
                cursor_row -= 1;
                let Some(y) = u32::try_from(cursor_row).ok() else {
                    break;
                };
                let (seg, _soft_wrapped, wrap_continuation) =
                    self.read_screen_row_text(y, cols, &mut scratch)?;
                part_bytes = part_bytes.saturating_add(seg.len());
                parts.push(seg);
                if !wrap_continuation {
                    break;
                }
                // Guard against a multi-megabyte single unwrapped line: once
                // the tail we already collected exceeds `max_bytes`, stop
                // walking further back.
                if max_bytes > 0 && part_bytes > max_bytes {
                    hit_single_line_cap = true;
                    truncated = true;
                    break;
                }
            }

            let mut logical = String::with_capacity(part_bytes);
            for seg in parts.into_iter().rev() {
                logical.push_str(&seg);
            }
            let trimmed_len = logical.trim_end_matches(' ').len();
            logical.truncate(trimmed_len);

            if !seen_non_empty {
                if logical.is_empty() {
                    if hit_single_line_cap {
                        // A huge all-blank wrapped row; keep scanning older rows.
                        truncated = false;
                    }
                    continue;
                }
                seen_non_empty = true;
            }

            if max_bytes == 0 {
                truncated = true;
                break;
            }

            let line_cost = logical.len().saturating_add(1);
            if used_bytes.saturating_add(line_cost) > max_bytes {
                truncated = true;
                if rev_lines.is_empty() {
                    let header_cost = if max_bytes > SCROLLBACK_TRUNCATION_HEADER.len() + 1 {
                        SCROLLBACK_TRUNCATION_HEADER.len() + 1
                    } else {
                        0
                    };
                    let suffix_cap = max_bytes.saturating_sub(header_cost).saturating_sub(1);
                    let suffix = utf8_tail_slice(&logical, suffix_cap).to_owned();
                    used_bytes = suffix.len().saturating_add(1);
                    rev_lines.push(suffix);
                }
                break;
            }

            used_bytes = used_bytes.saturating_add(line_cost);
            rev_lines.push(logical);

            if hit_single_line_cap {
                break;
            }
        }

        if !seen_non_empty || max_bytes == 0 {
            return Ok(ScrollbackSnapshot {
                text: String::new(),
                truncated,
                total_lines: 0,
                last_non_empty_line: None,
            });
        }

        let header_cost = SCROLLBACK_TRUNCATION_HEADER.len() + 1;
        // Include the header only when the budget can fit the header line plus
        // at least one line terminator (`header_cost + 1`), keeping total
        // exported bytes strictly within `max_bytes`.
        let include_header = truncated && max_bytes > header_cost;
        if include_header {
            while rev_lines.len() > 1 && used_bytes.saturating_add(header_cost) > max_bytes {
                if let Some(dropped) = rev_lines.pop() {
                    used_bytes = used_bytes.saturating_sub(dropped.len().saturating_add(1));
                }
            }
            if rev_lines.len() == 1 && used_bytes.saturating_add(header_cost) > max_bytes {
                let suffix_cap = max_bytes.saturating_sub(header_cost).saturating_sub(1);
                let trimmed = utf8_tail_slice(&rev_lines[0], suffix_cap).to_owned();
                used_bytes = trimmed.len().saturating_add(1);
                rev_lines[0] = trimmed;
            }
        }

        let cap = used_bytes.saturating_add(if include_header { header_cost } else { 0 });
        let mut text = String::with_capacity(cap);
        let mut total_lines = 0usize;
        if include_header {
            text.push_str(SCROLLBACK_TRUNCATION_HEADER);
            text.push('\n');
            total_lines += 1;
        }
        for line in rev_lines.into_iter().rev() {
            text.push_str(&line);
            text.push('\n');
            total_lines += 1;
        }
        Ok(ScrollbackSnapshot {
            text,
            truncated,
            total_lines,
            last_non_empty_line: (total_lines > 0).then_some(total_lines),
        })
    }

    fn read_screen_row_text(
        &self,
        y: u32,
        cols: u16,
        scratch: &mut Vec<u32>,
    ) -> Result<(String, bool, bool), Error> {
        let mut grid_ref = self.grid_ref(screen_point(0, y))?;
        let (soft_wrapped, wrap_continuation) = grid_ref_wrap_state(&grid_ref)?;
        let mut text = String::with_capacity(usize::from(cols));
        for x in 0..cols {
            grid_ref.x = x;
            let wide = grid_ref_wide(&grid_ref)?;
            if matches!(wide, Wide::SpacerTail | Wide::SpacerHead) {
                continue;
            }
            grid_ref_graphemes_into(&grid_ref, scratch)?;
            if scratch.is_empty() || scratch[0] == KITTY_UNICODE_PLACEHOLDER {
                text.push(' ');
            } else {
                for &cp in scratch.iter() {
                    text.push(char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER));
                }
            }
        }
        Ok((text, soft_wrapped, wrap_continuation))
    }

    fn grid_ref(&self, point: ffi::Point) -> Result<ffi::GridRef, Error> {
        let mut grid_ref = ffi::GridRef {
            size: mem::size_of::<ffi::GridRef>(),
            ..Default::default()
        };
        unsafe {
            ok(ffi::ghostty_terminal_grid_ref(
                self.raw,
                point,
                &mut grid_ref,
            ))?;
        }
        Ok(grid_ref)
    }
}

pub(crate) fn grid_ref_graphemes(grid_ref: &ffi::GridRef) -> Result<Vec<u32>, Error> {
    let mut buffer = Vec::new();
    grid_ref_graphemes_into(grid_ref, &mut buffer)?;
    Ok(buffer)
}

fn grid_ref_graphemes_into(grid_ref: &ffi::GridRef, buffer: &mut Vec<u32>) -> Result<(), Error> {
    let initial_cap = buffer.capacity().max(8);
    buffer.resize(initial_cap, 0);
    let mut required = 0usize;
    let result = unsafe {
        ffi::ghostty_grid_ref_graphemes(grid_ref, buffer.as_mut_ptr(), buffer.len(), &mut required)
    };
    if result == ffi::SUCCESS {
        buffer.truncate(required);
        return Ok(());
    }
    if result != ffi::OUT_OF_SPACE {
        buffer.clear();
        return Err(Error::Ghostty(result));
    }
    buffer.resize(required, 0);
    unsafe {
        ok(ffi::ghostty_grid_ref_graphemes(
            grid_ref,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut required,
        ))?;
    }
    buffer.truncate(required);
    Ok(())
}

/// Returns the longest UTF-8 suffix of `s` whose byte length is at most `max_bytes`.
fn utf8_tail_slice(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut start = s.len() - max_bytes;
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

fn grid_ref_wide(grid_ref: &ffi::GridRef) -> Result<Wide, Error> {
    let mut raw: u64 = 0;
    unsafe {
        ok(ffi::ghostty_grid_ref_cell(grid_ref, &mut raw))?;
    }
    let mut wide: i32 = ffi::WIDE_NARROW;
    unsafe {
        ok(ffi::ghostty_cell_get(
            raw,
            ffi::CELL_DATA_WIDE,
            (&raw mut wide).cast(),
        ))?;
    }
    Ok(match wide {
        ffi::WIDE_WIDE => Wide::Wide,
        ffi::WIDE_SPACER_TAIL => Wide::SpacerTail,
        ffi::WIDE_SPACER_HEAD => Wide::SpacerHead,
        _ => Wide::Narrow,
    })
}

fn grid_ref_wrap_state(grid_ref: &ffi::GridRef) -> Result<(bool, bool), Error> {
    let mut row: ffi::Row = 0;
    unsafe {
        ok(ffi::ghostty_grid_ref_row(grid_ref, &mut row))?;
    }
    let mut soft_wrapped = false;
    let mut wrap_continuation = false;
    unsafe {
        ok(ffi::ghostty_row_get(
            row,
            ffi::ROW_DATA_WRAP,
            (&raw mut soft_wrapped).cast(),
        ))?;
        ok(ffi::ghostty_row_get(
            row,
            ffi::ROW_DATA_WRAP_CONTINUATION,
            (&raw mut wrap_continuation).cast(),
        ))?;
    }
    Ok((soft_wrapped, wrap_continuation))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_text_rows_cover_scrollback_and_report_wraps() {
        let mut vt = Vt::new(5, 3, 1024);
        vt.feed(b"one\r\ntwo\r\nabcdefghij");
        assert_eq!(vt.total_rows().unwrap(), 4);
        let rows = vt.screen_text_rows_range(0, usize::MAX).unwrap();
        assert_eq!(rows.len(), 4);
        let line = |row: &ScreenTextRow| {
            row.cells
                .iter()
                .map(|cell| {
                    cell.graphemes
                        .first()
                        .and_then(|cp| char::from_u32(*cp))
                        .unwrap_or(' ')
                })
                .collect::<String>()
        };
        assert_eq!(line(&rows[0]), "one  ");
        assert_eq!(line(&rows[1]), "two  ");
        // The ten-cell word soft-wraps across the last two rows.
        assert!(rows[2].soft_wrapped);
        assert!(!rows[2].wrap_continuation);
        assert!(!rows[3].soft_wrapped);
        assert!(rows[3].wrap_continuation);
    }

    #[test]
    fn screen_text_rows_clamps_the_range_to_the_buffer() {
        let mut vt = Vt::new(8, 2, 1024);
        vt.feed(b"hi");
        let rows = vt.screen_text_rows_range(100, usize::MAX).unwrap();
        assert!(rows.is_empty());
        let rows = vt.screen_text_rows_range(0, usize::MAX).unwrap();
        assert_eq!(rows.len(), 2);
    }

    #[test]
    fn export_scrollback_tail_unwraps_soft_wraps_and_trims_trailing_blanks() {
        let mut vt = Vt::new(6, 5, 4096);
        vt.feed(b"first\r\n\r\nabcdefghij\r\nlast");
        let snap = vt.export_scrollback_tail(4096).unwrap();
        assert!(!snap.truncated);
        assert_eq!(snap.text, "first\n\nabcdefghij\nlast\n");
        assert_eq!(snap.total_lines, 4);
        assert_eq!(snap.last_non_empty_line, Some(4));
    }

    #[test]
    fn export_scrollback_tail_handles_wide_chars_and_blank_screen() {
        let empty = Vt::new(10, 4, 1024);
        let snap = empty.export_scrollback_tail(1024).unwrap();
        assert!(!snap.truncated);
        assert!(snap.text.is_empty());
        assert_eq!(snap.total_lines, 0);
        assert_eq!(snap.last_non_empty_line, None);

        let mut wide = Vt::new(8, 3, 1024);
        wide.feed("你好世界ab".as_bytes());
        let snap = wide.export_scrollback_tail(1024).unwrap();
        assert!(!snap.truncated);
        assert_eq!(snap.text, "你好世界ab\n");
        assert_eq!(snap.last_non_empty_line, Some(1));
    }

    #[test]
    fn export_scrollback_tail_truncates_to_budget_with_header_and_complete_lines() {
        let mut vt = Vt::new(40, 4, 65536);
        for i in 0..40 {
            vt.feed(format!("line-{i:02}-payload\r\n").as_bytes());
        }
        let max_bytes = 140;
        let snap = vt.export_scrollback_tail(max_bytes).unwrap();
        assert!(snap.truncated);
        assert!(
            snap.text.len() <= max_bytes,
            "exported {} > {max_bytes}",
            snap.text.len()
        );
        assert!(snap.text.starts_with(SCROLLBACK_TRUNCATION_HEADER));
        assert!(snap.text.ends_with("line-39-payload\n"));
        assert!(!snap.text.contains("line-00-payload"));
        assert_eq!(snap.last_non_empty_line, Some(snap.total_lines));
    }

    #[test]
    fn export_scrollback_tail_bounds_single_huge_unwrapped_utf8_line() {
        let mut vt = Vt::new(10, 4, 65536);
        let repeated = "汉".repeat(120);
        vt.feed(repeated.as_bytes());
        let max_bytes = 100;
        let snap = vt.export_scrollback_tail(max_bytes).unwrap();
        assert!(snap.truncated);
        assert!(snap.text.len() <= max_bytes);
        assert!(snap.text.starts_with(SCROLLBACK_TRUNCATION_HEADER));
        assert!(snap.text.ends_with("汉\n"));
    }

    #[test]
    fn export_scrollback_tail_reads_alt_screen_without_switching() {
        let mut vt = Vt::new(20, 3, 4096);
        vt.feed(b"main-line-1\r\nmain-line-2\r\n");
        vt.feed(b"\x1b[?1049h\x1b[Halt-only-content");
        assert!(vt.alt_screen().unwrap());

        let snap = vt.export_scrollback_tail(4096).unwrap();
        assert!(
            vt.alt_screen().unwrap(),
            "export must never switch VT screen"
        );
        assert!(!snap.truncated);
        assert_eq!(snap.text, "alt-only-content\n");
        assert!(!snap.text.contains("main-line-1"));
        assert_eq!(snap.last_non_empty_line, Some(1));
    }

    #[test]
    fn export_scrollback_tail_never_exceeds_max_bytes_near_header_boundary() {
        let mut vt = Vt::new(40, 4, 65536);
        for i in 0..10 {
            vt.feed(format!("payload-line-{i:02}-abcdefghij\r\n").as_bytes());
        }
        let header_cost = SCROLLBACK_TRUNCATION_HEADER.len() + 1;
        for max_bytes in 0..=(header_cost + 24) {
            let snap = vt.export_scrollback_tail(max_bytes).unwrap();
            assert!(
                snap.text.len() <= max_bytes,
                "max_bytes={max_bytes} (header_cost={header_cost}) produced {} bytes: {:?}",
                snap.text.len(),
                snap.text
            );
        }
    }

    #[test]
    fn screen_text_handles_grapheme_clusters_exceeding_initial_scratch() {
        let mut vt = Vt::new(10, 2, 1024);
        // Base char + 10 combining acute accents = 11 codepoints (> initial 8).
        let mut cluster = String::from("e");
        for _ in 0..10 {
            cluster.push('\u{0301}');
        }
        vt.feed(cluster.as_bytes());
        let rows = vt.screen_text_rows_range(0, 1).unwrap();
        assert_eq!(rows[0].cells[0].graphemes.len(), 11);
        let snap = vt.export_scrollback_tail(1024).unwrap();
        assert_eq!(snap.text, format!("{cluster}\n"));
    }
}
