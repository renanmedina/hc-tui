//! `edit_scrollback` (`prefix+e`): export a bounded UTF-8 tail snapshot of the
//! focused pane's scrollback and open it in an ephemeral 90% editor popup on
//! the pane's machine (`machine.exec` private temp file + trap cleanup).

use std::time::Instant;

use super::App;
use super::creation::program_env;
use super::popup::PopupPending;
use crate::operations::Action;
use crate::popup_size::{PopupSize, resolve_popup_geometry};

/// Maximum UTF-8 bytes exported per scrollback editor snapshot (1 MiB, well
/// inside `machine.exec`'s 8 MiB stdin limit).
pub(crate) const SCROLLBACK_EXPORT_MAX_BYTES: usize = 1024 * 1024;

impl App {
    pub(super) fn edit_focused_scrollback(&mut self) {
        if self.sync_core_drift() {
            self.show_notice("Restart required", "Remote core changed; restart hc-tui.");
            return;
        }
        if self
            .popup_pending
            .as_ref()
            .is_some_and(|pending| pending.persistent)
        {
            self.show_notice(
                "Editor unavailable",
                "A persistent popup is currently opening",
            );
            return;
        }
        let Some(pane_id) = self.focused.clone() else {
            self.show_notice("Scrollback unavailable", "No focused terminal pane");
            return;
        };
        let Some(vt) = self.displayed_pane(&pane_id).and_then(|p| p.vt_ref()) else {
            self.show_notice(
                "Scrollback unavailable",
                "Focused terminal buffer is not ready yet",
            );
            return;
        };
        let snapshot = match vt.export_scrollback_tail(SCROLLBACK_EXPORT_MAX_BYTES) {
            Ok(snapshot) => snapshot,
            Err(err) => {
                self.show_notice(
                    "Scrollback unavailable",
                    &format!("Failed to read scrollback: {err}"),
                );
                return;
            }
        };
        if self.mode == super::Mode::Copy {
            self.exit_copy_mode(false);
        }
        if self.popup.is_some() || self.popup_pending.is_some() {
            self.dismiss_popup();
        }
        let machine = crate::project::machine_of(&pane_id).map(str::to_owned);
        let cwd = self
            .view
            .inventory
            .get(&pane_id)
            .map(|t| t.cwd.clone())
            .filter(|s| !s.is_empty());
        let width = Some(PopupSize::Percent(90));
        let height = Some(PopupSize::Percent(90));
        let size = resolve_popup_geometry(width, height, self.frame_area()).map(|geometry| {
            hc_proto::terminal::InitialSize {
                cols: geometry.terminal_cols,
                rows: geometry.terminal_rows,
            }
        });
        let mut env = program_env();
        env.extend(self.focused_command_env());
        let line = snapshot
            .last_non_empty_line
            .and_then(|n| u32::try_from(n).ok());

        let action = Action::EditScrollback {
            content: snapshot.text.into_bytes(),
            line,
            cwd,
            machine,
            env,
            size,
            display: self.host_facts.display(),
        };
        if let Some(action_id) = self.try_submit_action(action) {
            self.popup_pending = Some(PopupPending {
                action_id,
                width,
                height,
                persistent: false,
                owner: String::new(),
                command: String::new(),
            });
        }
        self.sched.mark_dirty(Instant::now());
    }
}
