// Derived from herdr src/client/shell/mouse.rs (Apache-2.0).
use super::*;

enum PressTarget {
    MobileSwitch,
    SidebarToggle,
    SidebarSearch,
    SidebarDivider,
    SidebarSectionDivider,
    WorkspaceScrollbar {
        rect: Rect,
        metrics: Option<scroll::ScrollMetrics>,
    },
    WorkspaceChild {
        endpoint_id: crate::chrome::snapshot::ClientEndpointId,
        child: crate::chrome::sidebar_tab_rows::WorkspaceChild,
    },
    AgentScrollbar {
        rect: Rect,
        metrics: Option<scroll::ScrollMetrics>,
    },
    AgentSortToggle,
    Machine {
        endpoint_id: crate::chrome::snapshot::ClientEndpointId,
        status_badge: bool,
        collapse_toggle: bool,
    },
    TabScrollLeft,
    TabScrollRight,
    NewTab,
    UpdateToast,
    UpdateBadge,
    GlobalLauncher,
    NewWorkspace,
    GroupToggle {
        endpoint_id: crate::chrome::snapshot::ClientEndpointId,
        key: String,
    },
    Workspace {
        endpoint_id: crate::chrome::snapshot::ClientEndpointId,
        workspace_id: String,
    },
    Tab {
        tab_id: String,
    },
    AgentSpaceHeader {
        endpoint_id: crate::chrome::snapshot::ClientEndpointId,
        workspace_id: String,
    },
    AgentHelpers {
        endpoint_id: crate::chrome::snapshot::ClientEndpointId,
        parent_pane_id: String,
    },
    AgentPinnedHeader,
    AgentIdleHeader,
    Agent {
        pane_id: String,
    },
    Pane(crate::chrome::render::PaneHit),
}

impl App {
    /// Resolves the first matching left-press hit in reference order while
    /// borrowing `&self.hit_map` instead of cloning the whole hit map.
    fn resolve_press_target(&self, point: (u16, u16)) -> Option<PressTarget> {
        let hits = &self.hit_map;
        if self.mobile() && contains(hits.mobile_switch, point) {
            return Some(PressTarget::MobileSwitch);
        }
        if contains(hits.sidebar_toggle, point) {
            return Some(PressTarget::SidebarToggle);
        }
        if hits
            .extra
            .sidebar_search
            .is_some_and(|rect| contains(rect, point))
        {
            return Some(PressTarget::SidebarSearch);
        }
        if contains(hits.sidebar_divider, point) {
            return Some(PressTarget::SidebarDivider);
        }
        if contains(hits.sidebar_section_divider, point) {
            return Some(PressTarget::SidebarSectionDivider);
        }
        if contains(hits.workspace_scrollbar, point) {
            return Some(PressTarget::WorkspaceScrollbar {
                rect: hits.workspace_scrollbar,
                metrics: hits.workspace_scroll_metrics,
            });
        }
        if let Some((_, endpoint_id, child)) = hits
            .extra
            .workspace_children
            .iter()
            .find(|(rect, _, _)| contains(*rect, point))
        {
            return Some(PressTarget::WorkspaceChild {
                endpoint_id: endpoint_id.clone(),
                child: child.clone(),
            });
        }
        if contains(hits.agent_scrollbar, point) {
            return Some(PressTarget::AgentScrollbar {
                rect: hits.agent_scrollbar,
                metrics: hits.agent_scroll_metrics,
            });
        }
        if contains(hits.agent_sort_toggle, point) {
            return Some(PressTarget::AgentSortToggle);
        }
        if let Some(hit) = hits.machines.iter().find(|h| contains(h.rect, point)) {
            return Some(PressTarget::Machine {
                endpoint_id: hit.endpoint_id.clone(),
                status_badge: contains(hit.status_badge, point),
                collapse_toggle: contains(hit.collapse_toggle, point),
            });
        }
        if contains(hits.tab_scroll_left, point) {
            return Some(PressTarget::TabScrollLeft);
        }
        if contains(hits.tab_scroll_right, point) {
            return Some(PressTarget::TabScrollRight);
        }
        if contains(hits.new_tab, point) {
            return Some(PressTarget::NewTab);
        }
        if self.update_toast_hit.width > 0 && contains(self.update_toast_hit, point) {
            return Some(PressTarget::UpdateToast);
        }
        if (self.update_ready_version().is_some() || self.restart_ready.is_some())
            && contains(hits.update_badge, point)
        {
            return Some(PressTarget::UpdateBadge);
        }
        if contains(hits.global_launcher, point) {
            return Some(PressTarget::GlobalLauncher);
        }
        if contains(hits.new_workspace, point) {
            return Some(PressTarget::NewWorkspace);
        }
        if let Some((endpoint_id, key)) = hits.workspaces.iter().find_map(|hit| {
            let (rect, key) = hit.group_toggle.as_ref()?;
            contains(*rect, point).then(|| (hit.endpoint_id.clone(), key.clone()))
        }) {
            return Some(PressTarget::GroupToggle { endpoint_id, key });
        }
        if let Some(hit) = hits.workspaces.iter().find(|h| contains(h.rect, point)) {
            return Some(PressTarget::Workspace {
                endpoint_id: hit.endpoint_id.clone(),
                workspace_id: hit.workspace_id.clone(),
            });
        }
        if let Some((_, tab_id)) = hits.tabs.iter().find(|(rect, _)| contains(*rect, point))
            && self.shell.mouse_capture
        {
            return Some(PressTarget::Tab {
                tab_id: tab_id.clone(),
            });
        }
        if let Some((_, workspace_id)) = hits
            .extra
            .agent_space_headers
            .iter()
            .find(|(rect, _)| contains(*rect, point))
        {
            return Some(PressTarget::AgentSpaceHeader {
                endpoint_id: crate::chrome::snapshot::ClientEndpointId::Local,
                workspace_id: workspace_id.clone(),
            });
        }
        if let Some((_, endpoint_id, workspace_id)) = hits
            .extra
            .endpoint_agent_space_headers
            .iter()
            .find(|(rect, _, _)| contains(*rect, point))
        {
            return Some(PressTarget::AgentSpaceHeader {
                endpoint_id: endpoint_id.clone(),
                workspace_id: workspace_id.clone(),
            });
        }
        if let Some((_, endpoint_id, parent_pane_id)) = hits
            .extra
            .agent_helper_toggles
            .iter()
            .find(|(rect, _, _)| contains(*rect, point))
        {
            return Some(PressTarget::AgentHelpers {
                endpoint_id: endpoint_id.clone(),
                parent_pane_id: parent_pane_id.clone(),
            });
        }
        if let Some((_, endpoint_id, parent_pane_id)) = hits
            .extra
            .agent_helper_summaries
            .iter()
            .find(|(rect, _, _)| contains(*rect, point))
        {
            return Some(PressTarget::AgentHelpers {
                endpoint_id: endpoint_id.clone(),
                parent_pane_id: parent_pane_id.clone(),
            });
        }
        if let Some(rect) = hits.extra.agent_pinned_header
            && contains(rect, point)
        {
            return Some(PressTarget::AgentPinnedHeader);
        }
        if let Some(rect) = hits.extra.agent_idle_header
            && contains(rect, point)
        {
            return Some(PressTarget::AgentIdleHeader);
        }
        if let Some((_, _endpoint_id, pane_id)) = hits
            .endpoint_agents
            .iter()
            .find(|(rect, _, _)| contains(*rect, point))
        {
            return Some(PressTarget::Agent {
                pane_id: pane_id.clone(),
            });
        }
        if let Some((_, pane_id)) = hits.agents.iter().find(|(rect, _)| contains(*rect, point)) {
            return Some(PressTarget::Agent {
                pane_id: pane_id.clone(),
            });
        }
        hits.panes
            .iter()
            .find(|h| contains(h.rect, point))
            .cloned()
            .map(PressTarget::Pane)
    }

    /// `LeftDown` in the reference's hit order. `previous_pane_click`
    /// carries the double-click candidate the prologue took.
    pub(in crate::app) fn mouse_press(
        &mut self,
        mouse: &MouseInput,
        previous_pane_click: Option<crate::app::pane_selection::PaneClick>,
    ) {
        let point = (mouse.col, mouse.row);
        let Some(target) = self.resolve_press_target(point) else {
            return;
        };
        match target {
            PressTarget::MobileSwitch => self.enter_workspace_picker(),
            PressTarget::SidebarToggle => {
                self.shell_state.sidebar_collapsed = !self.shell_state.sidebar_collapsed;
                self.sidebar_collapsed_manual = true;
                self.sizing.authorize_local_geometry();
                self.persist_chrome_preferences();
            }
            PressTarget::SidebarSearch => self.open_navigator_overlay(),
            PressTarget::SidebarDivider => {
                let now = Instant::now();
                let double = self
                    .last_divider_click
                    .is_some_and(|t| now.duration_since(t) <= DOUBLE_CLICK);
                self.last_divider_click = Some(now);
                if double {
                    self.sidebar_width = self.shell.sidebar_width;
                    self.sidebar_width_manual = false;
                    self.sizing.authorize_local_geometry();
                    self.persist_chrome_preferences();
                } else {
                    self.chrome_drag = Some(ChromeDrag::SidebarWidth);
                    self.set_sidebar_width_from_column(point.0);
                }
            }
            PressTarget::SidebarSectionDivider => {
                self.chrome_drag = Some(ChromeDrag::SidebarSection);
                self.set_sidebar_section_from_row(point.1);
            }
            PressTarget::WorkspaceScrollbar { rect, metrics } => {
                if let Some(metrics) = metrics {
                    match scroll::scrollbar_thumb_grab_offset(metrics, rect, point.1) {
                        Some(grab) => {
                            self.chrome_drag = Some(ChromeDrag::WorkspaceScrollbar {
                                grab_row_offset: grab,
                            });
                        }
                        None => {
                            let offset = scroll::scrollbar_offset_from_row(metrics, rect, point.1);
                            let next = metrics.max_offset_from_bottom.saturating_sub(offset);
                            self.shell_state.workspace_scroll = next;
                        }
                    }
                }
            }
            PressTarget::WorkspaceChild { endpoint_id, child } => {
                self.activate_workspace_child(&endpoint_id, &child);
            }
            PressTarget::AgentScrollbar { rect, metrics } => {
                if let Some(metrics) = metrics {
                    match scroll::scrollbar_thumb_grab_offset(metrics, rect, point.1) {
                        Some(grab) => {
                            self.chrome_drag = Some(ChromeDrag::AgentScrollbar {
                                grab_row_offset: grab,
                            });
                        }
                        None => {
                            let offset = scroll::scrollbar_offset_from_row(metrics, rect, point.1);
                            let next = metrics.max_offset_from_bottom.saturating_sub(offset);
                            self.shell_state.agent_scroll = next;
                        }
                    }
                }
            }
            PressTarget::AgentSortToggle => {
                self.flip_agent_sort();
                self.shell_state.agent_scroll = 0;
            }
            PressTarget::Machine {
                endpoint_id,
                status_badge,
                collapse_toggle,
            } => {
                if status_badge && self.show_machine_diagnostic_notice(&endpoint_id) {
                    return;
                }
                if collapse_toggle
                    || status_badge
                    || endpoint_id == self.projection.active_endpoint_id
                {
                    if !self.shell_state.collapsed_endpoints.remove(&endpoint_id) {
                        self.shell_state.collapsed_endpoints.insert(endpoint_id);
                    }
                    self.persist_chrome_preferences();
                }
            }
            PressTarget::TabScrollLeft => {
                self.shell_state.tab_scroll = self.shell_state.tab_scroll.saturating_sub(1);
            }
            PressTarget::TabScrollRight => {
                self.shell_state.tab_scroll = self.shell_state.tab_scroll.saturating_add(1);
            }
            PressTarget::NewTab => self.new_tab(),
            PressTarget::UpdateToast => {
                self.notice = None;
                self.open_update();
            }
            PressTarget::UpdateBadge => self.open_update(),
            PressTarget::GlobalLauncher => self.toggle_global_menu(),
            PressTarget::NewWorkspace => self.new_workspace(),
            PressTarget::GroupToggle { endpoint_id, key } => {
                self.toggle_collapsed_group(&endpoint_id, key);
            }
            PressTarget::Workspace {
                endpoint_id,
                workspace_id,
            } => {
                self.workspace_press = Some(WorkspacePress {
                    endpoint_id,
                    workspace_id,
                    start_column: point.0,
                    start_row: point.1,
                });
            }
            PressTarget::Tab { tab_id } => {
                self.tab_press = Some(TabPress {
                    tab_id,
                    start_column: point.0,
                    start_row: point.1,
                });
            }
            PressTarget::AgentSpaceHeader {
                endpoint_id,
                workspace_id,
            } => {
                self.toggle_collapsed_agent_space(&endpoint_id, workspace_id);
            }
            PressTarget::AgentHelpers {
                endpoint_id,
                parent_pane_id,
            } => {
                self.toggle_expanded_agent_helpers(&endpoint_id, parent_pane_id);
            }
            PressTarget::AgentPinnedHeader => self.toggle_pinned_agent_group(),
            PressTarget::AgentIdleHeader => self.toggle_idle_agent_group(),
            PressTarget::Agent { pane_id } => self.activate_agent(&pane_id),
            PressTarget::Pane(hit) => {
                if let (Some(track), Some(metrics)) = (hit.scrollbar_rect, hit.scroll)
                    && contains(track, point)
                {
                    let grab = scroll::scrollbar_thumb_grab_offset(metrics, track, point.1);
                    self.chrome_drag = Some(ChromeDrag::PaneScrollbar {
                        pane_id: hit.pane_id.clone(),
                        grab_row_offset: grab,
                    });
                    if grab.is_none() {
                        let offset = scroll::scrollbar_offset_from_row(metrics, track, point.1);
                        self.pane_scroll_to_offset(&hit.pane_id, offset);
                    }
                    return;
                }
                if contains(hit.inner_rect, point) {
                    self.press_pane_selection(&hit, mouse, previous_pane_click);
                }
                self.focus_pane(hit.pane_id);
            }
        }
    }
}
