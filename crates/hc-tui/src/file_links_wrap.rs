//! Reconstructs file paths and URLs split across hard-wrapped TUI lines
//! (such as Codex CLI / ratatui `textwrap` paragraphs that emit explicit
//! newlines and continuation indentation instead of VT soft-wrapping).

use hc_vt::{LogicalLine, LogicalLineWindow};
use unicode_width::UnicodeWidthStr;

use super::path_ops::has_known_bare_extension;
use super::{strip_ascii_prefix, token_bounds_at, trim_token_wrappers};

/// Maximum stitched token length (matches `MAX_PATH_BYTES` in `file_links.rs`).
const MAX_STITCHED_BYTES: usize = 2048;

/// Attempts to stitch a hard-wrapped token spanning consecutive logical lines
/// around `(window.target_line, window.target_byte)`. Returns the stitched
/// token string and the clicked byte offset inside it when at least two
/// logical lines were joined.
pub(super) fn stitch_hard_wrapped_token(window: &LogicalLineWindow) -> Option<(String, usize)> {
    if window.lines.len() <= 1 {
        return None;
    }
    let cur_line = &window.lines[window.target_line].text;
    let cur_span = token_bounds_at(cur_line, window.target_byte)?;

    // Gather the contiguous range of candidate start lines walking backward
    // from `target_line` while each line's leading token could continue the
    // previous line's trailing token.
    let mut cand_start = window.target_line;
    let mut cur_first_span = cur_span;
    while cand_start > 0 && is_first_token_on_line(&window.lines[cand_start].text, cur_first_span.0)
    {
        let prev_idx = cand_start - 1;
        let Some(prev_span) = last_token_on_line(&window.lines[prev_idx].text) else {
            break;
        };
        let prev_tok = &window.lines[prev_idx].text[prev_span.0..prev_span.1];
        let next_tok = &window.lines[cand_start].text[cur_first_span.0..cur_first_span.1];
        if disqualified_continuation_head(prev_tok, next_tok) {
            break;
        }
        cand_start = prev_idx;
        cur_first_span = prev_span;
    }

    // Pick the earliest `start_idx` in `cand_start..=target_line` for which
    // every consecutive stitch step up to `target_line` has genuine wrap and
    // link-prefix evidence.
    let mut chosen: Option<(usize, String, usize)> = None;
    for start_idx in cand_start..=window.target_line {
        if let Some((buf, target_offset)) = build_prefix_to_target(window, start_idx, cur_span) {
            chosen = Some((start_idx, buf, target_offset));
            break;
        }
    }
    let (start_idx, mut buf, target_offset) = chosen?;
    let start_line_span = if start_idx == window.target_line {
        cur_span
    } else {
        last_token_on_line(&window.lines[start_idx].text)?
    };
    let leading_delim = char_before(&window.lines[start_idx].text, start_line_span.0);

    // Extend forward from `target_line` while our token reaches the end of the
    // current line and the next line continues it.
    let mut end_idx = window.target_line;
    let mut tail_span = cur_span;
    while end_idx + 1 < window.lines.len()
        && is_last_token_on_line(&window.lines[end_idx].text, tail_span.1)
    {
        let next_idx = end_idx + 1;
        let Some(next_span) = first_token_on_line(&window.lines[next_idx].text) else {
            break;
        };
        let next_tok = &window.lines[next_idx].text[next_span.0..next_span.1];
        if buf.len().saturating_add(next_tok.len()) > MAX_STITCHED_BYTES {
            break;
        }
        let trailing_delim = char_after(&window.lines[next_idx].text, next_span.1);
        if !should_stitch_step(
            &buf,
            leading_delim,
            &window.lines[end_idx],
            next_tok,
            trailing_delim,
            window.cols,
        ) {
            break;
        }
        buf.push_str(next_tok);
        end_idx = next_idx;
        tail_span = next_span;
    }

    (start_idx != window.target_line || end_idx != window.target_line)
        .then_some((buf, target_offset))
}

fn build_prefix_to_target(
    window: &LogicalLineWindow,
    start_idx: usize,
    cur_span: (usize, usize),
) -> Option<(String, usize)> {
    if start_idx == window.target_line {
        let tok = &window.lines[start_idx].text[cur_span.0..cur_span.1];
        return Some((tok.to_owned(), window.target_byte - cur_span.0));
    }
    let first_span = last_token_on_line(&window.lines[start_idx].text)?;
    let leading_delim = char_before(&window.lines[start_idx].text, first_span.0);
    let mut buf = window.lines[start_idx].text[first_span.0..first_span.1].to_owned();
    for line_idx in (start_idx + 1)..=window.target_line {
        let next_span = if line_idx == window.target_line {
            cur_span
        } else {
            let span = first_token_on_line(&window.lines[line_idx].text)?;
            if !is_last_token_on_line(&window.lines[line_idx].text, span.1) {
                return None;
            }
            span
        };
        let next_tok = &window.lines[line_idx].text[next_span.0..next_span.1];
        if buf.len().saturating_add(next_tok.len()) > MAX_STITCHED_BYTES {
            return None;
        }
        let trailing_delim = char_after(&window.lines[line_idx].text, next_span.1);
        if !should_stitch_step(
            &buf,
            leading_delim,
            &window.lines[line_idx - 1],
            next_tok,
            trailing_delim,
            window.cols,
        ) {
            return None;
        }
        if line_idx == window.target_line {
            let offset = buf.len() + (window.target_byte - cur_span.0);
            buf.push_str(next_tok);
            return Some((buf, offset));
        }
        buf.push_str(next_tok);
    }
    None
}

fn first_token_on_line(line: &str) -> Option<(usize, usize)> {
    let start = line.len() - line.trim_start().len();
    if start >= line.len() {
        return None;
    }
    let (tok_start, tok_end) = token_bounds_at(line, start)?;
    (tok_start == start).then_some((tok_start, tok_end))
}

fn last_token_on_line(line: &str) -> Option<(usize, usize)> {
    let trimmed = line.trim_end();
    if trimmed.is_empty() {
        return None;
    }
    let (last_idx, _) = trimmed.char_indices().next_back()?;
    let (tok_start, tok_end) = token_bounds_at(trimmed, last_idx)?;
    (tok_end == trimmed.len()).then_some((tok_start, tok_end))
}

fn is_first_token_on_line(line: &str, tok_start: usize) -> bool {
    line[..tok_start].trim().is_empty()
}

fn is_last_token_on_line(line: &str, tok_end: usize) -> bool {
    line[tok_end..].trim().is_empty()
}

fn char_before(line: &str, byte_idx: usize) -> Option<char> {
    line.get(..byte_idx)?.chars().next_back()
}

fn char_after(line: &str, byte_idx: usize) -> Option<char> {
    line.get(byte_idx..)?.chars().next()
}

fn strip_leading_wrappers(text: &str) -> &str {
    text.trim_start_matches([
        '(', '[', '{', '`', '"', '\'', '<', '\u{ff08}', '\u{300c}', '\u{3010}',
    ])
}

/// Recognizes an incomplete URI scheme ending in `:` BEFORE
/// `trim_token_wrappers` would strip trailing `:`.
fn incomplete_uri_scheme(prefix: &str) -> Option<&'static str> {
    let core = strip_leading_wrappers(prefix);
    if core.eq_ignore_ascii_case("sandbox:") {
        Some("sandbox:")
    } else if core.eq_ignore_ascii_case("file:") {
        Some("file:")
    } else if core.eq_ignore_ascii_case("http:") {
        Some("http:")
    } else if core.eq_ignore_ascii_case("https:") {
        Some("https:")
    } else {
        None
    }
}

fn disqualified_continuation_head(prev_prefix: &str, next_head: &str) -> bool {
    if next_head.is_empty() {
        return true;
    }
    if matches!(
        next_head,
        "-" | "*" | "+" | "•" | "·" | "●" | "○" | "▸" | "▾" | "│" | "┃" | ">"
    ) {
        return true;
    }
    if next_head.starts_with(['•', '·', '●', '○', '▸', '▾', '│', '┃']) {
        return true;
    }
    let uri_scheme = incomplete_uri_scheme(prev_prefix);
    let ends_with_uri_colon = uri_scheme.is_some()
        || (prev_prefix.ends_with(':')
            && (ends_ascii_ci(prev_prefix, "sandbox:")
                || ends_ascii_ci(prev_prefix, "file:")
                || ends_ascii_ci(prev_prefix, "http:")
                || ends_ascii_ci(prev_prefix, "https:")));
    if let Some(scheme) = uri_scheme {
        let valid_slash = match scheme {
            "http:" | "https:" => next_head.starts_with("//"),
            "sandbox:" | "file:" => next_head.starts_with('/'),
            _ => false,
        };
        if !valid_slash {
            return true;
        }
    }
    if next_head.starts_with('/') && !ends_with_uri_colon {
        return true;
    }
    if next_head.starts_with("~/")
        || next_head.starts_with("./")
        || next_head.starts_with("../")
        || next_head.starts_with("$HOME/")
        || next_head.starts_with("$PWD/")
        || strip_ascii_prefix(next_head, "http://").is_some()
        || strip_ascii_prefix(next_head, "https://").is_some()
        || strip_ascii_prefix(next_head, "file:/").is_some()
        || strip_ascii_prefix(next_head, "sandbox:/").is_some()
    {
        return true;
    }
    if next_head.starts_with(['(', '[', '{']) {
        let allow_segment_group =
            prev_prefix.ends_with('/') && (next_head.contains(")/") || next_head.contains("]/"));
        if !allow_segment_group {
            return true;
        }
    }
    false
}

fn ends_ascii_ci(text: &str, suffix: &str) -> bool {
    text.len() >= suffix.len()
        && text
            .get(text.len() - suffix.len()..)
            .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
}

fn should_stitch_step(
    accumulated_prefix: &str,
    leading_delim: Option<char>,
    prev_line: &LogicalLine,
    next_head: &str,
    trailing_delim: Option<char>,
    cols: u16,
) -> bool {
    if disqualified_continuation_head(accumulated_prefix, next_head) {
        return false;
    }
    if !looks_like_link_prefix(accumulated_prefix) {
        return false;
    }

    let unclosed_bracket = has_unclosed_bracket(accumulated_prefix);
    let matched_outer_delim = matches!(
        (leading_delim, trailing_delim),
        (Some('`'), Some('`'))
            | (Some('"'), Some('"'))
            | (Some('\''), Some('\''))
            | (Some('<'), Some('>'))
            | (Some('\u{ff08}'), Some('\u{ff09}'))
            | (Some('\u{300c}'), Some('\u{300d}'))
            | (Some('\u{3010}'), Some('\u{3011}'))
    );
    let ends_with_continuation_punct =
        accumulated_prefix.ends_with(['/', '-', '_', '.', ':', '=', '?', '&', '%', '#', '+', '~']);

    // Evidence A: an unclosed bracket or matching outer quote/backtick wrapper
    // wrapping an in-progress path/URL (covers even narrow wrapped blocks).
    if unclosed_bracket || matched_outer_delim {
        return true;
    }

    // Scheme-boundary break (`sandbox:` + `/...`, `file:` + `/...`,
    // `http(s):` + `//...`): unambiguous continuation already validated above.
    if incomplete_uri_scheme(accumulated_prefix).is_some() {
        return true;
    }

    let remaining_cols = cols.saturating_sub(prev_line.last_row_used_cols);
    let next_tok_cols = UnicodeWidthStr::width(next_head);

    // Evidence B: delimiter break (`/` / `-` / `_` / `:` / ...) where the next
    // token could not fit in the remaining width on `prev_line`.
    if ends_with_continuation_punct
        && (remaining_cols <= 4 || next_tok_cols > usize::from(remaining_cols))
    {
        return true;
    }

    // Evidence C: flush hard column-edge wrap mid-token (no space before break).
    // Guard against corrupting an already-valid standalone file link or URL
    // with ordinary prose or an unrelated standalone path on the next line.
    if prev_line.last_row_used_cols >= cols.saturating_sub(1) {
        let prev_complete_file = prefix_ends_with_known_file(accumulated_prefix);
        if prev_complete_file {
            return next_head.starts_with(':')
                || next_head.starts_with("#L")
                || next_head.starts_with("#l");
        }
        if prefix_is_complete_url(accumulated_prefix) {
            if is_independent_file_link(next_head) {
                return false;
            }
            return next_head
                .starts_with(['/', '?', '&', '#', '%', '=', '+', '~', '.', ':', '-', '_'])
                || next_head.ends_with([')', ']', '}'])
                || combined_completes_extension(accumulated_prefix, next_head);
        }
        return true;
    }

    false
}

fn looks_like_link_prefix(prefix: &str) -> bool {
    if incomplete_uri_scheme(prefix).is_some() {
        return true;
    }
    let (s, e) = trim_token_wrappers(prefix, 0, prefix.len());
    let core = &prefix[s..e];
    if core.is_empty() {
        return false;
    }
    core.starts_with('/')
        || core.starts_with("~/")
        || core.starts_with("./")
        || core.starts_with("../")
        || core.starts_with("$HOME/")
        || core.starts_with("$PWD/")
        || strip_ascii_prefix(core, "http://").is_some()
        || strip_ascii_prefix(core, "https://").is_some()
        || strip_ascii_prefix(core, "file:/").is_some()
        || strip_ascii_prefix(core, "sandbox:/").is_some()
        || core.contains('/')
}

fn prefix_is_complete_url(prefix: &str) -> bool {
    let (s, e) = trim_token_wrappers(prefix, 0, prefix.len());
    let core = &prefix[s..e];
    if strip_ascii_prefix(core, "http://").is_none()
        && strip_ascii_prefix(core, "https://").is_none()
    {
        return false;
    }
    super::url_at_byte(core, 0).is_some()
}

fn is_independent_file_link(token: &str) -> bool {
    let (s, e) = trim_token_wrappers(token, 0, token.len());
    let core = &token[s..e];
    !core.is_empty() && super::parse_plain_file_token(core).is_some()
}

fn has_unclosed_bracket(text: &str) -> bool {
    for (open, close) in [('(', ')'), ('[', ']'), ('{', '}')] {
        let opens = text.chars().filter(|&c| c == open).count();
        let closes = text.chars().filter(|&c| c == close).count();
        if opens > closes {
            return true;
        }
    }
    false
}

fn prefix_ends_with_known_file(prefix: &str) -> bool {
    let (s, e) = trim_token_wrappers(prefix, 0, prefix.len());
    let core = &prefix[s..e];
    let last_seg = core.rsplit('/').next().unwrap_or(core);
    has_known_bare_extension(last_seg)
}

fn combined_completes_extension(prefix: &str, next_head: &str) -> bool {
    let (s, e) = trim_token_wrappers(prefix, 0, prefix.len());
    let core = &prefix[s..e];
    let last_seg = core.rsplit('/').next().unwrap_or(core);
    if !last_seg.contains('.') || has_known_bare_extension(last_seg) {
        return false;
    }
    let candidate = format!("{last_seg}{next_head}");
    let (cs, ce) = trim_token_wrappers(&candidate, 0, candidate.len());
    has_known_bare_extension(&candidate[cs..ce])
}
