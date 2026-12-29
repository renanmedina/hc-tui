use super::*;
use crate::app::dialogs::{Body, Target};
use crate::structure::{Adoption, Document};
use crate::testcore;
use hc_vt::{Action, Key, Mods};
use serde_json::json;
use std::collections::BTreeMap;

const OPAQUE_SPACE: &str = "0123456789abcdef0123456789abcdef";

fn pending(app: &mut App) {
    app.open_attach = Arc::new(|_| Box::pin(std::future::pending()));
    app.pane = pane::Pane::new(app.pane_tx.clone(), app.open_attach.clone());
}

fn operations(app: &mut App) -> mpsc::Receiver<testcore::FakeCore> {
    let (accepted, rx) = mpsc::channel(4);
    let (rpc, _sub) = testcore::openers(accepted);
    app.set_operations(rpc);
    app.view.core.as_mut().unwrap().id = "core-fake-1".into();
    rx
}

async fn settle(app: &mut App) {
    let result = tokio::time::timeout(
        testcore::DEADLINE,
        App::operation_result(&mut app.operations),
    )
    .await
    .unwrap();
    app.on_operation(result);
}

fn press(key: Key) -> input::TerminalKey {
    term_key(key, Mods::NONE, Action::Press)
}

fn clear_rename(app: &mut App) {
    app.dialog_key(&term_key(Key::Char('c'), Mods::CTRL, Action::Press));
}

fn automatic_workspace_app(folder: &str) -> (App, String, String) {
    let mut term = crate::sidebar::fixture::term("t1");
    term.pid = Some(1);
    term.cwd = format!("/home/user/{folder}");
    term.labels
        .insert("herdr.space".into(), OPAQUE_SPACE.into());
    term.labels.insert("herdr.tab".into(), "tab-1".into());
    let ws_id = format!("space:{}:{OPAQUE_SPACE}", OPAQUE_SPACE.len());
    let key = format!("0:/{ws_id}");
    let own = Document {
        adoptions: BTreeMap::from([(
            key.clone(),
            Adoption {
                machine: None,
                space: OPAQUE_SPACE.into(),
                tabs: BTreeMap::new(),
                name: folder.into(),
                custom_label: false,
                extra: BTreeMap::new(),
            },
        )]),
        ..Default::default()
    };
    let mut app = app_with_terms(vec![term]);
    pending(&mut app);
    app.view.documents_mut().insert(
        super::super::shared::key(),
        Arc::new(hc_proto::watch::Document {
            value: serde_json::to_value(&own).unwrap(),
            version: 1,
            ..Default::default()
        }),
    );
    app.refresh_projection();
    let ws = &app.projection.snapshot.workspaces[0];
    assert_eq!(ws.workspace_id, ws_id);
    assert_eq!(ws.label, folder);
    assert!(!ws.custom_label);
    (app, ws_id, key)
}

fn custom_workspace_app(label: &str) -> (App, String, String) {
    let mut app = app_with_spaces(&[("t1", label)]);
    pending(&mut app);
    let ws = &app.projection.snapshot.workspaces[0];
    assert_eq!(ws.label, label);
    assert!(ws.custom_label);
    let ws_id = ws.workspace_id.clone();
    let key = format!("0:/{ws_id}");
    (app, ws_id, key)
}

#[track_caller]
fn open_workspace_rename(app: &mut App, ws_id: &str, expected_label: &str, expected_custom: bool) {
    let endpoint = app.projection.active_endpoint_id.clone();
    app.rename_workspace_for(&endpoint, ws_id);
    let dialog = app.dialog.as_ref().expect("rename dialog should open");
    let Target::Workspace { proposal, .. } = &dialog.target else {
        panic!("expected workspace rename dialog target");
    };
    assert_eq!(proposal.name, expected_label);
    assert_eq!(proposal.custom_label, expected_custom);
    let Body::Rename(rename) = &dialog.body else {
        panic!("expected rename dialog body");
    };
    assert_eq!(rename.input.as_str(), expected_label);
}

#[tokio::test]
async fn automatic_workspace_unchanged_enter_closes_without_renaming() {
    let (mut app, ws_id, _) = automatic_workspace_app("acme-shop");
    let mut rx = operations(&mut app);
    open_workspace_rename(&mut app, &ws_id, "acme-shop", false);

    app.dialog_key(&press(Key::Enter));

    assert!(app.dialog.is_none());
    assert_eq!(
        app.pending_actions, 0,
        "unchanged Enter on automatic workspace must not submit RenameSpace"
    );
    assert!(app.notice.is_none());
    tokio::task::yield_now().await;
    assert!(rx.try_recv().is_err());

    let mut term = app.view.inventory.get("t1").unwrap().clone();
    term.cwd = "/home/user/core-api".into();
    let seq = app.view.inventory.seq() + 1;
    app.view.inventory_mut().replace(seq, vec![term]);
    app.reconcile_published_view();
    assert_eq!(app.projection.snapshot.workspaces[0].label, "core-api");
    assert!(!app.projection.snapshot.workspaces[0].custom_label);
}

#[tokio::test]
async fn automatic_workspace_surrounding_whitespace_closes_without_renaming() {
    let (mut app, ws_id, _) = automatic_workspace_app("acme-shop");
    let mut rx = operations(&mut app);
    open_workspace_rename(&mut app, &ws_id, "acme-shop", false);

    app.dialog_key(&press(Key::Home));
    app.insert_dialog_text(" ");
    app.dialog_key(&press(Key::End));
    app.insert_dialog_text(" ");
    let Body::Rename(rename) = &app.dialog.as_ref().unwrap().body else {
        panic!("expected rename dialog body");
    };
    assert_eq!(rename.input.as_str(), " acme-shop ");

    app.dialog_key(&press(Key::Enter));

    assert!(app.dialog.is_none());
    assert_eq!(
        app.pending_actions, 0,
        "whitespace-padded unchanged Enter on automatic workspace must not submit RenameSpace"
    );
    assert!(app.notice.is_none());
    tokio::task::yield_now().await;
    assert!(rx.try_recv().is_err());

    let (mut app, ws_id, _) = automatic_workspace_app(" acme-shop ");
    let mut rx = operations(&mut app);
    open_workspace_rename(&mut app, &ws_id, " acme-shop ", false);
    app.dialog_key(&press(Key::Enter));
    assert!(app.dialog.is_none());
    assert_eq!(app.pending_actions, 0);
    assert!(app.notice.is_none());
    tokio::task::yield_now().await;
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn automatic_workspace_edited_label_emits_trimmed_custom_rename() {
    let (mut app, ws_id, key) = automatic_workspace_app("acme-shop");
    let mut rx = operations(&mut app);
    open_workspace_rename(&mut app, &ws_id, "acme-shop", false);

    clear_rename(&mut app);
    app.insert_dialog_text(" core-api ");

    let server = tokio::spawn(async move {
        let mut core = rx.recv().await.unwrap();
        core.read_hello().await;
        core.answer_hello(true, &["doc.get", "doc.set"], &[]).await;
        let read = core.read_request().await;
        assert_eq!(read["method"], "doc.get");
        core.reply(&read["id"], json!({"value": null, "version": 0}))
            .await;
        let write = core.read_request().await;
        assert_eq!(write["method"], "doc.set");
        let adoption = &write["params"]["value"]["adoptions"][&key];
        assert_eq!(adoption["name"], "core-api");
        assert_eq!(adoption["custom_label"], true);
        core.reply(&write["id"], json!({"version": 1})).await;
    });

    app.dialog_key(&press(Key::Enter));
    assert!(app.dialog.is_none());
    assert_eq!(app.pending_actions, 1);

    settle(&mut app).await;
    assert_eq!(app.pending_actions, 0);
    assert!(app.notice.is_none());
    server.await.unwrap();
}

#[tokio::test]
async fn custom_workspace_unchanged_enter_preserves_rename_submission() {
    let (mut app, ws_id, key) = custom_workspace_app("acme-shop");
    let mut rx = operations(&mut app);
    open_workspace_rename(&mut app, &ws_id, "acme-shop", true);

    let server = tokio::spawn(async move {
        let mut core = rx.recv().await.unwrap();
        core.read_hello().await;
        core.answer_hello(true, &["doc.get", "doc.set"], &[]).await;
        let read = core.read_request().await;
        assert_eq!(read["method"], "doc.get");
        core.reply(&read["id"], json!({"value": null, "version": 0}))
            .await;
        let write = core.read_request().await;
        assert_eq!(write["method"], "doc.set");
        let adoption = &write["params"]["value"]["adoptions"][&key];
        assert_eq!(adoption["name"], "acme-shop");
        assert_eq!(adoption["custom_label"], true);
        core.reply(&write["id"], json!({"version": 1})).await;
    });

    app.dialog_key(&press(Key::Enter));
    assert!(app.dialog.is_none());
    assert_eq!(app.pending_actions, 1);

    settle(&mut app).await;
    assert_eq!(app.pending_actions, 0);
    assert!(app.notice.is_none());
    server.await.unwrap();
}

#[tokio::test]
async fn empty_and_whitespace_submits_close_without_renaming_or_resetting() {
    for (custom, replacement) in [(false, ""), (false, "   "), (true, ""), (true, "   ")] {
        let (mut app, ws_id, _) = if custom {
            custom_workspace_app("acme-shop")
        } else {
            automatic_workspace_app("acme-shop")
        };
        let mut rx = operations(&mut app);
        open_workspace_rename(&mut app, &ws_id, "acme-shop", custom);

        clear_rename(&mut app);
        if !replacement.is_empty() {
            app.insert_dialog_text(replacement);
        }
        app.dialog_key(&press(Key::Enter));

        assert!(app.dialog.is_none());
        assert_eq!(app.pending_actions, 0);
        assert!(app.notice.is_none());
        tokio::task::yield_now().await;
        assert!(rx.try_recv().is_err());
        assert_eq!(app.projection.snapshot.workspaces[0].label, "acme-shop");
        assert_eq!(app.projection.snapshot.workspaces[0].custom_label, custom);
    }
}

#[tokio::test]
async fn rename_workspace_and_layout_edit_scope_to_endpoint_when_workspace_ids_collide() {
    let mut local_t = crate::sidebar::fixture::term("t1");
    local_t.pid = Some(1);
    local_t.cwd = "/local/work".into();
    local_t.labels.insert("herdr.space".into(), "work".into());
    local_t.labels.insert("herdr.tab".into(), "main".into());

    let mut remote_t = crate::sidebar::fixture::term("box/r1");
    remote_t.pid = Some(2);
    remote_t.cwd = "/remote/work".into();
    remote_t.labels.insert("herdr.space".into(), "work".into());
    remote_t.labels.insert("herdr.tab".into(), "main".into());

    let mut app = app_with_terms(vec![local_t, remote_t]);
    pending(&mut app);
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

    // Local is active, yet renaming the remote workspace from the sidebar menu
    // must scope both its adoption key and machine to `box` (never Local).
    app.rename_workspace_for(&ClientEndpointId::Remote("box".into()), &remote_ws);
    let dialog = app.dialog.as_ref().expect("remote workspace rename dialog");
    let Target::Workspace { key, proposal } = &dialog.target else {
        panic!("expected workspace rename target");
    };
    assert_eq!(
        proposal.machine.as_deref(),
        Some("box"),
        "remote rename must target remote machine"
    );
    let expected_remote_key = crate::project::layout_key(Some("box"), &remote_ws);
    assert_eq!(
        key, &expected_remote_key,
        "remote rename key must be machine-scoped"
    );
    assert_ne!(
        key,
        &crate::project::layout_key(None, &local_ws),
        "remote rename must never target Local's adoption key"
    );

    // Switching focus to `box/r1` makes `Remote("box")` the active endpoint:
    // `layout_edit_on` must scope its machine key to `box` instead of picking Local.
    app.dialog = None;
    app.focused = Some("box/r1".into());
    app.refresh_projection();
    let tab_id = app.projection.snapshot.focused_tab_id.clone().unwrap();
    let edit = app
        .layout_edit_on(
            &remote_ws,
            &tab_id,
            crate::operations::Change::Focus("box/r1".into()),
        )
        .expect("active remote layout edit");
    assert_eq!(edit.space, expected_remote_key);
    assert_eq!(edit.tab, crate::project::layout_key(Some("box"), &tab_id));
}
