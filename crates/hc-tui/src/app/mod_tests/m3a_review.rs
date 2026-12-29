use super::*;
use crate::input::KeybindAction as A;
use hc_vt::{Action, Key, Mods};
use serde_json::json;
fn pending(app: &mut App) {
    app.open_attach = Arc::new(|_| Box::pin(std::future::pending()));
    app.pane = pane::Pane::new(app.pane_tx.clone(), app.open_attach.clone());
    app.focused = Some("t1".into());
    app.refresh_projection();
    app.sync_target();
}
fn tabs(n: usize) -> App {
    let terms = (1..=n)
        .map(|n| {
            let mut t = crate::sidebar::fixture::term(&format!("t{n}"));
            t.pid = Some(1);
            t.labels.insert("herdr.space".into(), "work".into());
            t.labels.insert("herdr.tab".into(), format!("tab{n}"));
            t
        })
        .collect();
    app_with_terms(terms)
}
fn mouse(kind: input::MouseEventKind, x: u16, y: u16) -> input::MouseInput {
    input::MouseInput {
        kind,
        col: x,
        row: y,
        mods: Mods::NONE,
        sgr_position: None,
    }
}
#[tokio::test]
async fn an_untracked_lock_repeat_is_consumed_after_focus_loss() {
    let mut app = app_with_spaces(&[("t1", "work")]);
    pending(&mut app);
    app.live = super::keyboard_lock::live_with_lock("ctrl+g");
    for locked in [false, true] {
        app.keyboard_locked = locked;
        app.on_input(UiEvent::Focus(false), 120);
        app.on_input(
            UiEvent::Key(term_key(Key::Char('g'), Mods::CTRL, Action::Repeat)),
            120,
        );
        assert_eq!(app.keyboard_locked, locked);
        assert_eq!(app.pane.input_backlog().0, 0);
    }
}
#[tokio::test]
async fn every_final_operation_result_reconciles_skipped_focus_without_another_publish() {
    for result in [
        Ok(crate::operations::Outcome::Done),
        Err("fixture failure".into()),
    ] {
        let mut app = app_with_spaces(&[("t1", "work"), ("t2", "work")]);
        pending(&mut app);
        app.focused = None;
        app.register_test_action(crate::operations::ActionId(1), "id-host-a", true);
        app.view.documents_mut().insert(
            super::super::shared::key(),
            Arc::new(hc_proto::watch::Document {
                value: json!({"schema":1,"focus":"t2"}),
                version: 5,
                ..Default::default()
            }),
        );
        app.on_operation(Some(crate::operations::Completion {
            id: crate::operations::ActionId(1),
            core: "id-host-a".into(),
            result,
        }));
        assert_eq!(app.focused.as_deref(), Some("t2"));
    }
}
#[tokio::test]
async fn a_moved_confirmation_target_is_rejected_and_mouse_cancel_stays_in_terminal_mode() {
    let mut app = app_with_spaces(&[("t1", "work")]);
    pending(&mut app);
    app.close_layout(false);
    let super::super::dialogs::Target::Close(action) = &app.dialog.as_ref().unwrap().target else {
        panic!()
    };
    assert!(app.close_membership_valid(action));
    let mut term = app.view.inventory.get("t1").unwrap().clone();
    term.labels.insert("herdr.tab".into(), "moved".into());
    app.view.inventory_mut().replace(2, vec![term]);
    app.refresh_projection();
    let super::super::dialogs::Target::Close(action) = &app.dialog.as_ref().unwrap().target else {
        panic!()
    };
    assert!(!app.close_membership_valid(action));
    draw_to(&mut app, 120, 40);
    let cancel = app.dialog_hits.cancel;
    app.dialog_mouse(mouse(
        input::MouseEventKind::Down(input::MouseButton::Left),
        cancel.x,
        cancel.y,
    ));
    assert!(app.dialog.is_none());
    assert_eq!(app.mode, Mode::Normal);
    app.close_layout(false);
    draw_to(&mut app, 120, 40);
    app.dialog_mouse(mouse(
        input::MouseEventKind::Down(input::MouseButton::Left),
        0,
        0,
    ));
    assert!(app.dialog.is_none());
    assert_eq!(app.mode, Mode::Normal);
}
#[tokio::test]
async fn focused_tabs_are_revealed_and_one_cell_drag_outside_does_not_focus_or_reorder() {
    let mut app = tabs(12);
    pending(&mut app);
    app.area = (80, 24);
    draw_to(&mut app, 80, 24);
    app.on_action(A::SwitchTab(11), 80);
    assert!(app.shell_state.reveal_focused_tab);
    draw_to(&mut app, 80, 24);
    let target = app.projection.snapshot.focused_tab_id.clone().unwrap();
    assert!(app.hit_map.tabs.iter().any(|(_, id)| id == &target));
    app.shell_state.tab_scroll = 0;
    app.focused = Some("t1".into());
    app.refresh_projection();
    draw_to(&mut app, 80, 24);
    let rect = app.hit_map.tabs[1].0;
    app.mouse_press(
        &input::MouseInput {
            kind: input::MouseEventKind::Down(input::MouseButton::Left),
            col: rect.x,
            row: rect.y,
            mods: Mods::NONE,
            sgr_position: None,
        },
        None,
    );
    app.mouse_drag((rect.x + 1, rect.y));
    assert!(app.tab_dragged);
    app.mouse_drag((rect.x + 1, rect.y + 5));
    app.mouse_release((rect.x + 1, rect.y + 5));
    assert_eq!(app.focused.as_deref(), Some("t1"));
    assert!(app.notice.is_none());
}
#[tokio::test]
async fn overflow_drop_arrows_mean_the_entire_tab_list_and_old_core_drag_is_cancelled() {
    let mut app = tabs(3);
    pending(&mut app);
    draw_to(&mut app, 120, 40);
    app.hit_map.tab_scroll_left = ratatui::layout::Rect::new(0, 0, 3, 1);
    app.hit_map.tab_scroll_right = ratatui::layout::Rect::new(117, 0, 3, 1);
    assert_eq!(app.tab_drop_index((1, 0)), Some(0));
    assert_eq!(app.tab_drop_index((118, 0)), Some(3));
    let mut app = app_with_spaces(&[("t1", "work"), ("t2", "work")]);
    pending(&mut app);
    app.area = (120, 40);
    draw_to(&mut app, 120, 40);
    let hit = app.hit_map.pane_splits[0].clone();
    assert!(app.grab_split((hit.rect.x, hit.rect.y + 1)));
    app.view.core.as_mut().unwrap().id = "replacement".into();
    app.drag_split((hit.rect.x + 3, hit.rect.y + 1), true);
    assert!(app.chrome_drag.is_none());
    assert!(app.notice.is_none());
}

#[tokio::test]
async fn relative_agent_focus_preserves_scroll_for_visible_endpoint_rows() {
    let terms = (1..=12)
        .map(|n| {
            let mut t = crate::sidebar::fixture::term(&format!("t{n}"));
            t.pid = Some(1);
            t.created_ms = n as u64;
            t.status = Some(hc_proto::terminal::Status {
                state: "working".into(),
                app: "fixture".into(),
                ..Default::default()
            });
            t
        })
        .collect();
    let mut app = app_with_terms(terms);
    pending(&mut app);
    app.focused = Some("t1".into());
    app.refresh_projection();
    let _ = draw_to(&mut app, 120, 24);
    let visible = app.hit_map.agents.len();
    assert!((2..12).contains(&visible), "list must overflow: {visible}");

    // Moving to an already-visible agent keeps `agent_scroll` untouched.
    app.on_action(A::NextAgent, 120);
    let _ = draw_to(&mut app, 120, 24);
    assert_eq!(app.focused.as_deref(), Some("t2"));
    assert_eq!(app.shell_state.agent_scroll, 0);

    // Crossing the bottom edge advances `agent_scroll` by one row, not a page.
    for _ in 0..(visible - 1) {
        app.on_action(A::NextAgent, 120);
        let _ = draw_to(&mut app, 120, 24);
    }
    assert_eq!(app.shell_state.agent_scroll, 1);
}

#[tokio::test]
async fn an_empty_inventory_never_opens_a_size_holder_for_an_empty_address() {
    let mut app = app();
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let now = Instant::now();
    app.sched.mark_dirty(now);
    app.maybe_draw(&mut term, now).unwrap();
    assert!(app.size_leases.is_empty());
    assert_eq!(app.pane.attaches, 0);
}
#[tokio::test]
async fn a_core_replacement_retires_pending_tab_and_workspace_gestures() {
    let mut app = tabs(3);
    pending(&mut app);
    app.reconcile_published_view();
    draw_to(&mut app, 120, 40);
    let rect = app.hit_map.tabs[1].0;
    app.mouse_press(
        &input::MouseInput {
            kind: input::MouseEventKind::Down(input::MouseButton::Left),
            col: rect.x,
            row: rect.y,
            mods: Mods::NONE,
            sgr_position: None,
        },
        None,
    );
    app.mouse_drag((rect.x + 1, rect.y));
    assert!(app.tab_press.is_some());
    assert!(app.tab_dragged);
    app.view.core.as_mut().unwrap().id = "replacement".into();
    app.reconcile_published_view();
    assert!(app.tab_press.is_none());
    assert!(!app.tab_dragged);
    assert!(app.chrome_drag.is_none());
}

#[tokio::test]
async fn close_workspace_scopes_to_target_endpoint_when_workspace_ids_collide() {
    let mut local_t = crate::sidebar::fixture::term("t1");
    local_t.pid = Some(1);
    local_t.labels.insert("herdr.space".into(), "work".into());
    local_t.labels.insert("herdr.tab".into(), "main".into());

    let mut remote_t = crate::sidebar::fixture::term("box/r1");
    remote_t.pid = Some(2);
    remote_t.labels.insert("herdr.space".into(), "work".into());
    remote_t.labels.insert("herdr.tab".into(), "main".into());

    let mut app = app_with_terms(vec![local_t, remote_t]);
    app.view.machines = Some(vec![crate::sidebar::fixture::machine("box", "connected")]);
    app.focused = Some("t1".into());
    app.refresh_projection();

    let local_ws = app
        .endpoint_snapshot(&ClientEndpointId::Local)
        .unwrap()
        .workspaces[0]
        .workspace_id
        .clone();
    let remote_ws = app
        .endpoint_snapshot(&ClientEndpointId::Remote("box".into()))
        .unwrap()
        .workspaces[0]
        .workspace_id
        .clone();
    assert_eq!(
        local_ws, remote_ws,
        "fixture must exercise colliding workspace ids across endpoints"
    );

    app.close_workspace(&ClientEndpointId::Local, &local_ws);
    let dialog = app.dialog.as_ref().expect("close confirmation dialog");
    let super::super::dialogs::Body::Confirm(confirm) = &dialog.body else {
        panic!("expected confirm body");
    };
    assert!(
        confirm.detail.contains("1 pane"),
        "confirmation must count only Local's pane, got: {}",
        confirm.detail
    );
    let super::super::dialogs::Target::Close(crate::operations::Action::Close {
        terminals,
        memberships,
        ..
    }) = &dialog.target
    else {
        panic!("expected Close target");
    };
    assert_eq!(
        terminals
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        vec!["t1"],
        "closing Local workspace must never include Remote panes"
    );
    assert_eq!(
        memberships.keys().map(String::as_str).collect::<Vec<_>>(),
        vec!["t1"]
    );
    assert!(app.close_membership_valid(match &dialog.target {
        super::super::dialogs::Target::Close(action) => action,
        _ => unreachable!(),
    }));

    // Also verify closing the Remote workspace while Local stays active only
    // targets Remote's pane and preserves valid membership.
    app.dialog = None;
    app.close_workspace(&ClientEndpointId::Remote("box".into()), &remote_ws);
    let dialog = app
        .dialog
        .as_ref()
        .expect("remote close confirmation dialog");
    let super::super::dialogs::Target::Close(action) = &dialog.target else {
        panic!("expected Close target");
    };
    let crate::operations::Action::Close {
        terminals,
        memberships,
        ..
    } = action
    else {
        panic!("expected Action::Close");
    };
    assert_eq!(
        terminals
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        vec!["box/r1"]
    );
    assert_eq!(
        memberships.keys().map(String::as_str).collect::<Vec<_>>(),
        vec!["box/r1"]
    );
    assert!(app.close_membership_valid(action));
}

#[tokio::test]
async fn non_layout_actions_do_not_stall_layout_and_unrelated_errors_preserve_pending_state() {
    let mut app = app_with_spaces(&[("t1", "work"), ("t2", "work")]);
    pending(&mut app);
    app.set_operations(Arc::new(|| Box::pin(std::future::pending())));

    // 1. A non-layout action counts in `pending_actions` but NOT `pending_layout_actions()`.
    let bg_id = app
        .try_submit_action(crate::operations::Action::Machine(
            crate::operations::MachineOp::Connect {
                machine: "host-b".into(),
            },
        ))
        .expect("background action submitted");
    assert_eq!(app.pending_actions, 1);
    assert_eq!(app.pending_layout_actions(), 0);

    // 2. Arm a confirmed `sizing.pending_effect`, then deliver an unrelated failure:
    // `pending_effect` must survive.
    app.sizing.record_written(
        crate::operations::ActionId(90),
        "id-host-a".into(),
        crate::operations::LocalLayoutEffect {
            focus: Some("t3".into()),
            claim_focus: true,
            geometry_changed: true,
            ..Default::default()
        },
    );
    assert!(app.sizing.pending_effect.is_some());
    app.on_operation(Some(crate::operations::Completion {
        id: bg_id,
        core: "id-host-a".into(),
        result: Err("connect failed".into()),
    }));
    assert!(
        app.sizing.pending_effect.is_some(),
        "unrelated failed action must not clear sizing.pending_effect"
    );

    // 3. Arm a pending ephemeral popup and a machine login on an explicit ActionId:
    // an error for a different ActionId must leave both intact; an error for the
    // matching ActionId clears both.
    app.view.machines = Some(vec![crate::sidebar::fixture::machine("host-c", "offline")]);
    app.refresh_projection();
    app.log_in_or_connect("host-c".into());
    let login_id = app
        .popup_pending
        .as_ref()
        .expect("login popup armed")
        .action_id;
    assert!(app.machine_login.is_some());

    app.on_operation(Some(crate::operations::Completion {
        id: crate::operations::ActionId(login_id.0 + 99),
        core: "id-host-a".into(),
        result: Err("unrelated lane error".into()),
    }));
    assert!(
        app.popup_pending.is_some(),
        "unrelated error must not clear popup_pending"
    );
    assert!(
        app.machine_login.is_some(),
        "unrelated error must not clear machine_login"
    );

    app.on_operation(Some(crate::operations::Completion {
        id: login_id,
        core: "id-host-a".into(),
        result: Err("login popup failed".into()),
    }));
    assert!(app.popup_pending.is_none());
    assert!(app.machine_login.is_none());
}

#[tokio::test]
async fn refused_popup_and_float_submissions_never_strand_popup_pending() {
    let mut app = app_with_spaces(&[("t1", "work")]);
    pending(&mut app);
    // No operations store -> every `try_submit_action` refuses immediately.
    assert!(app.operations.is_none());

    app.run_custom_command(&super::floats::ephemeral("cat"));
    assert!(
        app.popup_pending.is_none(),
        "refused ephemeral popup must not strand popup_pending"
    );

    app.run_custom_command(&super::floats::command("exec \"${SHELL:-sh}\""));
    assert!(
        app.popup_pending.is_none(),
        "refused persistent float must not strand popup_pending"
    );
}

#[tokio::test]
async fn old_core_ran_completion_is_fenced_after_core_switch_and_preserves_new_core_layout_action()
{
    // Path 1: core switch followed by reconciliation + new-core layout action.
    let mut app = app_with_spaces(&[("t1", "work"), ("t2", "work")]);
    pending(&mut app);
    app.set_operations(Arc::new(|| Box::pin(std::future::pending())));
    app.run_custom_command(&super::floats::ephemeral("cat"));
    let old_popup_id = app
        .popup_pending
        .as_ref()
        .expect("old-core popup pending")
        .action_id;
    assert_eq!(app.pending_actions, 1);
    assert_eq!(app.pending_layout_actions(), 0);

    // Switch to a new core and reconcile, then submit a layout action on the new core.
    app.view.core.as_mut().unwrap().id = "id-host-b".into();
    app.reconcile_published_view();
    assert!(
        app.popup_pending.is_none(),
        "core switch must retire old-core popup_pending"
    );
    assert_eq!(app.pending_actions, 0);

    app.edit_layout(crate::operations::Change::Focus("t2".into()));
    assert_eq!(app.pending_actions, 1);
    assert_eq!(app.pending_layout_actions(), 1);

    // Delayed old-core Ran completion arrives after the core switch.
    app.on_operation(Some(crate::operations::Completion {
        id: old_popup_id,
        core: "id-host-a".into(),
        result: Ok(crate::operations::Outcome::Ran("t9".into(), 99)),
    }));
    assert!(
        app.popup.is_none(),
        "old-core Ran completion must never attach a popup on the new core"
    );
    assert!(app.popup_pending.is_none());
    assert_eq!(
        app.pending_actions, 1,
        "stale completion must not decrement new-core pending_actions"
    );
    assert_eq!(
        app.pending_layout_actions(),
        1,
        "stale completion must not clear new-core pending_layout_actions"
    );

    // Path 2: core id changes in view before reconcile_published_view runs.
    let mut app = app_with_spaces(&[("t1", "work")]);
    pending(&mut app);
    app.set_operations(Arc::new(|| Box::pin(std::future::pending())));
    app.run_custom_command(&super::floats::ephemeral("cat"));
    let old_popup_id = app
        .popup_pending
        .as_ref()
        .expect("old-core popup pending")
        .action_id;
    app.view.core.as_mut().unwrap().id = "id-host-c".into();
    app.on_operation(Some(crate::operations::Completion {
        id: old_popup_id,
        core: "id-host-a".into(),
        result: Ok(crate::operations::Outcome::Ran("t10".into(), 100)),
    }));
    assert!(
        app.popup.is_none(),
        "core mismatch on completion must block popup attach even before reconcile"
    );
    assert!(app.popup_pending.is_none());
    assert_eq!(app.pending_actions, 0);
}

#[tokio::test]
async fn replacing_operations_store_retires_prior_actions_and_fences_stale_completions() {
    let mut app = app_with_spaces(&[("t1", "work")]);
    pending(&mut app);
    app.set_operations(Arc::new(|| Box::pin(std::future::pending())));
    app.run_custom_command(&super::floats::ephemeral("cat"));
    let old_id = app
        .popup_pending
        .as_ref()
        .expect("popup pending before replacement")
        .action_id;
    assert_eq!(app.pending_actions, 1);

    // Replacing the store must retire all prior outstanding actions cleanly.
    app.set_operations(Arc::new(|| Box::pin(std::future::pending())));
    assert_eq!(app.pending_actions, 0);
    assert!(app.popup_pending.is_none());

    // A late completion carrying the retired ActionId is ignored.
    app.on_operation(Some(crate::operations::Completion {
        id: old_id,
        core: "id-host-a".into(),
        result: Ok(crate::operations::Outcome::Ran("t9".into(), 9)),
    }));
    assert!(app.popup.is_none());
    assert_eq!(app.pending_actions, 0);
}

#[tokio::test]
async fn single_lane_stop_retires_only_affected_lane_and_surfaces_notice() {
    let mut app = app_with_spaces(&[("t1", "work")]);
    pending(&mut app);
    app.set_operations(Arc::new(|| Box::pin(std::future::pending())));

    // Submit one Interactive popup action and one Worktree action.
    app.run_custom_command(&super::floats::ephemeral("cat"));
    let popup_id = app
        .popup_pending
        .as_ref()
        .expect("interactive popup armed")
        .action_id;
    let wt_id = app
        .try_submit_action(crate::operations::Action::WorktreePrepare {
            kind: crate::operations::WorktreeKind::New,
            workspace_id: "ws-1".into(),
            machine: None,
            folder: "/tmp/repo".into(),
            directory: "/tmp/wt".into(),
            home: None,
        })
        .expect("worktree action submitted");
    app.worktree_pending = Some(super::super::worktree::WorktreeStep {
        kind: super::super::worktree::WorktreePending::Prepare,
        id: wt_id,
    });
    assert_eq!(app.pending_actions, 2);

    // Abort ONLY the Worktree lane while Interactive and Transfer remain live.
    app.operations
        .as_ref()
        .unwrap()
        .abort_lane_for_test(crate::operations::Lane::Worktree);
    let event = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        App::operation_event(&mut app.operations),
    )
    .await
    .expect("lane stop event must arrive promptly");
    assert!(matches!(
        event,
        Some(crate::operations::StoreEvent::LaneStopped {
            lane: crate::operations::Lane::Worktree
        })
    ));

    app.on_store_event(event);
    assert!(
        app.worktree_pending.is_none(),
        "stopped Worktree lane must retire worktree_pending"
    );
    assert_eq!(
        app.popup_pending.as_ref().map(|p| p.action_id),
        Some(popup_id),
        "live Interactive lane popup must survive Worktree lane failure"
    );
    assert_eq!(
        app.pending_actions, 1,
        "only the stopped lane's action is retired"
    );
    assert_eq!(
        app.notice.as_ref().map(|n| n.title.as_str()),
        Some("Action failed")
    );

    // Subsequent submissions to the dead Worktree lane are refused cleanly.
    let refused = app.try_submit_action(crate::operations::Action::WorktreePrepare {
        kind: crate::operations::WorktreeKind::New,
        workspace_id: "ws-1".into(),
        machine: None,
        folder: "/tmp/repo".into(),
        directory: "/tmp/wt".into(),
        home: None,
    });
    assert!(refused.is_none());
    assert_eq!(app.pending_actions, 1);
}
