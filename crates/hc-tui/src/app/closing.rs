// Derived from herdr src/client/shell/overlay_input.rs and workspace.rs (Apache-2.0).
use super::dialogs::{Body, Target};
use super::*;
use crate::{chrome::dialogs::Confirm, operations::Action};
impl App {
    /// Build the shared `Action::Close`: identity + incarnation fences, a
    /// foreign-membership check per pane, and a deterministic fallback focus.
    /// `endpoint_id` scopes lookup to a single endpoint snapshot so identical
    /// workspace ids on different machines never collide.
    /// `tab` scopes to one tab of the workspace; `None` is the whole space.
    pub(super) fn close_action(
        &self,
        endpoint_id: &ClientEndpointId,
        workspace_id: &str,
        tab: Option<&str>,
        ids: Vec<String>,
    ) -> Option<Action> {
        if ids.is_empty() {
            return None;
        }
        let snapshot = self.endpoint_snapshot(endpoint_id)?;
        let machine = match endpoint_id {
            ClientEndpointId::Local => None,
            ClientEndpointId::Remote(name) => Some(name.clone()),
        };
        let terminals: Vec<(String, u64)> = ids
            .iter()
            .filter_map(|id| {
                self.view
                    .inventory
                    .get(id)
                    .map(|t| (id.clone(), t.created_ms))
            })
            .collect();
        if terminals.is_empty() {
            return None;
        }
        let is_active_endpoint = *endpoint_id == self.projection.active_endpoint_id;
        let fallback = if is_active_endpoint {
            self.projection
                .layouts
                .iter()
                .map(|(id, t)| {
                    (
                        crate::project::layout_key(machine.as_deref(), id),
                        t.clone(),
                    )
                })
                .collect()
        } else {
            // Other endpoints do not publish roots here; hide() still prunes.
            Default::default()
        };
        let memberships = snapshot
            .panes
            .iter()
            .filter(|p| ids.contains(&p.pane_id))
            .map(|p| {
                (
                    p.pane_id.clone(),
                    (p.workspace_id.clone(), p.tab_id.clone()),
                )
            })
            .collect();
        let survivors = snapshot
            .panes
            .iter()
            .filter(|p| p.workspace_id == workspace_id)
            .filter(|p| tab.is_none_or(|t| p.tab_id == t))
            .filter(|p| !ids.contains(&p.pane_id))
            .map(|p| p.pane_id.clone())
            .collect::<Vec<_>>();
        let next = if !survivors.is_empty() {
            self.previous_pane
                .clone()
                .filter(|id| survivors.contains(id))
                .or_else(|| survivors.first().cloned())
        } else if let Some(tab) = tab {
            let tabs = snapshot
                .tabs
                .iter()
                .filter(|t| t.workspace_id == workspace_id)
                .collect::<Vec<_>>();
            let at = tabs.iter().position(|t| t.tab_id == tab).unwrap_or(0);
            let remaining = tabs.iter().filter(|t| t.tab_id != tab).collect::<Vec<_>>();
            remaining
                .get(at.saturating_sub(1).min(remaining.len().saturating_sub(1)))
                .and_then(|t| {
                    is_active_endpoint
                        .then(|| {
                            self.projection
                                .layouts
                                .get(&t.tab_id)
                                .and_then(|layout| layout.focused.clone())
                        })
                        .flatten()
                        .or_else(|| {
                            snapshot
                                .panes
                                .iter()
                                .find(|p| p.tab_id == t.tab_id)
                                .map(|p| p.pane_id.clone())
                        })
                })
                .or_else(|| {
                    snapshot
                        .panes
                        .iter()
                        .find(|p| !ids.contains(&p.pane_id))
                        .map(|p| p.pane_id.clone())
                })
        } else {
            snapshot
                .panes
                .iter()
                .find(|p| !ids.contains(&p.pane_id))
                .map(|p| p.pane_id.clone())
        };
        Some(Action::Close {
            terminals,
            memberships,
            fallback,
            next,
        })
    }

    fn close_confirm(
        &mut self,
        action: Action,
        endpoint_id: &ClientEndpointId,
        workspace_id: &str,
    ) {
        let Some(snapshot) = self.endpoint_snapshot(endpoint_id) else {
            return;
        };
        let Some(space) = snapshot
            .workspaces
            .iter()
            .find(|s| s.workspace_id == workspace_id)
        else {
            return;
        };
        let count = snapshot
            .panes
            .iter()
            .filter(|p| p.workspace_id == workspace_id)
            .count();
        let detail = format!(
            "{} — {} {}",
            space.label,
            count,
            if count == 1 { "pane" } else { "panes" }
        );
        self.open_dialog(
            Target::Close(action),
            Body::Confirm(Confirm {
                title: "Close workspace?".into(),
                detail,
            }),
        );
    }

    /// Close the focused pane, or its whole tab — the `close_pane`/`close_tab`
    /// bindings and their context-menu equivalents on the focused target.
    pub(super) fn close_layout(&mut self, whole_tab: bool) {
        let endpoint_id = self.projection.active_endpoint_id.clone();
        let (workspace, all_count, last_tab, action) = {
            let snapshot = &self.projection.snapshot;
            let Some(tab) = snapshot.focused_tab_id.clone() else {
                return;
            };
            let Some(workspace) = snapshot.focused_workspace_id.clone() else {
                return;
            };
            let all = snapshot
                .panes
                .iter()
                .filter(|p| p.tab_id == tab)
                .collect::<Vec<_>>();
            let ids = all
                .iter()
                .filter(|p| whole_tab || Some(&p.pane_id) == self.focused.as_ref())
                .map(|p| p.pane_id.clone())
                .collect::<Vec<_>>();
            let last_tab = !snapshot
                .tabs
                .iter()
                .any(|t| t.workspace_id == workspace && t.tab_id != tab);
            let Some(action) = self.close_action(&endpoint_id, &workspace, Some(&tab), ids) else {
                return;
            };
            (workspace, all.len(), last_tab, action)
        };
        if self.shell.confirm_close && last_tab && (whole_tab || all_count == 1) {
            self.close_confirm(action, &endpoint_id, &workspace);
        } else {
            self.submit_action(action);
        }
    }

    /// A context-menu close may target a tab or pane that is not focused;
    /// the reference `request_tab_close`/`request_pane_close` take the id.
    pub(super) fn close_tab_for(&mut self, workspace_id: &str, tab_id: &str) {
        let endpoint_id = self.projection.active_endpoint_id.clone();
        let (ids, last_tab) = {
            let snapshot = &self.projection.snapshot;
            let ids = snapshot
                .panes
                .iter()
                .filter(|p| p.workspace_id == workspace_id && p.tab_id == tab_id)
                .map(|p| p.pane_id.clone())
                .collect::<Vec<_>>();
            let last_tab = !snapshot
                .tabs
                .iter()
                .any(|t| t.workspace_id == workspace_id && t.tab_id != tab_id);
            (ids, last_tab)
        };
        let Some(action) = self.close_action(&endpoint_id, workspace_id, Some(tab_id), ids) else {
            return;
        };
        if self.shell.confirm_close && last_tab {
            self.close_confirm(action, &endpoint_id, workspace_id);
        } else {
            self.submit_action(action);
        }
    }

    pub(super) fn close_pane_for(&mut self, workspace_id: &str, tab_id: &str, pane_id: &str) {
        let endpoint_id = self.projection.active_endpoint_id.clone();
        let (panes, last_tab) = {
            let snapshot = &self.projection.snapshot;
            let panes = snapshot
                .panes
                .iter()
                .filter(|p| p.workspace_id == workspace_id && p.tab_id == tab_id)
                .count();
            let last_tab = !snapshot
                .tabs
                .iter()
                .any(|t| t.workspace_id == workspace_id && t.tab_id != tab_id);
            (panes, last_tab)
        };
        let Some(action) = self.close_action(
            &endpoint_id,
            workspace_id,
            Some(tab_id),
            vec![pane_id.to_owned()],
        ) else {
            return;
        };
        if self.shell.confirm_close && last_tab && panes == 1 {
            self.close_confirm(action, &endpoint_id, workspace_id);
        } else {
            self.submit_action(action);
        }
    }

    /// `request_workspace_close`: kill every pane of the workspace on
    /// `endpoint_id`, with the same confirmation.
    pub(super) fn close_workspace(&mut self, endpoint_id: &ClientEndpointId, workspace_id: &str) {
        let ids = self
            .endpoint_snapshot(endpoint_id)
            .map(|s| &s.panes)
            .into_iter()
            .flatten()
            .filter(|p| p.workspace_id == workspace_id)
            .map(|p| p.pane_id.clone())
            .collect::<Vec<_>>();
        let Some(action) = self.close_action(endpoint_id, workspace_id, None, ids) else {
            return;
        };
        if self.shell.confirm_close {
            self.close_confirm(action, endpoint_id, workspace_id);
        } else {
            self.submit_action(action);
        }
    }

    pub(super) fn close_membership_valid(&self, action: &Action) -> bool {
        let Action::Close {
            terminals,
            memberships,
            ..
        } = action
        else {
            return false;
        };
        !terminals.is_empty()
            && terminals.iter().all(|(id, created_ms)| {
                self.view
                    .inventory
                    .get(id)
                    .is_some_and(|t| t.created_ms == *created_ms)
            })
            && terminals.iter().all(|(id, _)| {
                let Some((space, tab)) = memberships.get(id) else {
                    return false;
                };
                let endpoint_id = match id.split_once('/') {
                    Some((machine, _)) => ClientEndpointId::Remote(machine.to_owned()),
                    None => ClientEndpointId::Local,
                };
                self.endpoint_snapshot(&endpoint_id).is_some_and(|s| {
                    s.panes
                        .iter()
                        .any(|p| &p.pane_id == id && &p.workspace_id == space && &p.tab_id == tab)
                })
            })
    }
}
