//! OSC 8 hyperlink and logical-line queries over a viewport snapshot.
//!
//! `libghostty-vt` tracks per-row and per-cell hyperlink flags so rows
//! without OSC 8 links skip in a single FFI call. All returned URIs are
//! copied into owned Rust strings before any subsequent terminal mutation.

use std::mem;

use crate::data::Wide;
use crate::ffi;
use crate::screen_text::KITTY_UNICODE_PLACEHOLDER;
use crate::vt::{Error, Vt};

/// Maximum number of wrapped rows inspected above/below a clicked row
/// when reconstructing a logical line for plain-text URL detection.
const MAX_WRAP_LOOKAROUND: usize = 16;

/// A contiguous run of cells on one viewport row sharing an OSC 8 URI.
/// Columns are half-open `[start_col, end_col)` in viewport coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewportHyperlink {
    pub row: u16,
    pub start_col: u16,
    pub end_col: u16,
    pub uri: String,
}

/// One soft-wrapped logical line extracted from the viewport neighborhood.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogicalLine {
    /// Concatenated text of the physical rows in this soft-wrapped line.
    pub text: String,
    /// 1-based column immediately after the last non-whitespace cell on the
    /// final physical row of this logical line (in terminal display columns).
    pub last_row_used_cols: u16,
}

/// A window of consecutive soft-wrapped logical lines around a clicked cell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogicalLineWindow {
    /// Viewport width in columns.
    pub cols: u16,
    /// Consecutive logical lines ordered top-to-bottom.
    pub lines: Vec<LogicalLine>,
    /// Index into `lines` of the logical line containing the clicked cell.
    pub target_line: usize,
    /// UTF-8 byte offset in `lines[target_line].text` of the clicked cell.
    pub target_byte: usize,
}

fn viewport_point(x: u16, y: u32) -> ffi::Point {
    ffi::Point {
        tag: ffi::POINT_TAG_VIEWPORT,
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
    /// Visible OSC 8 hyperlink spans within `[0..max_cols, 0..max_rows)`
    /// of the current viewport, ordered top-to-bottom, left-to-right.
    pub fn viewport_hyperlinks(
        &self,
        max_cols: u16,
        max_rows: u16,
    ) -> Result<Vec<ViewportHyperlink>, Error> {
        let (cols, rows) = self.size()?;
        let cols = cols.min(max_cols);
        let rows = rows.min(max_rows);
        if cols == 0 || rows == 0 {
            return Ok(Vec::new());
        }
        let mut out: Vec<ViewportHyperlink> = Vec::new();
        for y in 0..rows {
            let mut grid_ref = self.viewport_grid_ref(0, u32::from(y))?;
            if !row_has_hyperlink(&grid_ref)? {
                continue;
            }
            let mut prev_wide_linked = false;
            for x in 0..cols {
                grid_ref.x = x;
                let (has_link, wide) = cell_hyperlink_and_wide(&grid_ref)?;
                if has_link {
                    if let Some(uri) = grid_ref_hyperlink_uri(&grid_ref)? {
                        if let Some(last) = out.last_mut()
                            && last.row == y
                            && last.end_col == x
                            && last.uri == uri
                        {
                            last.end_col = x + 1;
                        } else {
                            out.push(ViewportHyperlink {
                                row: y,
                                start_col: x,
                                end_col: x + 1,
                                uri,
                            });
                        }
                        prev_wide_linked = wide == Wide::Wide;
                        continue;
                    }
                } else if wide == Wide::SpacerTail && prev_wide_linked {
                    if let Some(last) = out.last_mut()
                        && last.row == y
                        && last.end_col == x
                    {
                        last.end_col = x + 1;
                    }
                    prev_wide_linked = false;
                    continue;
                }
                prev_wide_linked = false;
            }
        }
        Ok(out)
    }

    /// OSC 8 hyperlink URI at viewport `(col, row)`, if any. Clicking the
    /// trailing half of a wide glyph resolves to its leading cell's URI.
    pub fn hyperlink_at_viewport(&self, col: u16, row: u16) -> Option<String> {
        let (cols, rows) = self.size().ok()?;
        if col >= cols || row >= rows {
            return None;
        }
        let mut grid_ref = self.viewport_grid_ref(col, u32::from(row)).ok()?;
        if let Ok(Some(uri)) = grid_ref_hyperlink_uri(&grid_ref) {
            return Some(uri);
        }
        if col > 0
            && cell_hyperlink_and_wide(&grid_ref).ok().map(|(_, w)| w) == Some(Wide::SpacerTail)
        {
            grid_ref.x = col - 1;
            return grid_ref_hyperlink_uri(&grid_ref).ok().flatten();
        }
        None
    }

    /// Reconstructs the soft-wrapped logical line containing viewport
    /// `(col, row)` along with the UTF-8 byte offset of the clicked cell.
    /// Returns `None` when the clicked coordinates fall outside the
    /// viewport or on an empty trailing area past the line's text.
    pub fn viewport_logical_line_at(
        &self,
        col: u16,
        row: u16,
    ) -> Result<Option<(String, usize)>, Error> {
        let Some(mut window) = self.viewport_logical_lines_around(col, row, 0)? else {
            return Ok(None);
        };
        let line = window.lines.swap_remove(window.target_line);
        Ok(Some((line.text, window.target_byte)))
    }

    /// Reconstructs up to `radius` soft-wrapped logical lines above and below
    /// the logical line containing viewport `(col, row)`, along with the UTF-8
    /// byte offset of the clicked cell inside the target logical line.
    pub fn viewport_logical_lines_around(
        &self,
        col: u16,
        row: u16,
        radius: usize,
    ) -> Result<Option<LogicalLineWindow>, Error> {
        let (cols, rows) = self.size()?;
        if col >= cols || row >= rows {
            return Ok(None);
        }
        let offset = self
            .scrollbar()
            .and_then(|bar| usize::try_from(bar.offset).ok())
            .unwrap_or(0);
        let target_abs = offset.saturating_add(usize::from(row));
        let row_lookaround = MAX_WRAP_LOOKAROUND.max(radius.saturating_mul(2));
        let win_start = target_abs.saturating_sub(row_lookaround);
        let win_end = target_abs.saturating_add(row_lookaround).saturating_add(1);
        let slice = self.screen_text_rows_range(win_start, win_end)?;
        let Some(rel) = target_abs.checked_sub(win_start) else {
            return Ok(None);
        };
        if rel >= slice.len() {
            return Ok(None);
        }

        let mut lines = Vec::new();
        let mut target_line = None;
        let mut target_byte = None;
        let mut group_start = 0usize;
        while group_start < slice.len() {
            let mut group_end = group_start;
            while group_end + 1 < slice.len()
                && (slice[group_end].soft_wrapped || slice[group_end + 1].wrap_continuation)
            {
                group_end += 1;
            }
            let mut text = String::new();
            let mut last_row_used_cols: u16 = 0;
            for (offset_in_group, screen_row) in slice[group_start..=group_end].iter().enumerate() {
                let row_idx = group_start + offset_in_group;
                let is_target_row = row_idx == rel;
                let mut last_head_byte: Option<usize> = None;
                let mut row_used_cols: u16 = 0;
                for (x, cell) in screen_row.cells.iter().enumerate() {
                    if matches!(cell.wide, Wide::SpacerTail | Wide::SpacerHead) {
                        if is_target_row && x == usize::from(col) && cell.wide == Wide::SpacerTail {
                            target_byte = last_head_byte;
                        }
                        continue;
                    }
                    let byte_pos = text.len();
                    if is_target_row && x == usize::from(col) {
                        target_byte = Some(byte_pos);
                    }
                    last_head_byte = (cell.wide == Wide::Wide).then_some(byte_pos);
                    let mut wrote = false;
                    let mut wrote_non_space = false;
                    for &cp in &cell.graphemes {
                        if cp == KITTY_UNICODE_PLACEHOLDER {
                            continue;
                        }
                        if let Some(ch) = char::from_u32(cp) {
                            text.push(ch);
                            wrote = true;
                            if !ch.is_whitespace() {
                                wrote_non_space = true;
                            }
                        }
                    }
                    if !wrote {
                        text.push(' ');
                    } else if wrote_non_space {
                        let span = if cell.wide == Wide::Wide { 2u16 } else { 1u16 };
                        row_used_cols = (x as u16).saturating_add(span).min(cols);
                    }
                }
                if row_idx == group_end {
                    last_row_used_cols = row_used_cols;
                }
            }
            if group_start <= rel && rel <= group_end {
                target_line = Some(lines.len());
            }
            lines.push(LogicalLine {
                text,
                last_row_used_cols,
            });
            group_start = group_end + 1;
        }

        let (Some(target_line), Some(target_byte)) = (target_line, target_byte) else {
            return Ok(None);
        };
        let keep_start = target_line.saturating_sub(radius);
        let keep_end = target_line.saturating_add(radius).min(lines.len() - 1);
        let kept = lines.drain(keep_start..=keep_end).collect();
        Ok(Some(LogicalLineWindow {
            cols,
            lines: kept,
            target_line: target_line - keep_start,
            target_byte,
        }))
    }

    fn viewport_grid_ref(&self, x: u16, y: u32) -> Result<ffi::GridRef, Error> {
        let mut grid_ref = ffi::GridRef {
            size: mem::size_of::<ffi::GridRef>(),
            ..Default::default()
        };
        unsafe {
            ok(ffi::ghostty_terminal_grid_ref(
                self.raw,
                viewport_point(x, y),
                &mut grid_ref,
            ))?;
        }
        Ok(grid_ref)
    }
}

fn row_has_hyperlink(grid_ref: &ffi::GridRef) -> Result<bool, Error> {
    let mut row: ffi::Row = 0;
    unsafe {
        ok(ffi::ghostty_grid_ref_row(grid_ref, &mut row))?;
    }
    let mut has = false;
    unsafe {
        ok(ffi::ghostty_row_get(
            row,
            ffi::ROW_DATA_HYPERLINK,
            (&raw mut has).cast(),
        ))?;
    }
    Ok(has)
}

fn cell_hyperlink_and_wide(grid_ref: &ffi::GridRef) -> Result<(bool, Wide), Error> {
    let mut raw: u64 = 0;
    unsafe {
        ok(ffi::ghostty_grid_ref_cell(grid_ref, &mut raw))?;
    }
    let mut has = false;
    let mut wide: i32 = ffi::WIDE_NARROW;
    unsafe {
        ok(ffi::ghostty_cell_get(
            raw,
            ffi::CELL_DATA_HAS_HYPERLINK,
            (&raw mut has).cast(),
        ))?;
        ok(ffi::ghostty_cell_get(
            raw,
            ffi::CELL_DATA_WIDE,
            (&raw mut wide).cast(),
        ))?;
    }
    let wide = match wide {
        ffi::WIDE_WIDE => Wide::Wide,
        ffi::WIDE_SPACER_TAIL => Wide::SpacerTail,
        ffi::WIDE_SPACER_HEAD => Wide::SpacerHead,
        _ => Wide::Narrow,
    };
    Ok((has, wide))
}

fn grid_ref_hyperlink_uri(grid_ref: &ffi::GridRef) -> Result<Option<String>, Error> {
    let mut stack = [0u8; 256];
    let mut len = 0usize;
    let rc = unsafe {
        ffi::ghostty_grid_ref_hyperlink_uri(grid_ref, stack.as_mut_ptr(), stack.len(), &mut len)
    };
    if rc == ffi::SUCCESS {
        if len == 0 {
            return Ok(None);
        }
        return Ok(Some(match std::str::from_utf8(&stack[..len]) {
            Ok(s) => s.to_owned(),
            Err(_) => String::from_utf8_lossy(&stack[..len]).into_owned(),
        }));
    }
    if rc != ffi::OUT_OF_SPACE || len == 0 {
        return Err(Error::Ghostty(rc));
    }
    let mut buf = vec![0u8; len];
    unsafe {
        ok(ffi::ghostty_grid_ref_hyperlink_uri(
            grid_ref,
            buf.as_mut_ptr(),
            buf.len(),
            &mut len,
        ))?;
    }
    buf.truncate(len);
    Ok(Some(String::from_utf8(buf).unwrap_or_else(|e| {
        String::from_utf8_lossy(e.as_bytes()).into_owned()
    })))
}
