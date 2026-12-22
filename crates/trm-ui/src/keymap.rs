//! The editable keyboard shortcuts of the workspace.
//!
//! Defaults live here. The user overrides them in a plain text file with one
//! `action = "ctrl-shift-d"` line per action (`#` starts a comment, an empty string removes
//! the shortcut). Mistakes never stop the app: the offending line is reported and the default
//! stays. Pure on purpose, so it is covered by unit tests.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Palette,
    SplitRight,
    SplitDown,
    ClosePane,
    NewTab,
    CloseTab,
    NextTab,
    PreviousTab,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    ToggleCron,
    ToggleFiles,
    ToggleGit,
    ToggleProcesses,
    ToggleFullscreen,
}

impl Action {
    pub const ALL: [Action; 17] = [
        Action::Palette,
        Action::SplitRight,
        Action::SplitDown,
        Action::ClosePane,
        Action::NewTab,
        Action::CloseTab,
        Action::NextTab,
        Action::PreviousTab,
        Action::FocusLeft,
        Action::FocusRight,
        Action::FocusUp,
        Action::FocusDown,
        Action::ToggleCron,
        Action::ToggleFiles,
        Action::ToggleGit,
        Action::ToggleProcesses,
        Action::ToggleFullscreen,
    ];

    /// The name used in the keybindings file.
    pub fn name(self) -> &'static str {
        match self {
            Action::Palette => "palette",
            Action::SplitRight => "split_right",
            Action::SplitDown => "split_down",
            Action::ClosePane => "close_pane",
            Action::NewTab => "new_tab",
            Action::CloseTab => "close_tab",
            Action::NextTab => "next_tab",
            Action::PreviousTab => "previous_tab",
            Action::FocusLeft => "focus_left",
            Action::FocusRight => "focus_right",
            Action::FocusUp => "focus_up",
            Action::FocusDown => "focus_down",
            Action::ToggleCron => "toggle_cron",
            Action::ToggleFiles => "toggle_files",
            Action::ToggleGit => "toggle_git",
            Action::ToggleProcesses => "toggle_processes",
            Action::ToggleFullscreen => "toggle_fullscreen",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Action::Palette => "Command palette",
            Action::SplitRight => "Split pane to the right",
            Action::SplitDown => "Split pane downwards",
            Action::ClosePane => "Close pane",
            Action::NewTab => "New tab",
            Action::CloseTab => "Close tab",
            Action::NextTab => "Next tab",
            Action::PreviousTab => "Previous tab",
            Action::FocusLeft => "Focus pane on the left",
            Action::FocusRight => "Focus pane on the right",
            Action::FocusUp => "Focus pane above",
            Action::FocusDown => "Focus pane below",
            Action::ToggleCron => "Show or hide the scheduled jobs panel",
            Action::ToggleFiles => "Show or hide the file manager panel",
            Action::ToggleGit => "Show or hide the source control panel",
            Action::ToggleProcesses => "Show or hide the process control panel",
            Action::ToggleFullscreen => "Toggle fullscreen",
        }
    }

    fn default_chord(self) -> &'static str {
        match self {
            Action::Palette => "ctrl-shift-p",
            Action::SplitRight => "ctrl-shift-d",
            Action::SplitDown => "ctrl-shift-e",
            Action::ClosePane => "ctrl-shift-w",
            Action::NewTab => "ctrl-shift-t",
            Action::CloseTab => "ctrl-shift-x",
            Action::NextTab => "ctrl-tab",
            Action::PreviousTab => "ctrl-shift-tab",
            Action::FocusLeft => "alt-left",
            Action::FocusRight => "alt-right",
            Action::FocusUp => "alt-up",
            Action::FocusDown => "alt-down",
            Action::ToggleCron => "ctrl-shift-j",
            Action::ToggleFiles => "ctrl-shift-f",
            Action::ToggleGit => "ctrl-shift-g",
            Action::ToggleProcesses => "ctrl-shift-k",
            Action::ToggleFullscreen => "f11",
        }
    }

    fn from_name(name: &str) -> Option<Action> {
        Action::ALL.into_iter().find(|action| action.name() == name)
    }
}

/// A key with its modifiers, as written in `ctrl-shift-d`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chord {
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    /// Layout-independent key name as GPUI reports it: `"d"`, `"tab"`, `"left"`.
    pub name: String,
}

impl Chord {
    pub fn parse(text: &str) -> Result<Chord, String> {
        let lowered = text.trim().to_lowercase();
        let mut parts: Vec<&str> = lowered.split('-').collect();
        // The key is the last part; the word `minus` stands for the `-` key itself.
        let name = parts
            .pop()
            .filter(|k| !k.is_empty())
            .ok_or_else(|| "no key".to_owned())?;
        let mut chord = Chord {
            control: false,
            alt: false,
            shift: false,
            name: if name == "minus" { "-" } else { name }.to_owned(),
        };
        for modifier in parts {
            match modifier {
                "ctrl" | "control" => chord.control = true,
                "alt" => chord.alt = true,
                "shift" => chord.shift = true,
                other => return Err(format!("unknown modifier {other:?}")),
            }
        }
        if !(chord.control || chord.alt || is_function_key(&chord.name)) {
            return Err("it needs ctrl or alt, or it would steal normal typing".to_owned());
        }
        Ok(chord)
    }

    fn matches(&self, name: &str, control: bool, alt: bool, shift: bool) -> bool {
        self.name == name && self.control == control && self.alt == alt && self.shift == shift
    }

    /// `Ctrl+Shift+D`, for menus.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if self.control {
            parts.push("Ctrl".to_owned());
        }
        if self.alt {
            parts.push("Alt".to_owned());
        }
        if self.shift {
            parts.push("Shift".to_owned());
        }
        let mut chars = self.name.chars();
        let key = match chars.next() {
            Some(first) => first.to_uppercase().chain(chars).collect(),
            None => String::new(),
        };
        parts.push(key);
        parts.join("+")
    }
}

fn is_function_key(name: &str) -> bool {
    name.strip_prefix('f')
        .and_then(|digits| digits.parse::<u8>().ok())
        .is_some_and(|n| (1..=24).contains(&n))
}

#[derive(Debug, Clone)]
pub struct Keymap {
    bindings: Vec<(Action, Option<Chord>)>,
}

impl Keymap {
    pub fn defaults() -> Keymap {
        Keymap {
            bindings: Action::ALL
                .into_iter()
                .map(|action| (action, Chord::parse(action.default_chord()).ok()))
                .collect(),
        }
    }

    /// The defaults with the overrides of `text` applied, and one message per bad line.
    pub fn with_overrides(text: &str) -> (Keymap, Vec<String>) {
        let mut keymap = Keymap::defaults();
        let mut problems = Vec::new();
        for (index, line) in text.lines().enumerate() {
            let number = index + 1;
            let line = line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let Some((name, value)) = line.split_once('=') else {
                problems.push(format!("line {number}: expected `action = \"keys\"`"));
                continue;
            };
            let Some(action) = Action::from_name(name.trim()) else {
                problems.push(format!("line {number}: unknown action {:?}", name.trim()));
                continue;
            };
            let value = value.trim().trim_matches('"');
            let chord = if value.is_empty() {
                None
            } else {
                match Chord::parse(value) {
                    Ok(chord) => Some(chord),
                    Err(e) => {
                        problems.push(format!("line {number}: {value:?}: {e}"));
                        continue;
                    }
                }
            };
            if let Some(chord) = &chord
                && let Some(owner) = keymap.owner_of(chord, action)
            {
                problems.push(format!(
                    "line {number}: {} is already used by {}",
                    chord.describe(),
                    owner.name()
                ));
                continue;
            }
            keymap.set(action, chord);
        }
        (keymap, problems)
    }

    fn owner_of(&self, chord: &Chord, except: Action) -> Option<Action> {
        self.bindings
            .iter()
            .find(|(action, bound)| *action != except && bound.as_ref() == Some(chord))
            .map(|(action, _)| *action)
    }

    fn set(&mut self, action: Action, chord: Option<Chord>) {
        if let Some(slot) = self.bindings.iter_mut().find(|(a, _)| *a == action) {
            slot.1 = chord;
        }
    }

    pub fn lookup(&self, name: &str, control: bool, alt: bool, shift: bool) -> Option<Action> {
        self.bindings
            .iter()
            .find(|(_, chord)| {
                chord
                    .as_ref()
                    .is_some_and(|c| c.matches(name, control, alt, shift))
            })
            .map(|(action, _)| *action)
    }

    pub fn chord_of(&self, action: Action) -> Option<&Chord> {
        self.bindings
            .iter()
            .find(|(a, _)| *a == action)
            .and_then(|(_, chord)| chord.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_default_parses_and_no_two_collide() {
        let keymap = Keymap::defaults();
        for action in Action::ALL {
            let Some(chord) = keymap.chord_of(action) else {
                panic!("{} has no default", action.name());
            };
            assert_eq!(
                keymap.owner_of(chord, action),
                None,
                "{} collides",
                action.name()
            );
        }
    }

    #[test]
    fn lookup_needs_the_exact_modifiers() {
        let keymap = Keymap::defaults();
        assert_eq!(
            keymap.lookup("d", true, false, true),
            Some(Action::SplitRight)
        );
        assert_eq!(
            keymap.lookup("d", true, false, false),
            None,
            "plain ctrl+d is EOF"
        );
        assert_eq!(
            keymap.lookup("tab", true, false, false),
            Some(Action::NextTab)
        );
        assert_eq!(
            keymap.lookup("tab", true, false, true),
            Some(Action::PreviousTab)
        );
        assert_eq!(
            keymap.lookup("left", false, true, false),
            Some(Action::FocusLeft)
        );
    }

    #[test]
    fn overrides_replace_remove_and_report_mistakes() {
        let text = "
            # my setup
            split_right = \"ctrl-alt-r\"
            close_pane = \"\"
            new_tab = \"ctrl-shift-w\"
            bogus = \"ctrl-x\"
            split_down = \"hyper-x\"
            split_down2
        ";
        let (keymap, problems) = Keymap::with_overrides(text);
        assert_eq!(
            keymap.lookup("r", true, true, false),
            Some(Action::SplitRight)
        );
        assert_eq!(
            keymap.lookup("d", true, false, true),
            None,
            "the old chord is free"
        );
        assert_eq!(keymap.chord_of(Action::ClosePane), None, "removed shortcut");
        assert_eq!(keymap.lookup("w", true, false, true), Some(Action::NewTab));
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(problems.iter().any(|p| p.contains("unknown action")));
        assert!(problems.iter().any(|p| p.contains("unknown modifier")));
        assert!(problems.iter().any(|p| p.contains("expected `action")));
        // The bad split_down line left its default in place.
        assert_eq!(
            keymap.lookup("e", true, false, true),
            Some(Action::SplitDown)
        );
    }

    #[test]
    fn a_chord_owned_by_another_action_is_refused() {
        let (keymap, problems) = Keymap::with_overrides("palette = \"ctrl-shift-d\"");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("already used by split_right"));
        assert_eq!(keymap.lookup("p", true, false, true), Some(Action::Palette));
    }

    #[test]
    fn shortcuts_must_not_steal_plain_typing() {
        assert!(Chord::parse("d").is_err());
        assert!(Chord::parse("shift-d").is_err());
        assert!(Chord::parse("").is_err());
        assert_eq!(
            Chord::parse("Ctrl-Shift-Minus").map(|c| c.name),
            Ok("-".to_owned())
        );
        assert_eq!(
            Chord::parse("ctrl-shift-d").map(|c| c.describe()),
            Ok("Ctrl+Shift+D".to_owned())
        );
        assert_eq!(
            Chord::parse("f11").map(|c| c.describe()),
            Ok("F11".to_owned())
        );
        assert!(Chord::parse("f0").is_err());
        assert!(Chord::parse("f25").is_err());
        assert!(Chord::parse("f").is_err());
    }

    #[test]
    fn toggle_fullscreen_defaults_to_f11_and_can_be_disabled() {
        let defaults = Keymap::defaults();
        assert_eq!(
            defaults.lookup("f11", false, false, false),
            Some(Action::ToggleFullscreen)
        );
        assert_eq!(defaults.lookup("f11", false, false, true), None);

        let (disabled, problems) = Keymap::with_overrides("toggle_fullscreen = \"\"");
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(disabled.lookup("f11", false, false, false), None);
    }
}
