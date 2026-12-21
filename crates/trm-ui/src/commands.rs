//! The command palette: what it lists for a query, and the state of its text box.
//! Pure on purpose, so it is covered by unit tests; drawing lives in `main.rs`.

use trm_proto::ProjectId;

use crate::keymap::{Action, Keymap};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    Action(Action),
    ShowPanel(&'static str),
    SwitchProject(ProjectId),
    NewProject,
    NewCronJob,
    SetTimezone,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub entry: Entry,
    pub label: String,
    /// The shortcut bound to the action, for display.
    pub shortcut: Option<String>,
}

/// Everything the palette can do whose label contains `query` (ignoring case).
pub fn items(keymap: &Keymap, projects: &[(ProjectId, String)], query: &str) -> Vec<Item> {
    let mut all: Vec<Item> = Action::ALL
        .into_iter()
        .filter(|action| *action != Action::Palette)
        .map(|action| Item {
            entry: Entry::Action(action),
            label: action.label().to_owned(),
            shortcut: keymap.chord_of(action).map(|chord| chord.describe()),
        })
        .collect();
    all.extend(
        crate::workbench::catalogue::palette_commands(
            crate::workbench::catalogue::PANEL_CATALOGUE,
        )
        .into_iter()
        .map(|cmd| Item {
            entry: Entry::ShowPanel(cmd.panel_name),
            label: cmd.label,
            shortcut: None,
        }),
    );
    all.extend(projects.iter().map(|(id, name)| Item {
        entry: Entry::SwitchProject(*id),
        label: format!("Switch to project: {name}"),
        shortcut: None,
    }));
    all.push(Item {
        entry: Entry::NewProject,
        label: "New project…".to_owned(),
        shortcut: None,
    });
    all.push(Item {
        entry: Entry::NewCronJob,
        label: "New scheduled job…".to_owned(),
        shortcut: None,
    });
    all.push(Item {
        entry: Entry::SetTimezone,
        label: "Set schedule time zone…".to_owned(),
        shortcut: None,
    });
    let needle = query.trim().to_lowercase();
    all.retain(|item| item.label.to_lowercase().contains(&needle));
    all
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Pick a command from the list.
    Commands,
    /// The text box holds the WSL folder of a project about to be created.
    NewProject,
    /// The text box holds `name :: schedule :: mode :: command`.
    NewCronJob,
    /// The text box holds an IANA time zone name.
    SetTimezone,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Palette {
    pub mode: Mode,
    pub query: String,
    pub selected: usize,
}

impl Palette {
    pub fn new() -> Self {
        Self {
            mode: Mode::Commands,
            query: String::new(),
            selected: 0,
        }
    }

    pub fn type_text(&mut self, text: &str) {
        self.query.extend(text.chars().filter(|c| !c.is_control()));
        self.selected = 0;
    }

    pub fn backspace(&mut self) {
        self.query.pop();
        self.selected = 0;
    }

    /// Moves the highlight by `step`, wrapping around a list of `len` items.
    pub fn step(&mut self, step: isize, len: usize) {
        if len == 0 {
            self.selected = 0;
            return;
        }
        let next = (self.selected as isize + step).rem_euclid(len as isize);
        self.selected = next as usize;
    }

    /// Turns the text box into the prompt of a new scheduled job.
    pub fn ask_for_cron_job(&mut self) {
        self.mode = Mode::NewCronJob;
        self.query.clear();
        self.selected = 0;
    }

    /// Turns the text box into the time-zone prompt, starting from the current zone.
    pub fn ask_for_timezone(&mut self, current: &str) {
        self.mode = Mode::SetTimezone;
        self.query = current.to_owned();
        self.selected = 0;
    }

    /// Turns the text box into the folder prompt of a new project.
    pub fn ask_for_project_folder(&mut self) {
        self.mode = Mode::NewProject;
        self.query.clear();
        self.selected = 0;
    }
}

/// The name of a project rooted at `root`: its last path component.
pub fn project_name(root: &str) -> Option<String> {
    root.trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn projects() -> Vec<(ProjectId, String)> {
        vec![
            (ProjectId(1), "trm".to_owned()),
            (ProjectId(2), "website".to_owned()),
        ]
    }

    #[test]
    fn an_empty_query_lists_everything_but_the_palette_itself() {
        let keymap = Keymap::defaults();
        let all = items(&keymap, &projects(), "");
        assert_eq!(
            all.len(),
            Action::ALL.len() - 1
                + crate::workbench::catalogue::PANEL_CATALOGUE.len()
                + 2
                + 3
        );
        assert!(
            all.iter()
                .all(|i| i.entry != Entry::Action(Action::Palette))
        );
        let split = all
            .iter()
            .find(|i| i.entry == Entry::Action(Action::SplitRight))
            .map(|i| i.shortcut.clone());
        assert_eq!(split, Some(Some("Ctrl+Shift+D".to_owned())));
    }

    #[test]
    fn the_query_filters_by_label_ignoring_case() {
        let keymap = Keymap::defaults();
        let found = items(&keymap, &projects(), "SPLIT");
        assert_eq!(found.len(), 2);
        let found = items(&keymap, &projects(), "switch");
        assert_eq!(found.len(), 2);
        assert!(items(&keymap, &projects(), "zzz").is_empty());
    }

    #[test]
    fn a_removed_shortcut_shows_no_hint() {
        let (keymap, _) = Keymap::with_overrides("close_pane = \"\"");
        let found = items(&keymap, &[], "close pane");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].shortcut, None);
    }

    #[test]
    fn the_highlight_wraps_and_resets_when_typing() {
        let mut palette = Palette::new();
        palette.step(-1, 4);
        assert_eq!(palette.selected, 3);
        palette.step(1, 4);
        assert_eq!(palette.selected, 0);
        palette.step(2, 4);
        palette.type_text("sp\n");
        assert_eq!((palette.query.as_str(), palette.selected), ("sp", 0));
        palette.backspace();
        assert_eq!(palette.query, "s");
        palette.step(1, 0);
        assert_eq!(palette.selected, 0);
    }

    #[test]
    fn project_names_come_from_the_folder() {
        assert_eq!(project_name("/home/u/code/trm"), Some("trm".to_owned()));
        assert_eq!(project_name("/home/u/code/trm/"), Some("trm".to_owned()));
        assert_eq!(project_name("/"), None);
    }
}
