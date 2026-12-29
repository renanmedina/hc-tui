// Derived from herdr src/client/shell/input.rs and composition.rs (Apache-2.0).
use super::*;

impl App {
    /// One neutral input event. Returns `true` when client visual state may
    /// have changed (pass-through mouse moves/wheels that only forward bytes
    /// to a tracking pane return `false`).
    pub(super) fn on_input(&mut self, ev: UiEvent, width: u16) -> bool {
        self.sync_core_drift();
        // While an image read is in flight, terminal-directed input —
        // keys, pastes, IME text — queues behind it in order; mouse,
        // resize and focus keep running. Replayed events from the
        // finished read skip the hold so the drain cannot re-queue.
        if !self.image_read_replay
            && matches!(ev, UiEvent::Key(_) | UiEvent::Paste(_) | UiEvent::Text(_))
            && let Some(read) = self.image_read.as_mut()
        {
            read.held.push_back(ev);
            return true;
        }
        let before = self.focused.clone();
        let mode_before = self.mode.clone();
        let mut dirty = true;
        match ev {
            UiEvent::Resize { cols, rows } => {
                self.area = (cols, rows);
                // The rows a drag was measured on are gone.
                self.end_presses();
                self.sizing.authorize_local_geometry();
                // Last frame's shell and overlay hit rectangles no longer
                // match the screen: clear every cached hit map until the next
                // draw rebuilds them, so stale geometry never mis-clicks or
                // confirms a deletion.
                self.clear_hit_caches();
                self.popup_resize();
                self.pending_mode_reassert = true;
                if let Some(geometry) = crate::mouse_geometry::HostGeometry::current() {
                    let pitch = (
                        geometry.width_px / u32::from(geometry.cols),
                        geometry.height_px / u32::from(geometry.rows),
                    );
                    if pitch.0 > 0 && pitch.1 > 0 {
                        self.on_host_reply(crate::host::HostReply::CellSize {
                            width_px: pitch.0,
                            height_px: pitch.1,
                        });
                    }
                }
            }
            UiEvent::Focus(focused) => {
                let was_focused = self.outer_focused;
                self.outer_focused = Some(focused);
                if focused {
                    let _ = (self.host_control)(crate::host::SCHEME_QUERY.as_bytes());
                    let cooled_down = self.last_mode_reassert.is_none_or(|at| {
                        Instant::now().saturating_duration_since(at)
                            >= std::time::Duration::from_millis(250)
                    });
                    if was_focused != Some(true) || cooled_down {
                        self.pending_mode_reassert = true;
                    }
                    self.mark_active_seen();
                } else {
                    // The release may go to another window.
                    self.end_presses();
                    self.release_pane_leases();
                }
                self.pane.focused(focused);
            }
            UiEvent::Paste(text) => {
                // Paste is never parsed as UI keys. The image bridge
                // claims an empty paste (image-only Ctrl+Shift+V) or a
                // single dropped image path on remote-capable targets;
                // anything else stays text exactly as before.
                if !self.try_image_paste_bridge(&text) {
                    // The reference's Paste arm: a popup selection clears on
                    // paste, and routing follows the single OverlayPlan order.
                    self.clear_popup_selection();
                    let lossy = String::from_utf8_lossy(&text);
                    self.dispatch_text_or_paste(&lossy, Some(&text));
                }
            }
            UiEvent::Key(key) => self.on_key(key, width),
            UiEvent::Text(text) => {
                // IME/commit text: bytes only, never a UI binding.
                self.dispatch_text_or_paste(&text, None);
            }
            UiEvent::Mouse(mouse) => {
                dirty = self.on_host_mouse(mouse) == pane_mouse::MouseOutcome::Changed;
            }
            UiEvent::Unsupported => {
                dirty = false;
            }
            UiEvent::InputRejected(reason) => self.reject_input(reason),
        }
        self.resume_mobile_switcher_if_ready();
        if self.focused != before && self.mode != Mode::Navigate {
            self.sizing.authorize_local_focus();
            self.previous_pane = before.clone();
            self.persist_focus();
        }
        dirty || self.focused != before || self.mode != mode_before
    }

    /// Clears every cached screen hit map after a resize so pointer events
    /// arriving before the next frame never click stale coordinates.
    pub(super) fn clear_hit_caches(&mut self) {
        self.hit_map = ShellHitMap::default();
        self.dialog_hits = Default::default();
        self.worktree_hits = Default::default();
        self.help_hits = Default::default();
        self.navigator_hits = Default::default();
        self.settings_hits = Default::default();
        self.file_preview_hits = Default::default();
        self.file_preview_scroll_grab = None;
        self.help_scroll_grab = None;
        self.update_toast_hit = ratatui::layout::Rect::default();
        self.take_control_hit = ratatui::layout::Rect::default();
        self.notification_hit = ratatui::layout::Rect::default();
        if let Some(modal) = self.update_modal.as_mut() {
            modal.render = Default::default();
        }
    }

    /// Routes bracketed paste (`raw_paste = Some(bytes)`) or IME committed text
    /// (`raw_paste = None`) according to [`super::overlay::OverlayPlan`].
    fn dispatch_text_or_paste(&mut self, text: &str, raw_paste: Option<&[u8]>) {
        use super::overlay::{OverlayKind, OverlayPlan};
        match OverlayPlan::from_app(self).topmost {
            Some(OverlayKind::FilePreview) => {
                let _ = self.insert_file_preview_text(text);
            }
            Some(OverlayKind::Popup) => match raw_paste {
                Some(bytes) => {
                    let _ = self.popup_paste(bytes);
                }
                None => {
                    let _ = self.popup_text(text.as_bytes().to_vec());
                }
            },
            Some(OverlayKind::Dialog) => {
                let _ = self.insert_dialog_text(text);
            }
            Some(OverlayKind::Worktree) => {
                let _ = self.insert_worktree_text(text);
            }
            Some(OverlayKind::Help) => {
                if self.help_state.search_focused && self.help_state.query.insert(text) {
                    self.help_state.scroll = 0;
                }
            }
            Some(OverlayKind::Navigator) => {
                if let Some(navigator) = self.navigator.as_mut()
                    && navigator.search_focused
                    && navigator.query.insert(text)
                {
                    navigator.filter = None;
                    navigator.selected = None;
                }
            }
            Some(
                OverlayKind::PopupPending
                | OverlayKind::Peek
                | OverlayKind::GlobalMenu
                | OverlayKind::ContextMenu
                | OverlayKind::Machines
                | OverlayKind::UpdateModal
                | OverlayKind::Settings,
            ) => {
                // Non-text modal/observe-only overlays swallow paste and IME text.
            }
            None => {
                if self.insert_copy_search_text(text) {
                    return;
                }
                if self.mode == Mode::Normal && !self.prefix.armed() {
                    self.reset_displayed_scroll();
                    match raw_paste {
                        Some(bytes) => self.pane.paste(bytes),
                        None => self.pane.input_encoded(text.as_bytes().to_vec()),
                    }
                }
            }
        }
    }

    /// Derived from herdr src/client/shell/input.rs `host_text_commit`
    /// (Apache-2.0): while the host reports every key as an escape
    /// code, plain arriving text is an IME/compose commit — forward it
    /// as text, never as invented key reports. A legacy host keeps
    /// only non-ASCII text on this route; non-ASCII has no key.
    pub(super) fn host_text_commit(&self, key: &input::TerminalKey) -> Option<String> {
        let plan = super::overlay::OverlayPlan::from_app(self);
        if !self.host_reports_all_keys
            || key.input.action != hc_vt::Action::Press
            || self.mode != Mode::Normal
            || !plan.allows_terminal_text_commit()
        {
            return None;
        }
        let plain_text = key.vt_bytes.first().is_some_and(|b| *b != 0x1b);
        // Our `Mode::Normal` includes the armed prefix — the reference's
        // `mode != Terminal` check covers its separate Prefix mode, so
        // the armed prefix must also opt out (#5255 direction reversed:
        // Ctrl+B then plain text still runs bindings).
        if self.prefix.armed() {
            return None;
        }
        let text = key.text_commit.as_ref().filter(|_| plain_text)?;
        (self.host_reports_key_releases || !text.is_ascii()).then(|| text.clone())
    }

    fn desired_keyboard_report_all(&mut self) -> bool {
        const REPORT_ALL: u8 = 0b0000_1000;
        let pane_wants = self
            .pane
            .vt()
            .and_then(|vt| vt.kitty_flags().ok())
            .is_some_and(|f| f & REPORT_ALL != 0);
        pane_wants || self.mode == Mode::Navigate || self.prefix.armed()
    }

    /// `shell_runtime.rs::sync_client_shell_keyboard_report_all`: escalates
    /// Kitty keyboard flags to report-all while the pane negotiates it or a
    /// binding mode is active. Uses `CSI =<flags>;1u` on confirmed Kitty hosts
    /// so the startup stack depth stays balanced at 1.
    pub(super) fn sync_keyboard_report_all(&mut self) {
        let desired = self.desired_keyboard_report_all();
        if desired == self.host_reports_all_keys {
            return;
        }
        let sequence: &[u8] = if self.host_reports_key_releases {
            if desired {
                b"\x1b[=31;1u"
            } else {
                b"\x1b[=7;1u"
            }
        } else if desired {
            b"\x1b[<u\x1b[>31u"
        } else {
            b"\x1b[<u\x1b[>7u"
        };
        if (self.host_control)(sequence).is_ok() {
            self.host_reports_all_keys = desired;
        }
    }

    /// Re-emits idempotent host input modes (bracketed paste, focus, scheme
    /// reports, disabled wrap, mouse reporting, modifyOtherKeys, and Kitty
    /// keyboard set-mode) after a resize or focus-in so terminals rebuilt by a
    /// web/mux host recover input handling even when cached booleans match.
    pub(super) fn reassert_host_modes(&mut self) {
        self.pending_mode_reassert = false;
        let (mouse_enabled, pixel_mouse) = self.desired_host_mouse();
        let report_all = self.desired_keyboard_report_all();
        let Ok(sequence) = crate::terminal_modes::reassert_host_modes_sequence(
            mouse_enabled,
            pixel_mouse,
            self.host_reports_key_releases,
            report_all,
            self.host_modify_other_keys,
        ) else {
            return;
        };
        if (self.host_control)(&sequence).is_ok() {
            self.host_mouse_capture_active = mouse_enabled;
            self.host_pixel_mouse_active = pixel_mouse;
            if self.host_reports_key_releases {
                self.host_reports_all_keys = report_all;
            }
            self.last_mode_reassert = Some(Instant::now());
        }
    }

    /// Records the startup `modifyOtherKeys` sequence selected by `TermGuard`
    /// so mode reassertion replays only what the host was configured for.
    pub fn set_host_modify_other_keys(&mut self, seq: Option<&'static str>) {
        self.host_modify_other_keys = seq;
    }

    /// Injects the host-mode control sink (keyboard pop/push bytes).
    /// The default is inert so tests never touch a real terminal.
    pub fn set_host_control(&mut self, sink: HostControlSink) {
        self.host_control = sink;
        self.last_window_title = None;
    }

    /// `set_host_erase_byte`: only a measured `^H` VERASE arms the
    /// Backspace rewrite — never assumed.
    pub fn set_host_erase_byte(&mut self, erase: Option<u8>) {
        self.host_erase_is_ctrl_h = erase == Some(0x08);
    }

    /// Derived from herdr src/client/shell/input.rs `host_erase_key`
    /// (Apache-2.0): a raw 0x08 (or ESC 0x08) from a `^H`-erase host is
    /// its Backspace key — reissued with kind and raw bytes preserved.
    pub(super) fn host_erase_key(&self, key: input::TerminalKey) -> input::TerminalKey {
        if !self.host_erase_is_ctrl_h {
            return key;
        }
        let mods = match key.vt_bytes.as_slice() {
            [0x08] => hc_vt::Mods::NONE,
            [0x1b, 0x08] => hc_vt::Mods::ALT,
            _ => return key,
        };
        input::TerminalKey::new(hc_vt::KeyInput {
            key: hc_vt::Key::Backspace,
            mods,
            action: key.input.action,
        })
        .with_vt_bytes(key.vt_bytes)
    }
}
