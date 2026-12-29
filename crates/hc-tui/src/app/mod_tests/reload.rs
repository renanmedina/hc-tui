use super::*;
use crate::test_support::TestDir;

fn config(app: &mut App, text: &str) -> TestDir {
    let path = TestDir::new("hctui-reload");
    app.shell.local_config_path = path.join("config.toml");
    std::fs::write(&app.shell.local_config_path, text).unwrap();
    path
}
fn key(app: &mut App, ch: char, mods: hc_vt::Mods) {
    app.on_input(
        UiEvent::Key(input::TerminalKey::new(hc_vt::KeyInput {
            key: hc_vt::Key::Char(ch),
            mods,
            action: hc_vt::Action::Press,
        })),
        120,
    );
}
fn rendered(app: &mut App, width: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
    terminal
        .draw(|frame| draw::draw(app, frame, Instant::now()))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

#[tokio::test]
async fn reload_applies_binding_theme_geometry_without_writing_the_file() {
    let mut app = app();
    let text = "[keys]\nprefix='ctrl+a'\nhelp='prefix+shift+k'\n[theme]\nname='nord'\n[ui]\nsidebar_width=32\n";
    let _root = config(&mut app, text);
    app.on_action(crate::input::KeybindAction::ReloadConfig, 120);
    assert_eq!(app.shell.theme_name, "nord");
    assert_eq!(app.sidebar_width, 32);
    assert!(app.shell.startup_config_diagnostic.is_none());
    key(&mut app, 'a', hc_vt::Mods::CTRL);
    key(&mut app, 'K', hc_vt::Mods::SHIFT);
    assert!(app.help, "new prefix/binding must route immediately");
    assert_eq!(
        std::fs::read_to_string(&app.shell.local_config_path).unwrap(),
        text
    );
}

#[tokio::test]
async fn invalid_sections_keep_current_values_while_valid_siblings_reload() {
    let mut app = app();
    let _root = config(
        &mut app,
        "[keys]\nprefix='ctrl+a'\n[ui]\nsidebar_width='invalid'\n[theme]\nname='nord'\n",
    );
    let old_width = app.sidebar_width;
    app.on_action(crate::input::KeybindAction::ReloadConfig, 120);
    assert_eq!(app.sidebar_width, old_width);
    assert_eq!(app.shell.theme_name, "nord");
    key(&mut app, 'a', hc_vt::Mods::CTRL);
    key(&mut app, '?', hc_vt::Mods::NONE);
    assert!(app.help);
    assert!(app.shell.startup_config_diagnostic.is_some());
}

#[tokio::test]
async fn invalid_prefix_keeps_current_bindings_and_parse_failure_keeps_everything() {
    let mut app = app();
    let _root = config(
        &mut app,
        "[keys]\nprefix='invalid-key'\n[theme]\nname='nord'\n",
    );
    app.on_action(crate::input::KeybindAction::ReloadConfig, 120);
    assert_eq!(app.shell.theme_name, "nord");
    key(&mut app, 'b', hc_vt::Mods::CTRL);
    key(&mut app, '?', hc_vt::Mods::NONE);
    assert!(app.help);
    std::fs::write(&app.shell.local_config_path, "[invalid").unwrap();
    app.on_action(crate::input::KeybindAction::ReloadConfig, 120);
    assert_eq!(app.shell.theme_name, "nord");
    assert!(
        app.shell
            .startup_config_diagnostic
            .as_deref()
            .unwrap()
            .contains("keeping current config")
    );
}

#[tokio::test]
async fn reload_preserves_manual_sidebar_width_and_missing_file_restores_defaults() {
    let mut app = app();
    let _root = config(&mut app, "[theme]\nname='nord'\n[ui]\nsidebar_width=32\n");
    app.set_sidebar_width_from_column(29);
    app.on_action(crate::input::KeybindAction::ReloadConfig, 120);
    assert_eq!(app.sidebar_width, 30);
    assert_eq!(app.shell.sidebar_width, 32);
    std::fs::remove_file(&app.shell.local_config_path).unwrap();
    app.on_action(crate::input::KeybindAction::ReloadConfig, 120);
    assert_eq!(app.shell.theme_name, "catppuccin");
    assert_eq!(app.sidebar_width, 30);
}

fn images_on(app: &App) -> (bool, bool) {
    (
        app.shell.kitty_graphics,
        app.pane.kitty_graphics_enabled()
            && app
                .observers
                .values()
                .all(|observer| observer.kitty_graphics_enabled()),
    )
}

fn reload(app: &mut App) {
    app.on_action(crate::input::KeybindAction::ReloadConfig, 120);
}

/// What a positive startup probe leaves behind: pane advertising is the
/// setting AND that answer.
fn probe_positive(app: &mut App) {
    app.host_kitty_graphics = Some(true);
}

#[tokio::test]
async fn reload_turns_images_on_and_off_for_the_open_panes() {
    let mut app = app();
    probe_positive(&mut app);
    app.observers.insert("o1".into(), app.new_tiled_pane());
    let _root = config(&mut app, "[terminal]\nkitty_graphics = true\n");
    reload(&mut app);
    assert_eq!(images_on(&app), (true, true));
    assert!(app.observers["o1"].kitty_graphics_enabled());

    std::fs::write(
        &app.shell.local_config_path,
        "[terminal]\nkitty_graphics = false\n",
    )
    .unwrap();
    reload(&mut app);
    assert!(!app.shell.kitty_graphics);
    assert!(!app.pane.kitty_graphics_enabled());
    assert!(!app.observers["o1"].kitty_graphics_enabled());
}

#[tokio::test]
async fn turning_images_on_after_an_unsupported_probe_shows_the_notice_once() {
    let mut app = app();
    // The probe already resolved negative (DA without a graphics answer)
    // while the setting was off: nothing is shown then.
    app.host_kitty_graphics = Some(false);
    let _root = config(&mut app, "[terminal]\nkitty_graphics = true\n");
    reload(&mut app);
    let notice = app
        .notice
        .as_ref()
        .expect("turning the setting on must raise the notice");
    assert_eq!(notice.title, "Images unavailable");
    // …and pane advertising stays off: no support to draw with.
    assert!(!app.pane.kitty_graphics_enabled());
    app.notice = None;
    reload(&mut app);
    assert!(app.notice.is_none(), "the notice fires once per run");
}

#[tokio::test]
async fn only_panes_in_the_layout_tell_programs_images_work() {
    // Popups, floats and size leases never draw images, so the panes
    // `new_pane` builds must answer as a terminal without image support.
    let mut app = app();
    app.shell.kitty_graphics = true;
    assert!(!app.new_pane().kitty_graphics_enabled());
    // Even a tiled pane answers no image support while the probe is
    // unresolved or negative: emission and advertising are one gate.
    assert!(!app.new_tiled_pane().kitty_graphics_enabled());
    probe_positive(&mut app);
    assert!(app.new_tiled_pane().kitty_graphics_enabled());
}

#[tokio::test]
async fn an_invalid_terminal_section_keeps_the_running_image_setting() {
    let mut app = app();
    probe_positive(&mut app);
    let _root = config(&mut app, "[terminal]\nkitty_graphics = true\n");
    reload(&mut app);
    std::fs::write(
        &app.shell.local_config_path,
        "[terminal]\nkitty_graphics = 'sometimes'\n",
    )
    .unwrap();
    reload(&mut app);
    assert_eq!(images_on(&app), (true, true));
    assert!(app.shell.startup_config_diagnostic.is_some());
}

#[tokio::test]
async fn an_invalid_experimental_section_keeps_the_running_image_setting() {
    let mut app = app();
    probe_positive(&mut app);
    let _root = config(&mut app, "[experimental]\nkitty_graphics = true\n");
    reload(&mut app);
    assert_eq!(images_on(&app), (true, true));
    std::fs::write(
        &app.shell.local_config_path,
        "[experimental]\nkitty_graphics = 'sometimes'\n",
    )
    .unwrap();
    reload(&mut app);
    assert_eq!(images_on(&app), (true, true));
}

#[tokio::test]
async fn an_invalid_ui_section_does_not_discard_a_valid_terminal_change() {
    let mut app = app();
    probe_positive(&mut app);
    let _root = config(
        &mut app,
        "[ui]\nsidebar_width = 'wide'\n[terminal]\nkitty_graphics = true\n",
    );
    reload(&mut app);
    assert_eq!(images_on(&app), (true, true));
}

#[tokio::test]
async fn an_invalid_ui_section_does_not_discard_a_valid_experimental_change() {
    let mut app = app();
    let _root = config(
        &mut app,
        "[ui]\nsidebar_width = 'wide'\n[experimental]\nregister_herdr_app_terminals = true\n",
    );
    reload(&mut app);
    assert!(app.shell.register_herdr_app_terminals);
}

#[tokio::test]
async fn settings_binding_and_mobile_menu_open_the_settings_overlay() {
    let mut app = app();
    key(&mut app, 'b', hc_vt::Mods::CTRL);
    key(&mut app, 's', hc_vt::Mods::NONE);
    assert!(app.settings.is_some());
    assert!(rendered(&mut app, 120).contains("settings"));
    app.cancel_settings_overlay();
    assert!(app.settings.is_none());
    app.on_mobile_target(&crate::chrome::render::ClientMobileTarget::Menu(0));
    assert!(app.settings.is_some());
    assert!(rendered(&mut app, 40).contains("settings"));
}

#[tokio::test]
async fn reload_preserves_manually_selected_agent_order() {
    let mut app = app();
    let _root = config(
        &mut app,
        "[ui]\nagent_panel_sort='priority'\n[theme]\nname='nord'\n",
    );
    app.flip_agent_sort();
    assert_eq!(
        app.shell.agent_panel_sort,
        crate::config::AgentPanelSortConfig::Spaces
    );
    app.on_action(crate::input::KeybindAction::ReloadConfig, 120);
    assert_eq!(
        app.shell.agent_panel_sort,
        crate::config::AgentPanelSortConfig::Spaces
    );
    assert_eq!(app.shell.theme_name, "nord");
}

#[tokio::test]
async fn reload_keeps_plain_drag_selection_while_applying_ui_changes() {
    let mut app = app();
    let _root = config(&mut app, "[ui]\ncopy_on_select = false\n");
    app.shell.select_reporting_panes = true;
    app.select_reporting_panes_manual = true;
    app.on_action(crate::input::KeybindAction::ReloadConfig, 120);
    assert!(!app.shell.copy_on_select);
    assert!(app.shell.select_reporting_panes);
}

#[tokio::test]
async fn reload_toggles_show_terminal_id() {
    let mut app = app();
    assert!(!app.shell.show_terminal_id);
    let _root = config(&mut app, "[ui]\nshow_terminal_id = true\n");
    reload(&mut app);
    assert!(app.shell.show_terminal_id);
    assert!(app.shell.startup_config_diagnostic.is_none());

    std::fs::write(
        &app.shell.local_config_path,
        "[ui]\nshow_terminal_id = false\n",
    )
    .unwrap();
    reload(&mut app);
    assert!(!app.shell.show_terminal_id);
    assert!(app.shell.startup_config_diagnostic.is_none());
}

#[tokio::test]
async fn invalid_ui_preserves_valid_worktrees_advanced_and_remote_image_paste_key() {
    let mut app = app();
    let old_width = app.sidebar_width;
    let _root = config(
        &mut app,
        "\
[ui]
sidebar_width = 'not-a-number'
[worktrees]
directory = '/tmp/custom-worktrees'
[advanced]
attach_history_lines = 1234
scrollback_limit_bytes = 2000000
[keys]
remote_image_paste = 'ctrl+shift+v'
",
    );
    reload(&mut app);
    assert_eq!(app.sidebar_width, old_width);
    assert_eq!(app.shell.worktree_directory, "/tmp/custom-worktrees");
    assert_eq!(app.shell.attach_history_lines, 1234);
    assert_eq!(app.shell.scrollback_limit_bytes, 2_000_000);
    assert!(
        app.shell.remote_image_paste_key.is_some(),
        "valid [keys].remote_image_paste must reload even when [ui] is invalid"
    );
    assert!(app.shell.startup_config_diagnostic.is_some());
}

#[tokio::test]
async fn invalid_worktrees_and_advanced_keep_previous_values_while_siblings_reload() {
    let mut app = app();
    let _root = config(
        &mut app,
        "\
[worktrees]
directory = '/tmp/kept-worktrees'
[advanced]
attach_history_lines = 2345
scrollback_limit_bytes = 3000000
",
    );
    reload(&mut app);
    assert_eq!(app.shell.worktree_directory, "/tmp/kept-worktrees");
    assert_eq!(app.shell.attach_history_lines, 2345);
    assert_eq!(app.shell.scrollback_limit_bytes, 3_000_000);

    std::fs::write(
        &app.shell.local_config_path,
        "\
[worktrees]
directory = 123
[advanced]
attach_history_lines = 'invalid'
[theme]
name = 'nord'
",
    )
    .unwrap();
    reload(&mut app);
    assert_eq!(app.shell.worktree_directory, "/tmp/kept-worktrees");
    assert_eq!(app.shell.attach_history_lines, 2345);
    assert_eq!(app.shell.scrollback_limit_bytes, 3_000_000);
    assert_eq!(app.shell.theme_name, "nord");
    assert!(app.shell.startup_config_diagnostic.is_some());
}

#[tokio::test]
async fn live_reload_runs_startup_validation_diagnostics_without_herdr_cli_hint() {
    let mut app = app();
    let _root = config(
        &mut app,
        "\
[keys]
remote_image_paste = 'not-a-valid-combo'
[ui]
file_link_action = 'external'
window_title = '{unknown_placeholder}'
",
    );
    let loaded = crate::config::load_live(&app.shell.local_config_path).unwrap();
    assert!(
        loaded
            .diagnostics
            .iter()
            .any(|d| d.contains("remote_image_paste")),
        "missing remote_image_paste diagnostic: {:?}",
        loaded.diagnostics
    );
    assert!(
        loaded
            .diagnostics
            .iter()
            .any(|d| d.contains("file_link_opener")),
        "missing file_link_opener diagnostic: {:?}",
        loaded.diagnostics
    );
    assert!(
        loaded
            .diagnostics
            .iter()
            .any(|d| d.contains("window_title") || d.contains("unknown_placeholder")),
        "missing window_title diagnostic: {:?}",
        loaded.diagnostics
    );
    let summary = crate::config::config_diagnostic_summary(&loaded.diagnostics).unwrap();
    assert!(
        !summary.contains("herdr config check"),
        "diagnostic banner must not point to nonexistent herdr CLI command: {summary:?}"
    );
    assert!(summary.contains("has warnings"), "{summary:?}");
}

#[tokio::test]
async fn reload_propagates_advanced_scrollback_budgets_without_rebuilding_live_vt() {
    let mut app = app();
    let mut vt = hc_vt::Vt::new(40, 10, 1024);
    vt.feed(b"live-vt-preserved");
    app.pane.install_vt(vt);
    app.observers.insert("o1".into(), app.new_tiled_pane());
    app.size_leases.insert("l1".into(), app.new_pane());

    let _root = config(
        &mut app,
        "[advanced]\nattach_history_lines = 4096\nscrollback_limit_bytes = 2097152\n",
    );
    reload(&mut app);

    assert_eq!(app.pane.budgets(), (4096, 2_097_152));
    assert_eq!(app.observers["o1"].budgets(), (4096, 2_097_152));
    assert_eq!(app.size_leases["l1"].budgets(), (4096, 2_097_152));

    let frame = app.pane.vt().expect("live VT kept").frame(0).unwrap();
    let text: String = frame
        .rows
        .iter()
        .flat_map(|r| r.cells.iter().map(|c| c.text.as_str()))
        .collect();
    assert!(
        text.contains("live-vt-preserved"),
        "reloading scrollback budgets must not rebuild an existing live VT: {text:?}"
    );
}
