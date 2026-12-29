//! Regression tests for unified `OverlayPlan` precedence, post-resize hit
//! invalidation, key-repeat overlay identity, and background worker restarts.

use super::focus_request_gates::{file_preview, popup};
use super::*;
use crate::app::input::{MouseButton, MouseEventKind};
use crate::input::KeybindAction as A;
use crate::testcore::DEADLINE;
use hc_vt::{Action, Key, Mods};
use ratatui::layout::Rect;
use serde_json::json;

#[tokio::test]
async fn modal_opened_in_resize_mode_receives_keys_before_resize_handler() {
    let mut app = app_with_spaces(&[("t1", "work")]);
    app.focused = Some("t1".into());
    app.refresh_projection();
    app.mode = Mode::Resize;
    app.help = true;

    app.on_input(
        UiEvent::Key(term_key(Key::Escape, Mods::NONE, Action::Press)),
        120,
    );

    assert!(!app.help, "Esc must close the topmost Help modal");
    assert_eq!(
        app.mode,
        Mode::Resize,
        "Resize mode underneath must not swallow keys meant for an active modal"
    );
}

#[tokio::test]
async fn file_preview_over_popup_blocks_image_paste_and_hides_cursor() {
    let mut app = app_with_spaces(&[("t1", "work"), ("t2", "work")]);
    app.focused = Some("t1".into());
    app.refresh_projection();
    popup(&mut app);
    app.image_paste_remote = true;

    assert_eq!(
        app.clipboard_image_target(),
        Some(crate::app::image_paste::ImagePasteTarget::Popup(
            "t2".into()
        )),
        "bare popup receives clipboard image paste"
    );

    file_preview(&mut app);
    assert_eq!(
        app.clipboard_image_target(),
        None,
        "FilePreview above Popup must block image paste into the hidden popup"
    );

    draw_to(&mut app, 100, 30);
    assert!(
        app.want_cursor.pos.is_none(),
        "FilePreview above Popup must hide the host cursor"
    );
}

#[tokio::test]
async fn update_modal_hides_cursor_and_changes_key_routing_context() {
    let mut app = app_with_spaces(&[("t1", "work")]);
    app.focused = Some("t1".into());
    app.refresh_projection();
    let baseline = app.key_context();

    app.update_latest = Some("9.9.9".into());
    app.open_update();
    assert!(app.update_modal.is_some());
    assert_ne!(
        app.key_context(),
        baseline,
        "opening UpdateModal must change key repeat context"
    );

    draw_to(&mut app, 100, 30);
    assert!(
        app.want_cursor.pos.is_none(),
        "UpdateModal must suppress underlying pane cursor"
    );

    // Distinct popup instances must also produce distinct key contexts.
    app.update_modal = None;
    popup(&mut app);
    let first_popup = app.key_context();
    app.popup.as_mut().unwrap().terminal = "t9".into();
    assert_ne!(
        app.key_context(),
        first_popup,
        "switching popup terminals must change key repeat context"
    );
}

#[tokio::test]
async fn resize_clears_all_cached_hit_maps_and_guards_stale_outside_clicks() {
    let mut app = app_with_spaces(&[("t1", "work")]);
    app.focused = Some("t1".into());
    app.refresh_projection();
    app.on_action(A::RenameTab, 120);
    assert!(app.dialog.is_some());

    // Draw once so hit maps and dialog_hits are populated.
    draw_to(&mut app, 100, 30);
    assert!(!app.hit_map.workspaces.is_empty());
    assert!(!app.dialog_hits.area.is_empty());
    app.update_toast_hit = Rect::new(1, 1, 10, 2);
    app.take_control_hit = Rect::new(2, 2, 10, 1);
    app.notification_hit = Rect::new(3, 3, 12, 2);

    // Resize must immediately invalidate all cached hit rects.
    app.on_input(UiEvent::Resize { cols: 80, rows: 24 }, 80);
    assert!(app.hit_map.workspaces.is_empty());
    assert!(app.dialog_hits.area.is_empty());
    assert!(app.help_hits.area.is_empty());
    assert!(app.navigator_hits.area.is_empty());
    assert!(app.settings_hits.popup.is_empty());
    assert!(app.file_preview_hits.area.is_empty());
    assert!(app.update_toast_hit.is_empty());
    assert!(app.take_control_hit.is_empty());
    assert!(app.notification_hit.is_empty());

    // Clicking before the post-resize redraw must not spuriously dismiss the dialog.
    app.on_mouse(input::MouseInput {
        kind: MouseEventKind::Down(MouseButton::Left),
        col: 0,
        row: 0,
        mods: Mods::NONE,
        sgr_position: None,
    });
    assert!(
        app.dialog.is_some(),
        "stale-geometry click right after Resize must not dismiss open Dialog"
    );
}

#[tokio::test]
async fn restarting_operations_workers_routes_seen_waiting_and_branch_to_replacement_opener() {
    let mut app = app_with_spaces(&[("t1", "work")]);
    let mut term = crate::sidebar::fixture::agent("t1", "idle");
    term.labels.insert("herdr.space".into(), "work".into());
    term.labels.insert("herdr.tab".into(), "tab".into());
    term.turn = 3;
    term.cwd = "/tmp/repo".into();
    term.pid = Some(100);
    app.view = crate::sidebar::fixture::view(vec![term], vec![]);
    app.focused = Some("t1".into());
    app.refresh_projection();

    // First start of operations workers (will be superseded).
    let (first_tx, _first_rx) = mpsc::channel(4);
    let (first_rpc, _) = crate::testcore::openers(first_tx);
    app.set_operations(first_rpc);

    // Second start of operations workers replaces seen, waiting, and branch workers.
    let (second_tx, mut second_rx) = mpsc::channel(8);
    let (second_rpc, _) = crate::testcore::openers(second_tx);
    app.set_operations(second_rpc);

    let now = Instant::now();
    app.share_seen();
    app.tick_waiting(now);
    app.tick_branch(now);

    let mut methods = std::collections::HashSet::new();
    let deadline = Instant::now() + DEADLINE;
    while methods.len() < 2 && Instant::now() < deadline {
        let mut core = tokio::time::timeout(DEADLINE, second_rx.recv())
            .await
            .expect("replacement opener must receive worker connections")
            .expect("channel open");
        core.read_hello().await;
        core.answer_hello(true, &["terminal.label", "machine.exec"], &[])
            .await;
        let req = core.read_request().await;
        if let Some(method) = req["method"].as_str() {
            methods.insert(method.to_owned());
        }
        core.reply(&req["id"], json!({"stdout": "", "code": 0}))
            .await;
    }

    assert!(
        methods.contains("terminal.label"),
        "restarted seen worker must send terminal.label over replacement opener: {methods:?}"
    );
    assert!(
        methods.contains("machine.exec"),
        "restarted probe workers must send machine.exec over replacement opener: {methods:?}"
    );
}

#[tokio::test]
async fn direct_keyboard_lock_is_blocked_by_update_modal_peek_and_popup_pending() {
    let mut app = app_with_spaces(&[("t1", "work"), ("t2", "work")]);
    app.focused = Some("t1".into());
    app.refresh_projection();
    // Configure a direct `ctrl+g` toggle_lock binding.
    let cfg: crate::config::Config = toml::from_str("[keys]\ntoggle_lock = 'ctrl+g'\n").unwrap();
    app.live = cfg.live_keybinds_with_diagnostics().unwrap().0;

    let send_ctrl_g = |app: &mut App| {
        app.on_input(
            UiEvent::Key(term_key(Key::Char('g'), Mods::CTRL, Action::Press)),
            120,
        );
    };

    // 1. UpdateModal open -> direct lock binding must NOT lock keyboard.
    app.update_latest = Some("9.9.9".into());
    app.open_update();
    assert!(app.update_modal.is_some());
    send_ctrl_g(&mut app);
    assert!(
        !app.keyboard_locked,
        "UpdateModal must block direct toggle_lock"
    );
    app.update_modal = None;

    // 2. Peek overlay open -> direct lock binding must NOT lock keyboard.
    app.peek = Some(crate::app::popup::PeekState {
        pane: app.new_pane(),
        terminal: "t2".into(),
        created_ms: 1,
        owner_tab: None,
        seen: true,
    });
    send_ctrl_g(&mut app);
    assert!(!app.keyboard_locked, "Peek must block direct toggle_lock");
    app.peek = None;

    // 3. PopupPending active -> direct lock binding must NOT lock keyboard.
    app.popup_pending = Some(crate::app::popup::PopupPending {
        action_id: crate::operations::ActionId(1),
        width: None,
        height: None,
        persistent: false,
        owner: String::new(),
        command: String::new(),
    });
    send_ctrl_g(&mut app);
    assert!(
        !app.keyboard_locked,
        "PopupPending must block direct toggle_lock"
    );
    app.popup_pending = None;

    // 4. With no modal overlay open, direct `ctrl+g` locks and unlocks cleanly.
    send_ctrl_g(&mut app);
    assert!(
        app.keyboard_locked,
        "direct toggle_lock must work when no overlay is open"
    );
    send_ctrl_g(&mut app);
    assert!(!app.keyboard_locked);
}
