//! The terminal comparisons `ProjectCache` decides reuse with: whole-record
//! equality, and equality of exactly the fields `structure::read` consumes.
use crate::project::repository::repository_equal;
use crate::structure::{ReadOptions, is_orphan_agent};
use hc_proto::terminal::Terminal;

pub(super) fn terms_equal(stored: &[Terminal], current: &[&Terminal]) -> bool {
    stored.len() == current.len() && stored.iter().zip(current).all(|(a, b)| a == *b)
}

/// Exactly the fields `structure::read` consumes: identity, ordering,
/// finished state and the labels/cwd/repository facts that group terminals
/// into spaces and tabs. Title, status, turn and every other display-only
/// field are excluded — changing them reuses the `Space`s and rebuilds
/// only the per-terminal snapshot that carries them.
///
/// `parent` counts only when an option that reads it is on, so with both off a
/// changed parent keeps the cached structure exactly as on a build without
/// workers. Under `ReadOptions::popup_orphans` so does whether the terminal is
/// an orphan agent: a program becomes one with its first status report.
pub(super) fn terms_structurally_equal(
    stored: &[Terminal],
    current: &[&Terminal],
    opts: ReadOptions,
) -> bool {
    stored.len() == current.len()
        && stored
            .iter()
            .zip(current)
            .all(|(a, b)| structurally_equal(a, b, opts))
}

fn structurally_equal(a: &Terminal, b: &Terminal, opts: ReadOptions) -> bool {
    a.address == b.address
        && a.created_ms == b.created_ms
        && (a.state == "finished") == (b.state == "finished")
        && a.cwd == b.cwd
        && (!(opts.nest_workers || opts.popup_orphans) || a.parent == b.parent)
        && (!opts.popup_orphans || is_orphan_agent(a) == is_orphan_agent(b))
        && a.labels.get("herdr.space") == b.labels.get("herdr.space")
        && a.labels.get("herdr.tab") == b.labels.get("herdr.tab")
        && repository_equal(a.repository.as_ref(), b.repository.as_ref())
}
