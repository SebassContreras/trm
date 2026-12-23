//! What the command palette lists. Pure on purpose, so it is covered by unit tests; the
//! palette itself, which filters the list as the user types, is drawn in `main.rs`.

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

/// Everything the palette can do.
pub fn items(keymap: &Keymap, projects: &[(ProjectId, String)]) -> Vec<Item> {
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
    all
}

/// What the palette asks for after some of its commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prompt {
    /// The WSL folder of a project about to be created.
    NewProject,
    /// An IANA time zone name.
    SetTimezone,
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
        let all = items(&keymap, &projects());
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
    fn a_removed_shortcut_shows_no_hint() {
        let (keymap, _) = Keymap::with_overrides("close_pane = \"\"");
        let shortcut = items(&keymap, &[])
            .into_iter()
            .find(|i| i.entry == Entry::Action(Action::ClosePane))
            .map(|i| i.shortcut);
        assert_eq!(shortcut, Some(None));
    }

    #[test]
    fn project_names_come_from_the_folder() {
        assert_eq!(project_name("/home/u/code/trm"), Some("trm".to_owned()));
        assert_eq!(project_name("/home/u/code/trm/"), Some("trm".to_owned()));
        assert_eq!(project_name("/"), None);
    }
}
