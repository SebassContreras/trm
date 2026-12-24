//! Finds what a selector names. Every kind of thing takes the same ones: a numeric id, a name,
//! `project/name`, or `@self` for what belongs to the pane the command runs in.

use clap::Args;
use trm_proto::{
    ClientMessage, CronJobInfo, PaneInfo, ProjectId, ProjectInfo, ServerMessage, SessionId, TabInfo,
};

use crate::{Conn, CtlError, answer};

pub const SELF: &str = "@self";

/// The project a command works on.
#[derive(Args)]
pub struct InProject {
    /// Project to use.
    #[arg(long, value_name = "PROJECT", default_value = SELF)]
    pub project: String,
}

impl Conn {
    pub fn workspace(&mut self) -> Result<Workspace, CtlError> {
        Ok(Workspace {
            projects: self.request(
                &ClientMessage::ListProjects,
                answer!(ServerMessage::Projects { projects } => projects),
            )?,
            tabs: self.request(
                &ClientMessage::ListTabs,
                answer!(ServerMessage::Tabs { tabs } => tabs),
            )?,
            panes: self.request(
                &ClientMessage::ListPanes,
                answer!(ServerMessage::Panes { panes } => panes),
            )?,
            own_pane: std::env::var("TRM_PANE_ID")
                .ok()
                .and_then(|id| id.parse().ok())
                .map(SessionId),
        })
    }

    /// The pane a selector names.
    pub fn resolve(&mut self, selector: &str) -> Result<Located, CtlError> {
        self.workspace()?.pane(selector)
    }

    /// The same, for commands that need its shell. The daemon would start a stopped one to answer
    /// them, and resume the agent in it, which nobody asked for.
    pub fn resolve_running(&mut self, selector: &str) -> Result<Located, CtlError> {
        let found = self.resolve(selector)?;
        if found.pane.running {
            Ok(found)
        } else {
            Err(CtlError::NotRunning(found.pane.id.0))
        }
    }
}

/// The open projects with their tabs and panes.
pub struct Workspace {
    pub projects: Vec<ProjectInfo>,
    pub tabs: Vec<TabInfo>,
    pub panes: Vec<PaneInfo>,
    /// The pane this command runs in.
    own_pane: Option<SessionId>,
}

/// A pane together with the tab and the project that own it.
#[derive(Debug, Clone)]
pub struct Located {
    pub pane: PaneInfo,
    pub tab: Option<TabInfo>,
    pub project: Option<ProjectInfo>,
}

impl Located {
    pub fn project_name(&self) -> &str {
        self.project.as_ref().map_or("", |p| p.name.as_str())
    }

    pub fn tab_title(&self) -> &str {
        self.tab.as_ref().map_or("", |t| t.title.as_str())
    }
}

impl Workspace {
    pub fn located(&self) -> impl Iterator<Item = Located> {
        self.panes.iter().map(|pane| {
            let tab = self.tabs.iter().find(|tab| tab.id == pane.tab);
            let project = tab.and_then(|tab| self.projects.iter().find(|p| p.id == tab.project));
            Located {
                pane: pane.clone(),
                tab: tab.cloned(),
                project: project.cloned(),
            }
        })
    }

    /// Empty for a project that is not open.
    pub fn project_name(&self, id: ProjectId) -> &str {
        self.projects
            .iter()
            .find(|p| p.id == id)
            .map_or("", |p| p.name.as_str())
    }

    pub fn tabs_of(&self, project: ProjectId) -> impl Iterator<Item = &TabInfo> {
        self.tabs.iter().filter(move |tab| tab.project == project)
    }

    pub fn panes_of(&self, project: ProjectId) -> usize {
        self.located()
            .filter(|l| l.project.as_ref().is_some_and(|p| p.id == project))
            .count()
    }

    pub fn pane(&self, selector: &str) -> Result<Located, CtlError> {
        if selector == SELF {
            return self.own_pane();
        }
        let all: Vec<Located> = self.located().collect();
        pick("pane", &all, selector, |l| Label {
            id: l.pane.id.0,
            project: l.project_name(),
            name: &l.pane.name,
        })
        .cloned()
    }

    pub fn tab(&self, selector: &str) -> Result<TabInfo, CtlError> {
        if selector == SELF {
            return self.own_pane()?.tab.ok_or_else(|| not_found("tab", SELF));
        }
        pick("tab", &self.tabs, selector, |tab| Label {
            id: tab.id.0,
            project: self.project_name(tab.project),
            name: &tab.title,
        })
        .cloned()
    }

    pub fn project(&self, selector: &str) -> Result<ProjectInfo, CtlError> {
        if selector == SELF {
            let own = self.own_pane()?;
            return own.project.ok_or_else(|| not_found("project", SELF));
        }
        pick("project", &self.projects, selector, |project| Label {
            id: project.id.0,
            project: "",
            name: &project.name,
        })
        .cloned()
    }

    pub fn job<'a>(
        &'a self,
        jobs: &'a [CronJobInfo],
        selector: &str,
    ) -> Result<&'a CronJobInfo, CtlError> {
        pick("cron job", jobs, selector, |job| Label {
            id: job.id.0,
            project: job.project.map_or("", |id| self.project_name(id)),
            name: &job.name,
        })
    }

    fn own_pane(&self) -> Result<Located, CtlError> {
        let id = self
            .own_pane
            .ok_or_else(|| CtlError::Usage("@self only works inside a trm pane".to_owned()))?;
        self.located()
            .find(|l| l.pane.id == id)
            .ok_or_else(|| not_found("pane", SELF))
    }
}

/// What a selector is compared with.
struct Label<'a> {
    id: u64,
    /// Empty if it belongs to none.
    project: &'a str,
    name: &'a str,
}

impl Label<'_> {
    fn qualified(&self) -> String {
        if self.project.is_empty() {
            self.name.to_owned()
        } else {
            format!("{}/{}", self.project, self.name)
        }
    }
}

fn not_found(kind: &'static str, selector: &str) -> CtlError {
    CtlError::NotFound {
        kind,
        selector: selector.to_owned(),
    }
}

/// Resolves a numeric id, `name` or `project/name` among `all`.
fn pick<'a, T>(
    kind: &'static str,
    all: &'a [T],
    selector: &str,
    label: impl Fn(&'a T) -> Label<'a>,
) -> Result<&'a T, CtlError> {
    if let Ok(id) = selector.parse::<u64>() {
        return all
            .iter()
            .find(|item| label(item).id == id)
            .ok_or_else(|| not_found(kind, selector));
    }
    let matches: Vec<&T> = all
        .iter()
        .filter(|item| {
            let label = label(item);
            label.name == selector || label.qualified() == selector
        })
        .collect();
    match matches.as_slice() {
        [] => Err(not_found(kind, selector)),
        [one] => Ok(one),
        many => Err(CtlError::Ambiguous {
            kind,
            selector: selector.to_owned(),
            candidates: many
                .iter()
                .map(|item| {
                    let label = label(item);
                    format!("{} = {}", label.id, label.qualified())
                })
                .collect::<Vec<_>>()
                .join(", "),
        }),
    }
}

#[cfg(test)]
mod tests {
    use trm_proto::TabId;

    use super::*;

    /// Projects `a` and `b`, each with a tab `main`: panes 1 and 3 in `a`, 2 in `b`.
    fn workspace(own_pane: Option<u64>) -> Workspace {
        let project = |id, name: &str| ProjectInfo {
            id: ProjectId(id),
            name: name.to_owned(),
            root: "/".to_owned(),
        };
        let tab = |id, project| TabInfo {
            id: TabId(id),
            project: ProjectId(project),
            title: "main".to_owned(),
            layout: None,
        };
        let pane = |id, tab, name: &str| PaneInfo {
            id: SessionId(id),
            tab: TabId(tab),
            name: name.to_owned(),
            running: true,
            pinned_cells: None,
        };
        Workspace {
            projects: vec![project(1, "a"), project(2, "b")],
            tabs: vec![tab(1, 1), tab(2, 2)],
            panes: vec![
                pane(1, 1, "shell"),
                pane(2, 2, "shell"),
                pane(3, 1, "build"),
            ],
            own_pane: own_pane.map(SessionId),
        }
    }

    fn found(selector: &str, own: Option<u64>) -> Result<u64, CtlError> {
        workspace(own).pane(selector).map(|l| l.pane.id.0)
    }

    #[test]
    fn selectors_resolve_by_id_name_project_and_self() -> Result<(), CtlError> {
        assert_eq!(found("2", None)?, 2);
        assert_eq!(found("build", None)?, 3);
        assert_eq!(found("b/shell", None)?, 2);
        assert_eq!(found("@self", Some(3))?, 3);
        Ok(())
    }

    #[test]
    fn tabs_and_projects_take_the_same_selectors() -> Result<(), CtlError> {
        let ws = workspace(Some(2));
        assert_eq!(ws.tab("a/main")?.id, TabId(1));
        assert_eq!(ws.tab("@self")?.id, TabId(2));
        assert!(matches!(ws.tab("main"), Err(CtlError::Ambiguous { .. })));
        assert_eq!(ws.project("a")?.id, ProjectId(1));
        assert_eq!(ws.project("2")?.id, ProjectId(2));
        assert_eq!(ws.project("@self")?.id, ProjectId(2));
        Ok(())
    }

    #[test]
    fn bad_selectors_are_typed_errors() {
        assert!(matches!(found("9", None), Err(CtlError::NotFound { .. })));
        assert!(matches!(
            found("nope", None),
            Err(CtlError::NotFound { .. })
        ));
        assert!(matches!(
            found("shell", None),
            Err(CtlError::Ambiguous { .. })
        ));
        assert!(matches!(found("@self", None), Err(CtlError::Usage(_))));
        assert_eq!(not_found("pane", "x").exit_code(), 3);
        assert_eq!(CtlError::Timeout.exit_code(), 4);
    }
}
