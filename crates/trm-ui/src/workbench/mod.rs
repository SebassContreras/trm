//! Workbench shell built on `gpui-component` `DockArea` + `DockSkin`.

pub mod agents_panel;
pub mod cards;
pub mod catalogue;
pub mod centre;
pub mod cron_panel;
pub mod daemons_panel;
pub mod files_panel;
pub mod git_panel;
pub mod git_strip;
pub mod layout_math;
pub mod layout_persistence;
pub mod processes_panel_view;
pub mod projects_panel;
pub mod settings_panel;

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

use gpui_kit::{
    App, AppContext as _, Div, Entity, Focusable as _, Subscription, Window,
    component::dock::{
        BasePanelView, DockArea, DockLayout, DockPlacement, DockSkin, panel_handle, register_panel,
    },
    div,
    prelude::{InteractiveElement as _, ParentElement as _, Styled as _},
    px, rgb,
};

use self::{
    agents_panel::AgentsPanel,
    catalogue::{
        AGENTS_PANEL_NAME, CENTRE_PANEL_NAME, CRON_GLOBAL_PANEL_NAME, CRON_PROJECT_PANEL_NAME,
        DAEMONS_PANEL_NAME, DefaultDock, FILES_PANEL_NAME, GIT_PANEL_NAME, PANEL_CATALOGUE,
        PROCESSES_PANEL_NAME, PROJECTS_PANEL_NAME, SETTINGS_PANEL_NAME, default_dock_panels,
        validate_catalogue,
    },
    centre::CentrePanel,
    cron_panel::{CronFormRequest, CronPanel, CronScope},
    daemons_panel::DaemonsPanel,
    files_panel::FilesPanel,
    git_panel::GitPanel,
    layout_math::{DEFAULT_LEFT_DOCK_WIDTH, clamp_dock_extent},
    layout_persistence::{WORKBENCH_LAYOUT_VERSION, parse_side_docks, serialize_side_docks},
    processes_panel_view::ProcessesPanel,
    projects_panel::ProjectsPanel,
    settings_panel::{SettingsAction, SettingsPanel},
};
use crate::{
    BAR_COLOR, BORDER_COLOR, DIVIDER_COLOR, TEXT_COLOR, TEXT_PRIMARY, client::Handle,
    daemons::DaemonManager, keymap::Keymap,
};

pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub(crate) fn small_button(label: &'static str) -> Div {
    div()
        .flex_none()
        .px(px(8.0))
        .h(px(20.0))
        .rounded(px(3.0))
        .border_1()
        .border_color(rgb(BORDER_COLOR))
        .flex()
        .items_center()
        .text_size(px(11.0))
        .text_color(rgb(TEXT_COLOR))
        .bg(rgb(BAR_COLOR))
        .hover(|d| d.bg(rgb(DIVIDER_COLOR)).text_color(rgb(TEXT_PRIMARY)))
        .cursor_pointer()
        .child(label)
}

pub struct Workbench {
    pub dock_area: Entity<DockArea>,
    pub _dock_skin: Rc<DockSkin>,
    pub centre: Entity<CentrePanel>,
    pub projects: Entity<ProjectsPanel>,
    pub agents: Entity<AgentsPanel>,
    pub files: Entity<FilesPanel>,
    pub git: Entity<GitPanel>,
    pub cron_project: Entity<CronPanel>,
    pub cron_global: Entity<CronPanel>,
    pub processes: Entity<ProcessesPanel>,
    pub daemons: Entity<DaemonsPanel>,
    pub settings: Entity<SettingsPanel>,
    pub cron_form_request: Rc<Cell<Option<CronFormRequest>>>,
    pub settings_action: Rc<Cell<Option<SettingsAction>>>,
    pub last_saved_layout_json: Rc<RefCell<Option<String>>>,
    subscriptions: Vec<Subscription>,
}

impl Workbench {
    pub fn push_subscription(&mut self, sub: Subscription) {
        self.subscriptions.push(sub);
    }

    /// Points every panel in the workbench at `handle` when switching active daemons.
    pub fn set_handle(&mut self, handle: Handle, cx: &mut App) {
        self.centre.update(cx, |p, cx| {
            p.set_handle(handle.clone());
            cx.notify();
        });
        self.projects.update(cx, |p, cx| {
            p.set_handle(handle.clone());
            cx.notify();
        });
        self.agents.update(cx, |p, cx| {
            p.set_handle(handle.clone());
            cx.notify();
        });
        self.files.update(cx, |p, cx| {
            p.set_handle(handle.clone());
            cx.notify();
        });
        self.git.update(cx, |p, cx| {
            p.set_handle(handle.clone());
            cx.notify();
        });
        self.cron_project.update(cx, |p, cx| {
            p.set_handle(handle.clone());
            cx.notify();
        });
        self.cron_global.update(cx, |p, cx| {
            p.set_handle(handle.clone());
            cx.notify();
        });
        self.processes.update(cx, |p, cx| {
            p.set_handle(handle.clone());
            cx.notify();
        });
        self.settings.update(cx, |p, cx| {
            p.set_handle(handle);
            cx.notify();
        });
        self.daemons.update(cx, |_, cx| cx.notify());
    }

    fn panel_handle_for(&self, panel_name: &str) -> Option<Arc<dyn BasePanelView>> {
        match panel_name {
            PROJECTS_PANEL_NAME => Some(panel_handle(self.projects.clone())),
            AGENTS_PANEL_NAME => Some(panel_handle(self.agents.clone())),
            FILES_PANEL_NAME => Some(panel_handle(self.files.clone())),
            GIT_PANEL_NAME => Some(panel_handle(self.git.clone())),
            CRON_PROJECT_PANEL_NAME => Some(panel_handle(self.cron_project.clone())),
            CRON_GLOBAL_PANEL_NAME => Some(panel_handle(self.cron_global.clone())),
            PROCESSES_PANEL_NAME => Some(panel_handle(self.processes.clone())),
            DAEMONS_PANEL_NAME => Some(panel_handle(self.daemons.clone())),
            SETTINGS_PANEL_NAME => Some(panel_handle(self.settings.clone())),
            _ => None,
        }
    }
}

/// Registers all workbench panels in `PanelRegistry`.
fn register_workbench_panels(wb: &Workbench, cx: &mut App) {
    let centre = wb.centre.clone();
    register_panel(cx, CENTRE_PANEL_NAME, move |_, _, _| {
        panel_handle(centre.clone())
    });
    let projects = wb.projects.clone();
    register_panel(cx, PROJECTS_PANEL_NAME, move |_, _, _| {
        panel_handle(projects.clone())
    });
    let agents = wb.agents.clone();
    register_panel(cx, AGENTS_PANEL_NAME, move |_, _, _| {
        panel_handle(agents.clone())
    });
    let files = wb.files.clone();
    register_panel(cx, FILES_PANEL_NAME, move |_, _, _| {
        panel_handle(files.clone())
    });
    let git = wb.git.clone();
    register_panel(cx, GIT_PANEL_NAME, move |_, _, _| {
        panel_handle(git.clone())
    });
    let cron_project = wb.cron_project.clone();
    register_panel(cx, CRON_PROJECT_PANEL_NAME, move |_, _, _| {
        panel_handle(cron_project.clone())
    });
    let cron_global = wb.cron_global.clone();
    register_panel(cx, CRON_GLOBAL_PANEL_NAME, move |_, _, _| {
        panel_handle(cron_global.clone())
    });
    let processes = wb.processes.clone();
    register_panel(cx, PROCESSES_PANEL_NAME, move |_, _, _| {
        panel_handle(processes.clone())
    });
    let daemons = wb.daemons.clone();
    register_panel(cx, DAEMONS_PANEL_NAME, move |_, _, _| {
        panel_handle(daemons.clone())
    });
    let settings = wb.settings.clone();
    register_panel(cx, SETTINGS_PANEL_NAME, move |_, _, _| {
        panel_handle(settings.clone())
    });
}

/// Creates the `DockArea` with `CentrePanel` and default docks from `PANEL_CATALOGUE`.
pub fn create_workbench(
    handle: Handle,
    daemons: DaemonManager,
    keymap: Keymap,
    cell_width: gpui_kit::Pixels,
    window: &mut Window,
    cx: &mut App,
) -> Workbench {
    debug_assert!(validate_catalogue(PANEL_CATALOGUE).is_ok());

    let cron_form_request = Rc::new(Cell::new(None));
    let settings_action = Rc::new(Cell::new(None));
    let last_saved_layout_json = Rc::new(RefCell::new(None));
    let centre = cx.new(|cx| CentrePanel::new(handle.clone(), cell_width, cx));
    let projects = cx.new(|cx| ProjectsPanel::new(handle.clone(), daemons.clone(), cx));
    let agents = cx.new(|cx| AgentsPanel::new(handle.clone(), cx));
    let files = cx.new(|cx| FilesPanel::new(handle.clone(), cx));
    let git = cx.new(|cx| GitPanel::new(handle.clone(), cx));
    let cron_project = cx.new(|cx| {
        CronPanel::new(
            CronScope::Project,
            handle.clone(),
            cron_form_request.clone(),
            cx,
        )
    });
    let cron_global = cx.new(|cx| {
        CronPanel::new(
            CronScope::Global,
            handle.clone(),
            cron_form_request.clone(),
            cx,
        )
    });
    let processes = cx.new(|cx| ProcessesPanel::new(handle.clone(), cx));
    let daemons_panel = cx.new(|cx| DaemonsPanel::new(daemons, cx));
    let settings = cx.new(|cx| {
        SettingsPanel::new(
            handle,
            keymap,
            settings_action.clone(),
            cx,
        )
    });

    let (dock_area, dock_skin) =
        DockSkin::dock_area("trm-workbench", Some(WORKBENCH_LAYOUT_VERSION), window, cx);
    let wb = Workbench {
        dock_area,
        _dock_skin: dock_skin,
        centre: centre.clone(),
        projects,
        agents,
        files,
        git,
        cron_project,
        cron_global,
        processes,
        daemons: daemons_panel,
        settings,
        cron_form_request,
        settings_action,
        last_saved_layout_json,
        subscriptions: Vec::new(),
    };
    register_workbench_panels(&wb, cx);

    reset_to_default_layout(&wb, window, cx);

    // Focus the centre terminal on startup.
    let centre_focus = centre.read(cx).focus_handle(cx);
    centre_focus.focus(window, cx);

    wb
}

/// Resets `dock_area` to the default layout defined by `PANEL_CATALOGUE`, preserving
/// the existing `centre` entity and its focus if it was focused.
pub fn reset_to_default_layout(workbench: &Workbench, window: &mut Window, cx: &mut App) {
    let centre_focus = workbench.centre.read(cx).focus_handle(cx);
    let was_focused = centre_focus.is_focused(window);
    let centre_handle = panel_handle(workbench.centre.clone());
    let left_panels: Vec<Arc<dyn BasePanelView>> =
        default_dock_panels(PANEL_CATALOGUE, DefaultDock::Left)
            .into_iter()
            .filter_map(|name| workbench.panel_handle_for(name))
            .collect();

    let window_width = f32::from(window.viewport_size().width);
    let left_width = clamp_dock_extent(DEFAULT_LEFT_DOCK_WIDTH, window_width);

    workbench.dock_area.update(cx, |area, cx| {
        area.set_center(DockLayout::tabs().panel_view(centre_handle, cx), window, cx);
        area.remove_dock(DockPlacement::Right, window, cx);
        area.remove_dock(DockPlacement::Bottom, window, cx);
        if !left_panels.is_empty() {
            let left_layout = if left_panels.len() == 1 {
                let mut tabs = DockLayout::tabs();
                for panel in left_panels {
                    tabs = tabs.panel_view(panel, cx);
                }
                tabs
            } else {
                let mut split = DockLayout::v_split();
                for panel in left_panels {
                    split = split.child(DockLayout::tabs().panel_view(panel, cx), None);
                }
                split
            };
            area.set_dock(DockPlacement::Left, left_layout, window, cx);
            area.set_dock_size(DockPlacement::Left, px(left_width), window, cx);
        } else {
            area.remove_dock(DockPlacement::Left, window, cx);
        }
    });

    if let Ok(json) = serialize_side_docks(&workbench.dock_area.read(cx).dump(cx)) {
        *workbench.last_saved_layout_json.borrow_mut() = Some(json);
    }
    if was_focused {
        centre_focus.focus(window, cx);
    }
}

/// Applies a saved side-dock layout JSON to `dock_area`, preserving the existing
/// `centre` entity and its focus.
pub fn apply_saved_layout(
    workbench: &Workbench,
    json: &str,
    window: &mut Window,
    cx: &mut App,
) -> Result<(), String> {
    let state = parse_side_docks(json)?;
    let centre_focus = workbench.centre.read(cx).focus_handle(cx);
    let was_focused = centre_focus.is_focused(window);

    workbench
        .dock_area
        .update(cx, |area, cx| area.load(state, window, cx))
        .map_err(|e| format!("failed to load workbench layout: {e}"))?;
    remove_empty_docks(&workbench.dock_area, window, cx);

    if let Ok(canonical) = serialize_side_docks(&workbench.dock_area.read(cx).dump(cx)) {
        *workbench.last_saved_layout_json.borrow_mut() = Some(canonical);
    }
    if was_focused {
        centre_focus.focus(window, cx);
    }
    Ok(())
}

/// Dumps the current side docks of `dock_area` as JSON.
pub fn dump_side_docks_json(workbench: &Workbench, cx: &App) -> Result<String, String> {
    serialize_side_docks(&workbench.dock_area.read(cx).dump(cx))
}

/// Returns whether a panel with `panel_name` is currently placed in `dock_area`.
pub fn is_panel_open(dock_area: &Entity<DockArea>, panel_name: &str, cx: &App) -> bool {
    let area = dock_area.read(cx);
    [
        DockPlacement::Left,
        DockPlacement::Right,
        DockPlacement::Bottom,
    ]
    .into_iter()
    .any(|placement| {
        area.layout(placement).is_some_and(|tree| {
            tree.panels().any(|id| {
                area.panel(id)
                    .is_some_and(|p| p.panel_name(cx) == panel_name)
            })
        })
    })
}

/// Returns whether `panel_name` is currently placed in an open dock (so background
/// polling is skipped when closed or collapsed).
pub fn is_panel_visible(dock_area: &Entity<DockArea>, panel_name: &str, cx: &App) -> bool {
    let area = dock_area.read(cx);
    [
        DockPlacement::Left,
        DockPlacement::Right,
        DockPlacement::Bottom,
    ]
    .into_iter()
    .any(|placement| {
        area.is_dock_open(placement)
            && area.layout(placement).is_some_and(|tree| {
                tree.panels().any(|id| {
                    area.panel(id)
                        .is_some_and(|p| p.panel_name(cx) == panel_name)
                })
            })
    })
}

/// Opens a panel in its default dock (or focuses it if already present).
pub fn open_or_focus_panel(
    workbench: &Workbench,
    panel_name: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(entry) = PANEL_CATALOGUE.iter().find(|e| e.panel_name == panel_name) else {
        return;
    };

    let existing = {
        let area = workbench.dock_area.read(cx);
        [
            DockPlacement::Left,
            DockPlacement::Right,
            DockPlacement::Bottom,
        ]
        .into_iter()
        .find_map(|placement| {
            let tree = area.layout(placement)?;
            let id = tree.panels().find(|id| {
                area.panel(*id)
                    .is_some_and(|p| p.panel_name(cx) == panel_name)
            })?;
            Some((placement, id))
        })
    };

    if let Some((placement, id)) = existing {
        workbench.dock_area.update(cx, |area, cx| {
            if !area.is_dock_open(placement) {
                area.toggle_dock(placement, window, cx);
            }
            area.select_panel(id, window, cx);
            if let Some(panel) = area.panel(id) {
                panel.focus_handle(cx).focus(window, cx);
            }
        });
        return;
    }

    let placement = entry.default_dock.placement();
    let window_extent = match entry.default_dock {
        DefaultDock::Bottom => f32::from(window.viewport_size().height),
        DefaultDock::Left | DefaultDock::Right => f32::from(window.viewport_size().width),
    };
    let default_size = px(clamp_dock_extent(
        entry.default_dock.default_size(),
        window_extent,
    ));
    let Some(panel_view) = workbench.panel_handle_for(panel_name) else {
        return;
    };

    workbench.dock_area.update(cx, |area, cx| {
        if area.has_dock(placement) {
            area.add_panel_view(panel_view, placement, None, window, cx);
            if !area.is_dock_open(placement) {
                area.toggle_dock(placement, window, cx);
            }
        } else {
            area.set_dock(
                placement,
                DockLayout::tabs().panel_view(panel_view, cx),
                window,
                cx,
            );
            area.set_dock_size(placement, default_size, window, cx);
        }
    });
}

/// Removes any side dock that no longer contains a visible panel so it does not
/// leave an empty gap in the workbench layout.
fn remove_empty_docks(dock_area: &Entity<DockArea>, window: &mut Window, cx: &mut App) {
    let empty: Vec<DockPlacement> = [
        DockPlacement::Left,
        DockPlacement::Right,
        DockPlacement::Bottom,
    ]
    .into_iter()
    .filter(|&placement| {
        let area = dock_area.read(cx);
        area.has_dock(placement) && area.is_empty(placement, cx)
    })
    .collect();
    if empty.is_empty() {
        return;
    }
    dock_area.update(cx, |area, cx| {
        for placement in empty {
            area.remove_dock(placement, window, cx);
        }
    });
}

/// Closes a panel from the workbench if it is currently open.
pub fn close_panel(
    workbench: &Workbench,
    panel_name: &str,
    window: &mut Window,
    cx: &mut App,
) {
    workbench.dock_area.update(cx, |area, cx| match panel_name {
        PROJECTS_PANEL_NAME => area.remove_panel(workbench.projects.clone(), window, cx),
        AGENTS_PANEL_NAME => area.remove_panel(workbench.agents.clone(), window, cx),
        FILES_PANEL_NAME => area.remove_panel(workbench.files.clone(), window, cx),
        GIT_PANEL_NAME => area.remove_panel(workbench.git.clone(), window, cx),
        CRON_PROJECT_PANEL_NAME => area.remove_panel(workbench.cron_project.clone(), window, cx),
        CRON_GLOBAL_PANEL_NAME => area.remove_panel(workbench.cron_global.clone(), window, cx),
        PROCESSES_PANEL_NAME => area.remove_panel(workbench.processes.clone(), window, cx),
        SETTINGS_PANEL_NAME => area.remove_panel(workbench.settings.clone(), window, cx),
        _ => {}
    });
    remove_empty_docks(&workbench.dock_area, window, cx);
    let centre_focus = workbench.centre.read(cx).focus_handle(cx);
    centre_focus.focus(window, cx);
}

/// Toggles a panel: closes it if currently visible, otherwise opens/focuses it.
pub fn toggle_panel_by_name(
    workbench: &Workbench,
    panel_name: &str,
    window: &mut Window,
    cx: &mut App,
) {
    if is_panel_visible(&workbench.dock_area, panel_name, cx) {
        close_panel(workbench, panel_name, window, cx);
    } else {
        open_or_focus_panel(workbench, panel_name, window, cx);
    }
}

#[cfg(test)]
mod gpui_tests {
    use gpui_kit::{
        Context, IntoElement, Render, TestAppContext, Window,
        component::dock::{DockPlacement, DockToggleEvent},
        div, px,
    };

    use super::*;
    use crate::client::Handle;

    struct TestWorkbenchView {
        wb: Workbench,
    }

    impl Render for TestWorkbenchView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.wb.dock_area.clone())
        }
    }

    #[gpui_kit::test]
    fn workbench_focus_survives_dock_collapse_and_resize(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            gpui_kit::component::Theme::change(
                gpui_kit::component::ThemeMode::Dark,
                None,
                cx,
            );
        });

        let handle = Handle::disconnected_for_test();
        let (view, window_cx) = cx.add_window_view(|window, cx| {
            let mut wb = create_workbench(
                handle.clone(),
                DaemonManager::single_for_test(handle.clone()),
                crate::keymap::Keymap::defaults(),
                px(9.0),
                window,
                cx,
            );
            let centre_for_toggle = wb.centre.clone();
            let sub = cx.subscribe_in(
                &wb.dock_area,
                window,
                move |_, _, event: &DockToggleEvent, window, cx| {
                    if !event.is_open() {
                        centre_for_toggle.read(cx).focus_handle(cx).focus(window, cx);
                    }
                },
            );
            wb.push_subscription(sub);
            TestWorkbenchView { wb }
        });

        window_cx.run_until_parked();

        window_cx.update(|window, cx| {
            let (area, centre, projects) = {
                let v = view.read(cx);
                (
                    v.wb.dock_area.clone(),
                    v.wb.centre.clone(),
                    v.wb.projects.clone(),
                )
            };

            assert!(area.read(cx).is_dock_open(DockPlacement::Left));
            assert!(!area.read(cx).is_empty(DockPlacement::Center, cx));
            assert!(centre.read(cx).focus_handle(cx).is_focused(window));

            // Focus the Projects panel, then resize & collapse the left dock.
            projects.read(cx).focus_handle(cx).focus(window, cx);
            assert!(projects.read(cx).focus_handle(cx).is_focused(window));

            area.update(cx, |area, cx| {
                area.set_dock_size(DockPlacement::Left, px(280.0), window, cx);
                area.toggle_dock(DockPlacement::Left, window, cx);
            });
            assert!(!area.read(cx).is_dock_open(DockPlacement::Left));
            assert!(!area.read(cx).is_empty(DockPlacement::Center, cx));

            // Re-open left dock and verify centre survives.
            area.update(cx, |area, cx| {
                area.toggle_dock(DockPlacement::Left, window, cx);
            });
            assert!(area.read(cx).is_dock_open(DockPlacement::Left));
            assert!(!area.read(cx).is_empty(DockPlacement::Center, cx));
        });
    }

    #[gpui_kit::test]
    fn keys_reach_focused_centre_panel(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            gpui_kit::component::Theme::change(
                gpui_kit::component::ThemeMode::Dark,
                None,
                cx,
            );
        });

        let handle = Handle::disconnected_for_test();
        let (view, window_cx) = cx.add_window_view(|window, cx| {
            let wb = create_workbench(
                handle.clone(),
                DaemonManager::single_for_test(handle.clone()),
                crate::keymap::Keymap::defaults(),
                px(9.0),
                window,
                cx,
            );
            TestWorkbenchView { wb }
        });
        window_cx.run_until_parked();

        window_cx.update(|window, cx| {
            let centre = view.read(cx).wb.centre.clone();
            assert!(centre.read(cx).focus_handle(cx).is_focused(window));
        });
    }

    #[gpui_kit::test]
    fn hidden_panel_is_not_visible_and_toggle_opens_or_closes(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            gpui_kit::component::Theme::change(
                gpui_kit::component::ThemeMode::Dark,
                None,
                cx,
            );
        });

        let handle = Handle::disconnected_for_test();
        let (view, window_cx) = cx.add_window_view(|window, cx| {
            let wb = create_workbench(
                handle.clone(),
                DaemonManager::single_for_test(handle.clone()),
                crate::keymap::Keymap::defaults(),
                px(9.0),
                window,
                cx,
            );
            TestWorkbenchView { wb }
        });
        window_cx.run_until_parked();

        window_cx.update(|window, cx| {
            let area = view.read(cx).wb.dock_area.clone();
            assert!(!is_panel_visible(&area, GIT_PANEL_NAME, cx));
            assert!(!is_panel_visible(&area, PROCESSES_PANEL_NAME, cx));

            view.update(cx, |v, cx| {
                toggle_panel_by_name(&v.wb, GIT_PANEL_NAME, window, cx);
            });
            assert!(is_panel_visible(&area, GIT_PANEL_NAME, cx));

            // Collapsing the right dock hides Git from polling.
            area.update(cx, |area, cx| {
                area.toggle_dock(DockPlacement::Right, window, cx);
            });
            assert!(!is_panel_visible(&area, GIT_PANEL_NAME, cx));
        });
    }

    #[gpui_kit::test]
    fn applying_saved_layout_preserves_centre_entity_and_focus_and_allows_opening_omitted_panels(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            gpui_kit::component::Theme::change(
                gpui_kit::component::ThemeMode::Dark,
                None,
                cx,
            );
        });

        let handle = Handle::disconnected_for_test();
        let (view, window_cx) = cx.add_window_view(|window, cx| {
            let wb = create_workbench(
                handle.clone(),
                DaemonManager::single_for_test(handle.clone()),
                crate::keymap::Keymap::defaults(),
                px(9.0),
                window,
                cx,
            );
            TestWorkbenchView { wb }
        });
        window_cx.run_until_parked();

        window_cx.update(|window, cx| {
            let (centre_before, saved_json) = {
                let v = view.read(cx);
                let json = match dump_side_docks_json(&v.wb, cx) {
                    Ok(json) => json,
                    Err(err) => panic!("dump failed: {err}"),
                };
                (v.wb.centre.clone(), json)
            };

            assert!(centre_before.read(cx).focus_handle(cx).is_focused(window));

            // Apply the saved layout (which omits Settings / Files / Git / Cron / Processes).
            view.update(cx, |v, cx| {
                if let Err(err) = apply_saved_layout(&v.wb, &saved_json, window, cx) {
                    panic!("apply failed: {err}");
                }
            });

            let (centre_after, area) = {
                let v = view.read(cx);
                (v.wb.centre.clone(), v.wb.dock_area.clone())
            };
            assert_eq!(centre_before.entity_id(), centre_after.entity_id());
            assert!(centre_after.read(cx).focus_handle(cx).is_focused(window));
            assert!(!is_panel_open(&area, SETTINGS_PANEL_NAME, cx));

            // A panel omitted from the saved layout can still be opened afterwards.
            view.update(cx, |v, cx| {
                open_or_focus_panel(&v.wb, SETTINGS_PANEL_NAME, window, cx);
            });
            assert!(is_panel_open(&area, SETTINGS_PANEL_NAME, cx));
        });
    }

    #[gpui_kit::test]
    fn closing_last_panel_in_dock_removes_empty_dock(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            gpui_kit::component::Theme::change(
                gpui_kit::component::ThemeMode::Dark,
                None,
                cx,
            );
        });

        let handle = Handle::disconnected_for_test();
        let (view, window_cx) = cx.add_window_view(|window, cx| {
            let wb = create_workbench(
                handle.clone(),
                DaemonManager::single_for_test(handle.clone()),
                crate::keymap::Keymap::defaults(),
                px(9.0),
                window,
                cx,
            );
            TestWorkbenchView { wb }
        });
        window_cx.run_until_parked();

        window_cx.update(|window, cx| {
            let area = view.read(cx).wb.dock_area.clone();

            // Right dock: open Git, then close it. The empty dock must be removed.
            view.update(cx, |v, cx| {
                open_or_focus_panel(&v.wb, GIT_PANEL_NAME, window, cx);
            });
            assert!(area.read(cx).has_dock(DockPlacement::Right));
            assert!(area.read(cx).is_dock_open(DockPlacement::Right));

            view.update(cx, |v, cx| {
                close_panel(&v.wb, GIT_PANEL_NAME, window, cx);
            });
            assert!(!is_panel_open(&area, GIT_PANEL_NAME, cx));
            assert!(area.read(cx).is_empty(DockPlacement::Right, cx));
            assert!(
                !area.read(cx).has_dock(DockPlacement::Right),
                "empty Right dock should be removed after closing its last panel"
            );

            // Bottom dock: toggle Processes open then closed.
            view.update(cx, |v, cx| {
                toggle_panel_by_name(&v.wb, PROCESSES_PANEL_NAME, window, cx);
            });
            assert!(area.read(cx).has_dock(DockPlacement::Bottom));

            view.update(cx, |v, cx| {
                toggle_panel_by_name(&v.wb, PROCESSES_PANEL_NAME, window, cx);
            });
            assert!(
                !area.read(cx).has_dock(DockPlacement::Bottom),
                "empty Bottom dock should be removed after toggling its last panel closed"
            );

            // Left dock: closing one of two panels keeps the dock; closing the last removes it.
            view.update(cx, |v, cx| {
                close_panel(&v.wb, PROJECTS_PANEL_NAME, window, cx);
            });
            assert!(area.read(cx).has_dock(DockPlacement::Left));
            assert!(is_panel_open(&area, AGENTS_PANEL_NAME, cx));

            view.update(cx, |v, cx| {
                close_panel(&v.wb, AGENTS_PANEL_NAME, window, cx);
            });
            assert!(
                !area.read(cx).has_dock(DockPlacement::Left),
                "empty Left dock should be removed after closing its last panel"
            );
        });
    }
}
