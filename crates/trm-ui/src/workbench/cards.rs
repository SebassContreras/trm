//! Pure card model for the Agents dock panel: builds collapsible card data for
//! the agents (`claude`, `agy`) running in the active tab only.

use alacritty_terminal::{
    grid::Dimensions as _,
    index::{Column, Line, Point},
};
use trm_proto::{AgentKind, AgentStatus, AgentStatusLine, PaneGitInfo, SessionId};

use crate::client::Model;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCard {
    pub session: SessionId,
    pub agent: AgentKind,
    pub status: AgentStatus,
    pub pane_name: String,
    pub cwd: String,
    pub tail_lines: Vec<String>,
    pub status_line: Option<AgentStatusLine>,
    /// Live daemon-computed git/worktree summary (independent of agent statusline hooks).
    pub git: Option<PaneGitInfo>,
}

pub fn status_label(status: AgentStatus) -> &'static str {
    match status {
        AgentStatus::WaitingApproval => "Waiting approval",
        AgentStatus::Working => "Working",
        AgentStatus::Done => "Done",
        AgentStatus::Idle => "Idle",
    }
}

fn urgency_rank(status: AgentStatus) -> u8 {
    match status {
        AgentStatus::WaitingApproval => 0,
        AgentStatus::Working => 1,
        AgentStatus::Done => 2,
        AgentStatus::Idle => 3,
    }
}

/// Returns the last `limit` non-empty trimmed lines from a pane's terminal screen.
fn screen_tail(pane: &crate::client::PaneView, limit: usize) -> Vec<String> {
    let rows = pane.term.grid().screen_lines();
    let cols = pane.term.grid().columns();
    let mut lines = Vec::new();
    for row in (0..rows).rev() {
        let mut line = String::with_capacity(cols);
        for col in 0..cols {
            let cell = &pane.term.grid()[Point::new(Line(row as i32), Column(col))];
            line.push(cell.c);
        }
        let trimmed = line.trim_end().to_owned();
        if !trimmed.is_empty() {
            lines.push(trimmed);
            if lines.len() >= limit {
                break;
            }
        }
    }
    lines.reverse();
    lines
}

/// Builds the ordered list of agent cards for `model.active_tab` only.
/// Plain shells (panes without an `agents` entry) are excluded.
pub fn cards_for_tab(model: &Model) -> Vec<AgentCard> {
    let Some(tab) = model.active_tab_info() else {
        return Vec::new();
    };
    let cwd = model
        .projects
        .iter()
        .find(|p| p.id == tab.project)
        .map(|p| p.root.clone())
        .unwrap_or_default();

    let pane_ids: Vec<SessionId> = match &tab.layout {
        Some(layout) => layout.panes(),
        None => model
            .panes
            .values()
            .filter(|p| p.info.tab == tab.id)
            .map(|p| p.info.id)
            .collect(),
    };

    let mut cards: Vec<AgentCard> = pane_ids
        .into_iter()
        .filter_map(|session| {
            let (agent, status) = *model.agents.get(&session)?;
            let pane = model.panes.get(&session)?;
            Some(AgentCard {
                session,
                agent,
                status,
                pane_name: pane.info.name.clone(),
                cwd: cwd.clone(),
                tail_lines: screen_tail(pane, 4),
                status_line: model.status_lines.get(&session).cloned(),
                git: model.pane_git.get(&session).cloned(),
            })
        })
        .collect();

    cards.sort_by_key(|c| (urgency_rank(c.status), c.session.0));
    cards
}

#[cfg(test)]
mod tests {
    use trm_proto::{Layout, PaneInfo, ProjectId, ProjectInfo, TabId, TabInfo};

    use super::*;
    use crate::client::PaneView;

    fn make_pane(id: u64, tab: u64, name: &str) -> PaneView {
        PaneView::for_test(
            PaneInfo {
                id: SessionId(id),
                tab: TabId(tab),
                name: name.to_owned(),
                running: true,
                pinned_cells: None,
            },
            80,
            24,
        )
    }

    #[test]
    fn cards_for_tab_filters_to_active_tab_excludes_shells_and_orders_by_urgency() {
        let mut model = Model::new_for_test();
        model.projects.push(ProjectInfo {
            id: ProjectId(1),
            name: "trm".to_owned(),
            root: "/home/u/trm".to_owned(),
        });
        model.tabs.push(TabInfo {
            id: TabId(10),
            project: ProjectId(1),
            title: "main".to_owned(),
            layout: Some(Layout::Pane(SessionId(1))),
        });
        model.tabs.push(TabInfo {
            id: TabId(20),
            project: ProjectId(1),
            title: "other".to_owned(),
            layout: Some(Layout::Pane(SessionId(4))),
        });
        model.active_tab = Some(TabId(10));

        // Pane 1: Idle Claude, Pane 2: plain shell, Pane 3: WaitingApproval Agy, Pane 4: other tab.
        model.panes.insert(SessionId(1), make_pane(1, 10, "claude-1"));
        model.panes.insert(SessionId(2), make_pane(2, 10, "bash"));
        model.panes.insert(SessionId(3), make_pane(3, 10, "agy-1"));
        model.panes.insert(SessionId(4), make_pane(4, 20, "claude-other"));

        // Put all 3 active-tab panes in the layout.
        model.tabs[0].layout = Some(Layout::Split {
            axis: trm_proto::SplitAxis::Horizontal,
            ratio: 500,
            first: Box::new(Layout::Pane(SessionId(1))),
            second: Box::new(Layout::Split {
                axis: trm_proto::SplitAxis::Vertical,
                ratio: 500,
                first: Box::new(Layout::Pane(SessionId(2))),
                second: Box::new(Layout::Pane(SessionId(3))),
            }),
        });

        model
            .agents
            .insert(SessionId(1), (AgentKind::Claude, AgentStatus::Idle));
        model
            .agents
            .insert(SessionId(3), (AgentKind::Agy, AgentStatus::WaitingApproval));
        model
            .agents
            .insert(SessionId(4), (AgentKind::Claude, AgentStatus::Working));

        let cards = cards_for_tab(&model);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].session, SessionId(3));
        assert_eq!(cards[0].status, AgentStatus::WaitingApproval);
        assert_eq!(cards[1].session, SessionId(1));
        assert_eq!(cards[1].status, AgentStatus::Idle);
    }

    #[test]
    fn tab_without_agents_returns_empty_list() {
        let mut model = Model::new_for_test();
        model.tabs.push(TabInfo {
            id: TabId(10),
            project: ProjectId(1),
            title: "main".to_owned(),
            layout: Some(Layout::Pane(SessionId(1))),
        });
        model.active_tab = Some(TabId(10));
        model.panes.insert(SessionId(1), make_pane(1, 10, "bash"));
        assert!(cards_for_tab(&model).is_empty());
    }
}
