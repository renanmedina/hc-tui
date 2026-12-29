//! Derived single source of truth for overlay Z-order, input routing,
//! clipboard-image targeting, cursor/mode-bar suppression, and key-repeat
//! context identity.
//!
//! `App` retains its existing per-overlay state fields so domain controllers
//! and tests stay decoupled, while [`OverlayPlan::from_app`] computes the
//! authoritative precedence once from those fields so draw, keyboard, mouse,
//! paste/IME text, image paste, and repeat-lease contexts never diverge.

use super::App;

/// Every interactive modal or floating overlay in strict top-to-bottom
/// precedence order.
///
/// Draw composition paints the reverse of this order (bottom-to-top), so the
/// topmost visually rendered overlay is always the one that receives keyboard,
/// mouse, paste, IME text, and clipboard-image routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OverlayKind {
    /// Quick Preview modal (`Ctrl+Click` file/image/audio/HTML). May open over
    /// a tiled pane or over a floating popup terminal.
    FilePreview,
    /// Active floating popup terminal (ephemeral popup, persistent float,
    /// worker popup, or machine-login terminal). Sits above `Machines` while a
    /// login terminal is open and retains keys while keyboard-locked.
    Popup,
    /// Pending `terminal.run` / `EditScrollback` popup still in flight.
    /// Swallows input over `Machines` and panes until it spawns or fails.
    PopupPending,
    /// Observe-only worker peek overlay.
    Peek,
    /// Confirmation or rename dialog.
    Dialog,
    /// Worktree create/open/remove modal.
    Worktree,
    /// Sidebar footer command menu.
    GlobalMenu,
    /// Right-click context menu.
    ContextMenu,
    /// Machines / Herdr Network status modal (steps aside while `Popup` shows).
    Machines,
    /// Update / release-notes / in-client installer modal.
    UpdateModal,
    /// Settings modal.
    Settings,
    /// Go-to navigator modal.
    Navigator,
    /// Keybindings help modal.
    Help,
}

/// Overlay identity captured in [`super::key_routing::Context`] so a held key
/// stops repeating whenever the topmost overlay changes, opens, closes, or
/// switches to a different popup terminal or preview generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OverlayIdentity {
    pub(super) topmost: Option<OverlayKind>,
    pub(super) popup_instance: Option<(String, u64)>,
    pub(super) file_preview_seq: Option<u64>,
}

/// Snapshot of the active overlay stack derived from [`App`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OverlayPlan {
    pub(super) topmost: Option<OverlayKind>,
    pub(super) identity: OverlayIdentity,
    /// Whether the mode bar on the bottom row is suppressed by an open modal
    /// (floating `Popup` / `Peek` leave the mode bar untouched).
    pub(super) suppresses_mode_bar: bool,
    /// Whether the underlying tiled pane's cursor must be hidden.
    pub(super) hides_pane_cursor: bool,
    /// Whether a full-screen/dimmed modal covers underlying pane hyperlinks.
    pub(super) covers_pane_hyperlinks: bool,
}

impl OverlayPlan {
    pub(super) fn from_app(app: &App) -> Self {
        let topmost = if app.file_preview.is_some() {
            Some(OverlayKind::FilePreview)
        } else if app.popup.is_some() {
            Some(OverlayKind::Popup)
        } else if app.popup_pending.is_some() {
            Some(OverlayKind::PopupPending)
        } else if app.peek.is_some() {
            Some(OverlayKind::Peek)
        } else if app.dialog.is_some() {
            Some(OverlayKind::Dialog)
        } else if app.worktree.is_some() {
            Some(OverlayKind::Worktree)
        } else if app.global_menu.is_some() {
            Some(OverlayKind::GlobalMenu)
        } else if app.menu.is_some() {
            Some(OverlayKind::ContextMenu)
        } else if app.machines.is_some() {
            Some(OverlayKind::Machines)
        } else if app.update_modal.is_some() {
            Some(OverlayKind::UpdateModal)
        } else if app.settings.is_some() {
            Some(OverlayKind::Settings)
        } else if app.navigator.is_some() {
            Some(OverlayKind::Navigator)
        } else if app.help {
            Some(OverlayKind::Help)
        } else {
            None
        };

        let any_modal = app.help
            || app.file_preview.is_some()
            || app.dialog.is_some()
            || app.worktree.is_some()
            || app.menu.is_some()
            || app.global_menu.is_some()
            || app.machines.is_some()
            || app.navigator.is_some()
            || app.settings.is_some()
            || app.update_modal.is_some();

        let covers_pane_hyperlinks = app.help
            || app.file_preview.is_some()
            || app.dialog.is_some()
            || app.worktree.is_some()
            || app.navigator.is_some()
            || app.settings.is_some()
            || app.update_modal.is_some()
            || app.machines.is_some();

        let hides_pane_cursor = any_modal || app.popup_pending.is_some() || app.peek.is_some();

        let popup_instance = app
            .popup
            .as_ref()
            .map(|popup| (popup.terminal.clone(), popup.created_ms));
        let file_preview_seq = app.file_preview.as_ref().map(|modal| modal.seq);

        Self {
            topmost,
            identity: OverlayIdentity {
                topmost,
                popup_instance,
                file_preview_seq,
            },
            suppresses_mode_bar: any_modal,
            hides_pane_cursor,
            covers_pane_hyperlinks,
        }
    }

    /// Whether host IME/committed text may route directly to a terminal
    /// surface (either the focused tiled pane or the topmost popup terminal).
    pub(super) fn allows_terminal_text_commit(&self) -> bool {
        matches!(self.topmost, None | Some(OverlayKind::Popup))
    }
}
