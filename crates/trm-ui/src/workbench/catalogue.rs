//! Single catalogue of workbench tool panels.
//!
//! Panel registration, `"Show <title>"` palette commands, the Panels menu, and
//! the default dock layout are all generated from this list.

use std::collections::HashSet;

use gpui_kit::component::dock::DockPlacement;

use super::layout_math::{
    DEFAULT_BOTTOM_DOCK_HEIGHT, DEFAULT_LEFT_DOCK_WIDTH, DEFAULT_RIGHT_DOCK_WIDTH,
};

/// Stable panel names. Never change them once chosen.
pub const CENTRE_PANEL_NAME: &str = "trm.centre";
pub const PROJECTS_PANEL_NAME: &str = "trm.projects";
pub const AGENTS_PANEL_NAME: &str = "trm.agents";
pub const FILES_PANEL_NAME: &str = "trm.files";
pub const GIT_PANEL_NAME: &str = "trm.git";
pub const CRON_PROJECT_PANEL_NAME: &str = "trm.cron_project";
pub const CRON_GLOBAL_PANEL_NAME: &str = "trm.cron_global";
pub const PROCESSES_PANEL_NAME: &str = "trm.processes";
pub const PROMPTS_PANEL_NAME: &str = "trm.prompts";
pub const COMMANDS_PANEL_NAME: &str = "trm.commands";
pub const DAEMONS_PANEL_NAME: &str = "trm.daemons";
pub const SETTINGS_PANEL_NAME: &str = "trm.settings";

/// Which side dock a tool panel belongs to by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DefaultDock {
    Left,
    Right,
    Bottom,
}

impl DefaultDock {
    pub fn placement(self) -> DockPlacement {
        match self {
            DefaultDock::Left => DockPlacement::Left,
            DefaultDock::Right => DockPlacement::Right,
            DefaultDock::Bottom => DockPlacement::Bottom,
        }
    }

    pub fn default_size(self) -> f32 {
        match self {
            DefaultDock::Left => DEFAULT_LEFT_DOCK_WIDTH,
            DefaultDock::Right => DEFAULT_RIGHT_DOCK_WIDTH,
            DefaultDock::Bottom => DEFAULT_BOTTOM_DOCK_HEIGHT,
        }
    }
}

/// Static metadata for one tool panel in the workbench.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PanelEntry {
    pub panel_name: &'static str,
    pub title: &'static str,
    pub icon: &'static str,
    pub default_dock: DefaultDock,
    pub default_order: usize,
    /// Height of its slot in the default layout, scaled to the window; `None` starts closed.
    pub default_height: Option<f32>,
}

/// The active tool panel catalogue.
pub const PANEL_CATALOGUE: &[PanelEntry] = &[
    PanelEntry {
        panel_name: PROJECTS_PANEL_NAME,
        title: "Projects",
        icon: "folder",
        default_dock: DefaultDock::Left,
        default_order: 0,
        default_height: Some(251.0),
    },
    PanelEntry {
        panel_name: AGENTS_PANEL_NAME,
        title: "Agents",
        icon: "bot",
        default_dock: DefaultDock::Left,
        default_order: 1,
        default_height: Some(222.0),
    },
    PanelEntry {
        panel_name: FILES_PANEL_NAME,
        title: "Files",
        icon: "file",
        default_dock: DefaultDock::Right,
        default_order: 0,
        default_height: None,
    },
    PanelEntry {
        panel_name: GIT_PANEL_NAME,
        title: "Source Control",
        icon: "git-branch",
        default_dock: DefaultDock::Right,
        default_order: 1,
        default_height: None,
    },
    PanelEntry {
        panel_name: PROMPTS_PANEL_NAME,
        title: "Prompts",
        icon: "message-square",
        default_dock: DefaultDock::Right,
        default_order: 2,
        default_height: None,
    },
    PanelEntry {
        panel_name: COMMANDS_PANEL_NAME,
        title: "Commands",
        icon: "square-terminal",
        default_dock: DefaultDock::Right,
        default_order: 3,
        default_height: None,
    },
    PanelEntry {
        panel_name: CRON_PROJECT_PANEL_NAME,
        title: "Cron (project)",
        icon: "clock",
        default_dock: DefaultDock::Left,
        default_order: 2,
        default_height: Some(512.0),
    },
    PanelEntry {
        panel_name: CRON_GLOBAL_PANEL_NAME,
        title: "Cron (global)",
        icon: "clock",
        default_dock: DefaultDock::Right,
        default_order: 3,
        default_height: None,
    },
    PanelEntry {
        panel_name: PROCESSES_PANEL_NAME,
        title: "Processes",
        icon: "activity",
        default_dock: DefaultDock::Bottom,
        default_order: 0,
        default_height: None,
    },
    PanelEntry {
        panel_name: DAEMONS_PANEL_NAME,
        title: "Daemons",
        icon: "server",
        default_dock: DefaultDock::Right,
        default_order: 3,
        default_height: None,
    },
    PanelEntry {
        panel_name: SETTINGS_PANEL_NAME,
        title: "Settings",
        icon: "settings",
        default_dock: DefaultDock::Right,
        default_order: 4,
        default_height: None,
    },
];

/// A palette command generated from the catalogue (`"Show <title>"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PalettePanelCommand {
    pub panel_name: &'static str,
    pub label: String,
}

/// An entry in the Panels menu (open, focus, close).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelsMenuEntry {
    pub panel_name: &'static str,
    pub title: &'static str,
    pub default_dock: DefaultDock,
}

/// Generates `"Show <title>"` palette commands from a catalogue slice.
pub fn palette_commands(entries: &[PanelEntry]) -> Vec<PalettePanelCommand> {
    entries
        .iter()
        .map(|entry| PalettePanelCommand {
            panel_name: entry.panel_name,
            label: format!("Show {}", entry.title),
        })
        .collect()
}

/// Generates Panels menu entries from a catalogue slice.
pub fn panels_menu_entries(entries: &[PanelEntry]) -> Vec<PanelsMenuEntry> {
    entries
        .iter()
        .map(|entry| PanelsMenuEntry {
            panel_name: entry.panel_name,
            title: entry.title,
            default_dock: entry.default_dock,
        })
        .collect()
}

/// The panels of `dock` that start open and their slot heights, sorted by `default_order`.
pub fn default_dock_panels(entries: &[PanelEntry], dock: DefaultDock) -> Vec<(&'static str, f32)> {
    let mut matched: Vec<&PanelEntry> = entries
        .iter()
        .filter(|entry| entry.default_dock == dock)
        .collect();
    matched.sort_by_key(|entry| entry.default_order);
    matched
        .into_iter()
        .filter_map(|entry| Some((entry.panel_name, entry.default_height?)))
        .collect()
}

/// Validates that all catalogue entries have unique, non-empty `panel_name`s.
pub fn validate_catalogue(entries: &[PanelEntry]) -> Result<(), String> {
    let mut seen = HashSet::new();
    for entry in entries {
        if entry.panel_name.is_empty() {
            return Err("panel_name cannot be empty".to_owned());
        }
        if !seen.insert(entry.panel_name) {
            return Err(format!("duplicate panel_name: {}", entry.panel_name));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogue_has_unique_names_and_default_places() {
        assert!(validate_catalogue(PANEL_CATALOGUE).is_ok());
        assert_eq!(PANEL_CATALOGUE.len(), 11);
        assert_eq!(
            default_dock_panels(PANEL_CATALOGUE, DefaultDock::Left),
            vec![
                (PROJECTS_PANEL_NAME, 251.0),
                (AGENTS_PANEL_NAME, 222.0),
                (CRON_PROJECT_PANEL_NAME, 512.0),
            ]
        );
    }

    #[test]
    fn adding_a_second_panel_entry_populates_palette_menu_and_default_layout() {
        const TEST_CATALOGUE: &[PanelEntry] = &[
            PANEL_CATALOGUE[0],
            PanelEntry {
                panel_name: "trm.test_second",
                title: "Test Second",
                icon: "layers",
                default_dock: DefaultDock::Right,
                default_order: 1,
                default_height: Some(200.0),
            },
        ];

        assert!(validate_catalogue(TEST_CATALOGUE).is_ok());

        let palette = palette_commands(TEST_CATALOGUE);
        assert_eq!(palette.len(), 2);
        assert_eq!(palette[1].panel_name, "trm.test_second");
        assert_eq!(palette[1].label, "Show Test Second");

        let menu = panels_menu_entries(TEST_CATALOGUE);
        assert_eq!(menu.len(), 2);
        assert_eq!(menu[1].panel_name, "trm.test_second");
        assert_eq!(menu[1].title, "Test Second");
        assert_eq!(menu[1].default_dock, DefaultDock::Right);

        assert_eq!(
            default_dock_panels(TEST_CATALOGUE, DefaultDock::Right),
            vec![("trm.test_second", 200.0)]
        );
    }
}
