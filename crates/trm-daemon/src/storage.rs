//! SQLite persistence of the workspace: projects, tabs, panes and each tab's layout tree.
//!
//! Live PTYs are not stored; only the identity and arrangement that let a restarted daemon
//! rebuild the workspace. A pane's id is its `SessionId`.

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use trm_proto::{
    Layout, Placement, ProjectId, ProjectInfo, ProtocolError, SessionId, SplitAxis, TabId, TabInfo,
};

use crate::error::StoreError;

const SCHEMA_VERSION: i64 = 9;

const MIGRATION_1: &str = "
    CREATE TABLE projects (
        id   INTEGER PRIMARY KEY,
        name TEXT NOT NULL,
        root TEXT NOT NULL
    );
    CREATE TABLE tabs (
        id         INTEGER PRIMARY KEY,
        project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        title      TEXT NOT NULL,
        layout     BLOB
    );
    CREATE TABLE panes (
        id     INTEGER PRIMARY KEY,
        tab_id INTEGER NOT NULL REFERENCES tabs(id) ON DELETE CASCADE,
        name   TEXT NOT NULL
    );
";

const MIGRATION_2: &str = "
    CREATE TABLE cron_jobs (
        id         INTEGER PRIMARY KEY,
        project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        name       TEXT NOT NULL,
        schedule   TEXT NOT NULL,
        command    TEXT NOT NULL,
        mode       INTEGER NOT NULL,
        enabled    INTEGER NOT NULL,
        next_run   INTEGER
    );
    CREATE TABLE cron_runs (
        id        INTEGER PRIMARY KEY,
        job_id    INTEGER NOT NULL REFERENCES cron_jobs(id) ON DELETE CASCADE,
        started   INTEGER NOT NULL,
        finished  INTEGER,
        status    INTEGER NOT NULL,
        exit_code INTEGER,
        summary   TEXT NOT NULL DEFAULT '',
        pane_id   INTEGER
    );
    CREATE INDEX cron_runs_by_job ON cron_runs(job_id, id);
";

const MIGRATION_3: &str = "
    CREATE TABLE settings (
        key   TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );
";

const MIGRATION_4: &str = "
    ALTER TABLE panes ADD COLUMN command BLOB;
";

const MIGRATION_5: &str = "
    ALTER TABLE projects ADD COLUMN closed INTEGER NOT NULL DEFAULT 0;
";

const MIGRATION_7: &str = "
    ALTER TABLE panes ADD COLUMN pinned_cells INTEGER;
";

const MIGRATION_8: &str = "
    ALTER TABLE panes ADD COLUMN cwd TEXT;
";

const MIGRATION_9: &str = "
    ALTER TABLE cron_runs ADD COLUMN run_dir TEXT;
    ALTER TABLE cron_runs ADD COLUMN artifact_count INTEGER NOT NULL DEFAULT 0;
";

const DEFAULT_PROJECT: &str = "default";
const DEFAULT_TAB: &str = "main";

/// What the daemon needs to start a pane's shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneRecord {
    pub id: SessionId,
    pub tab: TabId,
    pub name: String,
    /// Working directory: the root of the pane's project.
    pub root: String,
    /// Launched command argv (`None` = plain interactive login shell).
    pub command: Option<Vec<String>>,
    /// Fixed size in cells along the parent split's axis, if pinned.
    pub pinned_cells: Option<u16>,
}

pub struct Store {
    conn: Mutex<Connection>,
    /// The highest pane id given out since the daemon started. SQLite reuses the id of a
    /// deleted last row, and late news about a closed pane must never hit a new one.
    last_pane: AtomicU64,
}

impl Store {
    /// Opens or creates the database at `path`, readable only by the current user.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let conn = Connection::open(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|source| {
            StoreError::Io {
                path: path.to_path_buf(),
                source,
            }
        })?;
        Self::init_at(conn, Some(path))
    }

    #[cfg(test)]
    fn init(conn: Connection) -> Result<Self, StoreError> {
        Self::init_at(conn, None)
    }

    fn init_at(conn: Connection, db_path: Option<&Path>) -> Result<Self, StoreError> {
        // Cascading deletes rely on this; SQLite leaves it off by default.
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(StoreError::NewerSchema {
                found: version,
                supported: SCHEMA_VERSION,
            });
        }
        if version < 1 {
            conn.execute_batch(&format!(
                "BEGIN; {MIGRATION_1} PRAGMA user_version = 1; COMMIT;"
            ))?;
        }
        if version < 2 {
            conn.execute_batch(&format!(
                "BEGIN; {MIGRATION_2} PRAGMA user_version = 2; COMMIT;"
            ))?;
        }
        if version < 3 {
            conn.execute_batch(&format!(
                "BEGIN; {MIGRATION_3} PRAGMA user_version = 3; COMMIT;"
            ))?;
        }
        if version < 4 {
            conn.execute_batch(&format!(
                "BEGIN; {MIGRATION_4} PRAGMA user_version = 4; COMMIT;"
            ))?;
        }
        if version < 5 {
            conn.execute_batch(&format!(
                "BEGIN; {MIGRATION_5} PRAGMA user_version = 5; COMMIT;"
            ))?;
        }
        if version < 6 {
            if let Some(path) = db_path
                && version > 0
            {
                backup_before_v6(&conn, path)?;
            }
            migrate_to_v6(&conn)?;
        }
        if version < 7 {
            conn.execute_batch(&format!(
                "BEGIN; {MIGRATION_7} PRAGMA user_version = 7; COMMIT;"
            ))?;
        }
        if version < 8 {
            conn.execute_batch(&format!(
                "BEGIN; {MIGRATION_8} PRAGMA user_version = 8; COMMIT;"
            ))?;
        }
        if version < 9 {
            conn.execute_batch(&format!(
                "BEGIN; {MIGRATION_9} PRAGMA user_version = 9; COMMIT;"
            ))?;
        }
        forget_closed_panes(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            last_pane: AtomicU64::new(0),
        })
    }

    /// A stored setting, if it was ever set.
    pub fn setting(&self, key: &str) -> Result<Option<String>, StoreError> {
        Ok(self
            .conn()
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), StoreError> {
        self.conn().execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [key, value],
        )?;
        Ok(())
    }

    pub fn delete_setting(&self, key: &str) -> Result<(), StoreError> {
        self.conn()
            .execute("DELETE FROM settings WHERE key = ?1", [key])?;
        Ok(())
    }

    pub fn project_exists(&self, id: ProjectId) -> Result<bool, StoreError> {
        let Ok(id) = i64::try_from(id.0) else {
            return Ok(false);
        };
        Ok(self
            .conn()
            .query_row("SELECT 1 FROM projects WHERE id = ?1", [id], |_| Ok(()))
            .optional()?
            .is_some())
    }

    #[cfg(test)]
    pub(crate) fn in_memory() -> Result<Self, StoreError> {
        Self::init(Connection::open_in_memory()?)
    }

    pub(crate) fn conn(&self) -> MutexGuard<'_, Connection> {
        // A panic in another request must not make the whole workspace unusable.
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn create_project(&self, name: &str, root: &str) -> Result<ProjectInfo, StoreError> {
        self.open_or_create_project(name, root).map(|(p, _)| p)
    }

    /// Creates a project, or reopens a previously closed project at the same canonical root.
    /// Returns `(project, reopened)`.
    pub fn open_or_create_project(
        &self,
        name: &str,
        root: &str,
    ) -> Result<(ProjectInfo, bool), StoreError> {
        let canonical = canonical_root(root);
        let conn = self.conn();
        let mut statement = conn.prepare("SELECT id, name, root, closed FROM projects")?;
        let existing = statement.query_map([], |row| {
            Ok((
                uid(row, 0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)? != 0,
            ))
        })?;
        let mut reopen_id: Option<u64> = None;
        for row in existing {
            let (existing_id, existing_name, existing_root, closed) = row?;
            if canonical_root(&existing_root) == canonical {
                if !closed {
                    return Err(StoreError::DuplicateProject(existing_name));
                }
                reopen_id = Some(existing_id);
                break;
            }
        }
        drop(statement);
        if let Some(id) = reopen_id {
            conn.execute(
                "UPDATE projects SET closed = 0, name = ?1 WHERE id = ?2",
                params![name, sql(id)],
            )?;
            return Ok((
                ProjectInfo {
                    id: ProjectId(id),
                    name: name.to_owned(),
                    root: canonical,
                },
                true,
            ));
        }
        conn.execute(
            "INSERT INTO projects (name, root, closed) VALUES (?1, ?2, 0)",
            params![name, canonical],
        )?;
        Ok((
            ProjectInfo {
                id: ProjectId(row_id(conn.last_insert_rowid())),
                name: name.to_owned(),
                root: canonical,
            },
            false,
        ))
    }

    pub fn projects(&self) -> Result<Vec<ProjectInfo>, StoreError> {
        let conn = self.conn();
        let mut statement =
            conn.prepare("SELECT id, name, root FROM projects WHERE closed = 0 ORDER BY id")?;
        let rows = statement.query_map([], |row| {
            Ok(ProjectInfo {
                id: ProjectId(uid(row, 0)?),
                name: row.get(1)?,
                root: row.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// All projects in the database, including closed ones: `(info, closed)`.
    pub fn all_projects(&self) -> Result<Vec<(ProjectInfo, bool)>, StoreError> {
        let conn = self.conn();
        let mut statement =
            conn.prepare("SELECT id, name, root, closed FROM projects ORDER BY id")?;
        let rows = statement.query_map([], |row| {
            Ok((
                ProjectInfo {
                    id: ProjectId(uid(row, 0)?),
                    name: row.get(1)?,
                    root: row.get(2)?,
                },
                row.get::<_, i64>(3)? != 0,
            ))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn project_record(&self, id: ProjectId) -> Result<Option<(ProjectInfo, bool)>, StoreError> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT id, name, root, closed FROM projects WHERE id = ?1",
                [sql(id.0)],
                |row| {
                    Ok((
                        ProjectInfo {
                            id: ProjectId(uid(row, 0)?),
                            name: row.get(1)?,
                            root: row.get(2)?,
                        },
                        row.get::<_, i64>(3)? != 0,
                    ))
                },
            )
            .optional()?)
    }

    pub fn close_project(&self, id: ProjectId) -> Result<(), StoreError> {
        let changed = self
            .conn()
            .execute("UPDATE projects SET closed = 1 WHERE id = ?1", [sql(id.0)])?;
        if changed == 0 {
            return Err(StoreError::UnknownProject(id));
        }
        Ok(())
    }

    pub fn remove_project(&self, id: ProjectId) -> Result<(), StoreError> {
        let conn = self.conn();
        let changed = conn.execute("DELETE FROM projects WHERE id = ?1", [sql(id.0)])?;
        if changed == 0 {
            return Err(StoreError::UnknownProject(id));
        }
        conn.execute(
            "DELETE FROM settings WHERE key IN (?1, ?2)",
            params![
                format!("workbench.project.{}", id.0),
                format!("template.project.{}", id.0),
            ],
        )?;
        Ok(())
    }

    pub fn project_tab_count(&self, id: ProjectId) -> Result<usize, StoreError> {
        let count: i64 = self.conn().query_row(
            "SELECT COUNT(*) FROM tabs WHERE project_id = ?1",
            [sql(id.0)],
            |row| row.get(0),
        )?;
        Ok(usize::try_from(count.max(0)).unwrap_or(0))
    }

    pub fn project_pane_ids(&self, id: ProjectId) -> Result<Vec<SessionId>, StoreError> {
        let conn = self.conn();
        let mut statement = conn.prepare(
            "SELECT panes.id FROM panes
             JOIN tabs ON tabs.id = panes.tab_id
             WHERE tabs.project_id = ?1
             ORDER BY panes.id",
        )?;
        let rows = statement.query_map([sql(id.0)], |row| Ok(SessionId(uid(row, 0)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn create_tab(&self, project: ProjectId, title: &str) -> Result<TabInfo, StoreError> {
        let conn = self.conn();
        let known: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1)",
            [sql(project.0)],
            |row| row.get(0),
        )?;
        if !known {
            return Err(StoreError::UnknownProject(project));
        }
        conn.execute(
            "INSERT INTO tabs (project_id, title) VALUES (?1, ?2)",
            params![sql(project.0), title],
        )?;
        Ok(TabInfo {
            id: TabId(row_id(conn.last_insert_rowid())),
            project,
            title: title.to_owned(),
            layout: None,
        })
    }

    pub fn rename_tab(&self, tab: TabId, title: &str) -> Result<TabInfo, StoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let (mut info, _) = load_tab(&tx, tab)?;
        tx.execute(
            "UPDATE tabs SET title = ?1 WHERE id = ?2",
            params![title, sql(tab.0)],
        )?;
        tx.commit()?;
        info.title = title.to_owned();
        Ok(info)
    }

    pub fn tabs(&self) -> Result<Vec<TabInfo>, StoreError> {
        let conn = self.conn();
        let mut statement = conn.prepare(
            "SELECT tabs.id, tabs.project_id, tabs.title, tabs.layout
             FROM tabs
             JOIN projects ON projects.id = tabs.project_id
             WHERE projects.closed = 0
             ORDER BY tabs.id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                uid(row, 0)?,
                uid(row, 1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<Vec<u8>>>(3)?,
            ))
        })?;
        rows.map(|row| {
            let (id, project, title, layout) = row?;
            Ok(TabInfo {
                id: TabId(id),
                project: ProjectId(project),
                title,
                layout: layout
                    .map(|bytes| postcard::from_bytes(&bytes))
                    .transpose()?,
            })
        })
        .collect()
    }

    /// The project that owns `tab`.
    pub fn project_of_tab(&self, tab: TabId) -> Result<Option<ProjectInfo>, StoreError> {
        let project = self
            .tabs()?
            .into_iter()
            .find(|t| t.id == tab)
            .map(|t| t.project);
        let Some(project) = project else {
            return Ok(None);
        };
        Ok(self.projects()?.into_iter().find(|p| p.id == project))
    }

    pub fn panes(&self) -> Result<Vec<PaneRecord>, StoreError> {
        let conn = self.conn();
        let mut statement = conn.prepare(
            "SELECT panes.id, panes.tab_id, panes.name, COALESCE(panes.cwd, projects.root), panes.command, panes.pinned_cells
             FROM panes
             JOIN tabs ON tabs.id = panes.tab_id
             JOIN projects ON projects.id = tabs.project_id
             WHERE projects.closed = 0
             ORDER BY panes.id",
        )?;
        let rows = statement.query_map([], pane_record)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn pane(&self, id: SessionId) -> Result<Option<PaneRecord>, StoreError> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT panes.id, panes.tab_id, panes.name, COALESCE(panes.cwd, projects.root), panes.command, panes.pinned_cells
                 FROM panes
                 JOIN tabs ON tabs.id = panes.tab_id
                 JOIN projects ON projects.id = tabs.project_id
                 WHERE panes.id = ?1",
                [sql(id.0)],
                pane_record,
            )
            .optional()?)
    }

    /// Adds a pane to `tab` and to its layout, atomically.
    /// Captures all tabs, layouts, pane names, and (optionally) commands of `project`.
    pub fn capture_project_template(
        &self,
        project: ProjectId,
        include_commands: bool,
    ) -> Result<trm_proto::WorkspaceTemplate, StoreError> {
        let Some((_info, closed)) = self.project_record(project)? else {
            return Err(StoreError::UnknownProject(project));
        };
        if closed {
            return Err(StoreError::UnknownProject(project));
        }
        let tabs: Vec<TabInfo> = self
            .tabs()?
            .into_iter()
            .filter(|t| t.project == project)
            .collect();
        let panes_by_id: std::collections::HashMap<SessionId, PaneRecord> = self
            .panes()?
            .into_iter()
            .map(|p| (p.id, p))
            .collect();

        fn build_layout_template(
            layout: &Layout,
            panes: &std::collections::HashMap<SessionId, PaneRecord>,
            include_commands: bool,
        ) -> trm_proto::LayoutTemplate {
            match layout {
                Layout::Pane(id) => {
                    let (name, command) = panes.get(id).map_or_else(
                        || (format!("pane-{}", id.0), None),
                        |p| {
                            (
                                p.name.clone(),
                                if include_commands {
                                    p.command.clone()
                                } else {
                                    None
                                },
                            )
                        },
                    );
                    trm_proto::LayoutTemplate::Pane(trm_proto::TemplatePane { name, command })
                }
                Layout::Split {
                    axis,
                    ratio,
                    first,
                    second,
                } => trm_proto::LayoutTemplate::Split {
                    axis: *axis,
                    ratio: *ratio,
                    first: Box::new(build_layout_template(first, panes, include_commands)),
                    second: Box::new(build_layout_template(second, panes, include_commands)),
                },
            }
        }

        let mut tab_templates = Vec::new();
        for tab in tabs {
            if let Some(layout) = &tab.layout {
                tab_templates.push(trm_proto::TabTemplate {
                    title: tab.title,
                    layout: build_layout_template(layout, &panes_by_id, include_commands),
                });
            }
        }
        Ok(trm_proto::WorkspaceTemplate {
            tabs: tab_templates,
        })
    }

    /// Creates all tabs, panes, and layouts from `template` in a single SQLite transaction
    /// without touching existing tabs of `project`.
    pub fn apply_template(
        &self,
        project: ProjectId,
        template: &trm_proto::WorkspaceTemplate,
    ) -> Result<(Vec<TabInfo>, Vec<PaneRecord>), StoreError> {
        let Some((info, closed)) = self.project_record(project)? else {
            return Err(StoreError::UnknownProject(project));
        };
        if closed {
            return Err(StoreError::UnknownProject(project));
        }

        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let highest = tx.query_row("SELECT COALESCE(MAX(id), 0) FROM panes", [], |row| {
            uid(row, 0)
        })?;
        let mut next_pane_id = highest.max(self.last_pane.load(Ordering::Relaxed)) + 1;

        fn insert_template_layout(
            tx: &Transaction<'_>,
            tab: TabId,
            root: &str,
            tmpl: &trm_proto::LayoutTemplate,
            next_id: &mut u64,
            records: &mut Vec<PaneRecord>,
        ) -> Result<Layout, StoreError> {
            match tmpl {
                trm_proto::LayoutTemplate::Pane(tp) => {
                    let id = SessionId(*next_id);
                    *next_id += 1;
                    let encoded_command = tp
                        .command
                        .as_ref()
                        .map(postcard::to_allocvec)
                        .transpose()?;
                    tx.execute(
                        "INSERT INTO panes (id, tab_id, name, command) VALUES (?1, ?2, ?3, ?4)",
                        params![sql(id.0), sql(tab.0), tp.name, encoded_command],
                    )?;
                    records.push(PaneRecord {
                        id,
                        tab,
                        name: tp.name.clone(),
                        root: root.to_owned(),
                        command: tp.command.clone(),
                        pinned_cells: None,
                    });
                    Ok(Layout::Pane(id))
                }
                trm_proto::LayoutTemplate::Split {
                    axis,
                    ratio,
                    first,
                    second,
                } => {
                    let first = insert_template_layout(tx, tab, root, first, next_id, records)?;
                    let second = insert_template_layout(tx, tab, root, second, next_id, records)?;
                    Ok(Layout::Split {
                        axis: *axis,
                        ratio: *ratio,
                        first: Box::new(first),
                        second: Box::new(second),
                    })
                }
            }
        }

        let mut created_tabs = Vec::new();
        let mut created_panes = Vec::new();

        for tab_tmpl in &template.tabs {
            tx.execute(
                "INSERT INTO tabs (project_id, title) VALUES (?1, ?2)",
                params![sql(project.0), tab_tmpl.title],
            )?;
            let tab_id = TabId(row_id(tx.last_insert_rowid()));
            let layout = insert_template_layout(
                &tx,
                tab_id,
                &info.root,
                &tab_tmpl.layout,
                &mut next_pane_id,
                &mut created_panes,
            )?;
            store_layout(&tx, tab_id, Some(&layout))?;
            created_tabs.push(TabInfo {
                id: tab_id,
                project,
                title: tab_tmpl.title.clone(),
                layout: Some(layout),
            });
        }

        tx.commit()?;
        self.last_pane.store(next_pane_id - 1, Ordering::Relaxed);
        Ok((created_tabs, created_panes))
    }

    pub fn create_pane(
        &self,
        tab: TabId,
        name: Option<&str>,
        placement: Placement,
        command: Option<&[String]>,
        cwd: Option<&str>,
    ) -> Result<(PaneRecord, TabInfo), StoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let (info, project_root) = load_tab(&tx, tab)?;
        let highest = tx.query_row("SELECT COALESCE(MAX(id), 0) FROM panes", [], |row| {
            uid(row, 0)
        })?;
        let id = SessionId(highest.max(self.last_pane.load(Ordering::Relaxed)) + 1);
        let name = name.map_or_else(|| format!("pane-{}", id.0), str::to_owned);
        let encoded_command = command
            .map(|argv| postcard::to_allocvec(&argv.to_vec()))
            .transpose()?;
        tx.execute(
            "INSERT INTO panes (id, tab_id, name, command, cwd) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![sql(id.0), sql(tab.0), name, encoded_command, cwd],
        )?;
        let root = cwd.map_or(project_root, str::to_owned);

        let layout = match (info.layout, placement) {
            (None, _) => Layout::Pane(id),
            (Some(mut layout), Placement::Split(request)) => {
                if !layout.split(request.target, request.axis, id) {
                    return Err(StoreError::InvalidLayout(format!(
                        "pane {} is not in this tab",
                        request.target.0
                    )));
                }
                layout
            }
            (Some(layout), Placement::Bottom) => layout.insert_at_bottom(id),
            (Some(layout), Placement::ColumnsEqual) => layout.insert_column_equal(id),
            (Some(layout), Placement::Beside) => Layout::Split {
                axis: SplitAxis::Horizontal,
                ratio: 500,
                first: Box::new(layout),
                second: Box::new(Layout::Pane(id)),
            },
        };
        store_layout(&tx, tab, Some(&layout))?;
        tx.commit()?;
        self.last_pane.store(id.0, Ordering::Relaxed);
        Ok((
            PaneRecord {
                id,
                tab,
                name,
                root,
                command: command.map(<[String]>::to_vec),
                pinned_cells: None,
            },
            TabInfo {
                layout: Some(layout),
                ..info
            },
        ))
    }

    /// Removes a pane and drops it from its tab's layout. A tab ends with its last pane: it
    /// is removed too and returned without a layout. `None` if there was no such pane.
    pub fn delete_pane(&self, id: SessionId) -> Result<Option<TabInfo>, StoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let tab: Option<u64> = tx
            .query_row(
                "SELECT tab_id FROM panes WHERE id = ?1",
                [sql(id.0)],
                |row| uid(row, 0),
            )
            .optional()?;
        let Some(tab) = tab.map(TabId) else {
            return Ok(None);
        };
        let (mut info, _) = load_tab(&tx, tab)?;
        tx.execute("DELETE FROM panes WHERE id = ?1", [sql(id.0)])?;
        info.layout = info.layout.and_then(|layout| {
            let next = layout.without(id)?;
            if next.is_uniform_axis(SplitAxis::Horizontal) {
                Some(Layout::equal_split(&next.panes(), SplitAxis::Horizontal).unwrap_or(next))
            } else {
                Some(next)
            }
        });
        if let Some(layout) = &info.layout {
            store_layout(&tx, tab, Some(layout))?;
            if let Layout::Pane(remaining) = layout {
                tx.execute(
                    "UPDATE panes SET pinned_cells = NULL WHERE id = ?1",
                    [sql(remaining.0)],
                )?;
            }
        } else {
            tx.execute("DELETE FROM tabs WHERE id = ?1", [sql(tab.0)])?;
        }
        forget_closed_panes(&tx)?;
        tx.commit()?;
        Ok(Some(info))
    }

    /// Removes a tab and its panes, and returns the ids of those panes.
    pub fn delete_tab(&self, tab: TabId) -> Result<Vec<SessionId>, StoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        load_tab(&tx, tab)?;
        let panes = tab_panes(&tx, tab)?;
        tx.execute("DELETE FROM tabs WHERE id = ?1", [sql(tab.0)])?;
        forget_closed_panes(&tx)?;
        tx.commit()?;
        Ok(panes)
    }

    pub fn panes_of_tab(&self, tab: TabId) -> Result<Vec<SessionId>, StoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        load_tab(&tx, tab)?;
        tab_panes(&tx, tab)
    }

    pub fn set_layout(&self, tab: TabId, layout: Layout) -> Result<TabInfo, StoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let (mut info, _) = load_tab(&tx, tab)?;
        let panes = tab_panes(&tx, tab)?;
        layout.validate(&panes).map_err(StoreError::InvalidLayout)?;

        let pinned = tab_pinned_panes(&tx, tab)?;
        if layout.has_both_children_pinned(&pinned) {
            return Err(StoreError::InvalidLayout(
                "cannot pin both children of one split".to_owned(),
            ));
        }
        for pid in pinned {
            let old_slot = info.layout.as_ref().and_then(|old| old.parent_slot(pid));
            let new_slot = layout.parent_slot(pid);
            if old_slot != new_slot {
                return Err(StoreError::InvalidLayout(
                    "cannot move or resize-restructure a pinned pane".to_owned(),
                ));
            }
        }

        store_layout(&tx, tab, Some(&layout))?;
        tx.commit()?;
        info.layout = Some(layout);
        Ok(info)
    }

    pub fn set_pane_pinned(
        &self,
        session: SessionId,
        cells: Option<u16>,
    ) -> Result<(), ProtocolError> {
        if cells == Some(0) {
            return Err(ProtocolError::InvalidPin {
                reason: "pinned cell count must be at least 1".to_owned(),
            });
        }
        let mut conn = self.conn();
        let tx = conn.transaction().map_err(StoreError::Sqlite)?;
        let tab_id: Option<u64> = tx
            .query_row(
                "SELECT tab_id FROM panes WHERE id = ?1",
                [sql(session.0)],
                |row| uid(row, 0),
            )
            .optional()
            .map_err(StoreError::Sqlite)?;
        let Some(tab) = tab_id.map(TabId) else {
            return Err(ProtocolError::UnknownSession { session });
        };

        if cells.is_some() {
            let (info, _) = load_tab(&tx, tab)?;
            let Some(layout) = info.layout else {
                return Err(ProtocolError::InvalidPin {
                    reason: "tab has no layout".to_owned(),
                });
            };
            if layout.parent_slot(session).is_none() {
                return Err(ProtocolError::InvalidPin {
                    reason: "cannot pin the only pane in a tab".to_owned(),
                });
            }
            let mut pinned = tab_pinned_panes(&tx, tab)?;
            if !pinned.contains(&session) {
                pinned.push(session);
            }
            if layout.has_both_children_pinned(&pinned) {
                return Err(ProtocolError::InvalidPin {
                    reason: "cannot pin both children of one split".to_owned(),
                });
            }
        }

        tx.execute(
            "UPDATE panes SET pinned_cells = ?1 WHERE id = ?2",
            params![cells.map(i64::from), sql(session.0)],
        )
        .map_err(StoreError::Sqlite)?;
        tx.commit().map_err(StoreError::Sqlite)?;
        Ok(())
    }

    /// The tab that `CreateSession` puts panes in, creating the `default` project (rooted at
    /// `home`) and its first tab on first use.
    pub fn default_tab(&self, home: &str) -> Result<TabId, StoreError> {
        let project = match self
            .projects()?
            .into_iter()
            .find(|project| project.name == DEFAULT_PROJECT)
        {
            Some(project) => project,
            None => self.create_project(DEFAULT_PROJECT, home)?,
        };
        match self
            .tabs()?
            .into_iter()
            .find(|tab| tab.project == project.id)
        {
            Some(tab) => Ok(tab.id),
            None => Ok(self.create_tab(project.id, DEFAULT_TAB)?.id),
        }
    }
}

/// SQLite integers are signed; ids here are always small and positive.
pub(crate) fn sql(id: u64) -> i64 {
    i64::try_from(id).unwrap_or(i64::MAX)
}

pub(crate) fn uid(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<u64> {
    row.get::<_, i64>(index).map(row_id)
}

pub(crate) fn row_id(id: i64) -> u64 {
    // SQLite row ids of an AUTOINCREMENT-free INTEGER PRIMARY KEY are positive.
    u64::try_from(id).unwrap_or(0)
}

fn canonical_root(root: &str) -> String {
    fs::canonicalize(root).map_or_else(
        |_| root.trim_end_matches('/').to_owned(),
        |p| p.to_string_lossy().into_owned(),
    )
}

fn pane_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<PaneRecord> {
    let raw_command: Option<Vec<u8>> = row.get(4)?;
    let command = raw_command.and_then(|bytes| postcard::from_bytes::<Vec<String>>(&bytes).ok());
    let pinned_cells = row
        .get::<_, Option<i64>>(5)?
        .and_then(|v| u16::try_from(v).ok());
    Ok(PaneRecord {
        id: SessionId(uid(row, 0)?),
        tab: TabId(uid(row, 1)?),
        name: row.get(2)?,
        root: row.get(3)?,
        command,
        pinned_cells,
    })
}

fn tab_pinned_panes(tx: &Transaction<'_>, tab: TabId) -> Result<Vec<SessionId>, StoreError> {
    let mut statement =
        tx.prepare("SELECT id FROM panes WHERE tab_id = ?1 AND pinned_cells IS NOT NULL")?;
    let rows = statement.query_map([sql(tab.0)], |row| Ok(SessionId(uid(row, 0)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The tab and the root of its project.
fn load_tab(tx: &Transaction<'_>, tab: TabId) -> Result<(TabInfo, String), StoreError> {
    let row = tx
        .query_row(
            "SELECT tabs.project_id, tabs.title, tabs.layout, projects.root
             FROM tabs JOIN projects ON projects.id = tabs.project_id
             WHERE tabs.id = ?1",
            [sql(tab.0)],
            |row| {
                Ok((
                    uid(row, 0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<Vec<u8>>>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((project, title, layout, root)) = row else {
        return Err(StoreError::UnknownTab(tab));
    };
    let layout = layout
        .map(|bytes| postcard::from_bytes(&bytes))
        .transpose()?;
    Ok((
        TabInfo {
            id: tab,
            project: ProjectId(project),
            title,
            layout,
        },
        root,
    ))
}

fn backup_before_v6(conn: &Connection, db_path: &Path) -> Result<(), StoreError> {
    let mut backup_path = db_path.as_os_str().to_owned();
    backup_path.push(".bak-v5");
    let backup_path = PathBuf::from(backup_path);
    let mut dst = Connection::open(&backup_path)?;
    let backup = rusqlite::backup::Backup::new(conn, &mut dst)?;
    backup.run_to_completion(100, std::time::Duration::from_millis(5), None)?;
    drop(backup);
    drop(dst);
    fs::set_permissions(&backup_path, fs::Permissions::from_mode(0o600)).map_err(|source| {
        StoreError::Io {
            path: backup_path,
            source,
        }
    })?;
    Ok(())
}

fn migrate_to_v6(conn: &Connection) -> Result<(), StoreError> {
    conn.pragma_update(None, "foreign_keys", false)?;
    let res = (|| -> Result<(), StoreError> {
        conn.execute_batch(
            "BEGIN;
             CREATE TABLE cron_jobs_new (
                 id         INTEGER PRIMARY KEY,
                 project_id INTEGER REFERENCES projects(id) ON DELETE CASCADE,
                 name       TEXT NOT NULL,
                 schedule   TEXT NOT NULL,
                 command    TEXT NOT NULL,
                 mode       INTEGER NOT NULL,
                 enabled    INTEGER NOT NULL,
                 next_run   INTEGER
             );
             INSERT INTO cron_jobs_new (id, project_id, name, schedule, command, mode, enabled, next_run)
             SELECT id, project_id, name, schedule, command, mode, enabled, next_run FROM cron_jobs;
             DROP TABLE cron_jobs;
             ALTER TABLE cron_jobs_new RENAME TO cron_jobs;
             PRAGMA user_version = 6;",
        )?;
        let fk_violations = {
            let mut stmt = conn.prepare("PRAGMA foreign_key_check")?;
            let count = stmt.query_map([], |_| Ok(()))?.count();
            count
        };
        if fk_violations > 0 {
            let _ = conn.execute_batch("ROLLBACK;");
            return Err(StoreError::InvalidLayout(
                "foreign key check failed during v6 migration".to_owned(),
            ));
        }
        conn.execute_batch("COMMIT;")?;
        Ok(())
    })();
    if res.is_err() {
        let _ = conn.execute_batch("ROLLBACK;");
    }
    conn.pragma_update(None, "foreign_keys", true)?;
    res
}

/// Job runs stop pointing at panes that no longer exist: after a restart their ids may be
/// given to other panes.
fn forget_closed_panes(conn: &Connection) -> Result<(), StoreError> {
    conn.execute(
        "UPDATE cron_runs SET pane_id = NULL
         WHERE pane_id IS NOT NULL AND pane_id NOT IN (SELECT id FROM panes)",
        [],
    )?;
    Ok(())
}

fn tab_panes(tx: &Transaction<'_>, tab: TabId) -> Result<Vec<SessionId>, StoreError> {
    let mut statement = tx.prepare("SELECT id FROM panes WHERE tab_id = ?1")?;
    let rows = statement.query_map([sql(tab.0)], |row| Ok(SessionId(uid(row, 0)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn store_layout(
    tx: &Transaction<'_>,
    tab: TabId,
    layout: Option<&Layout>,
) -> Result<(), StoreError> {
    let bytes = layout.map(postcard::to_allocvec).transpose()?;
    tx.execute(
        "UPDATE tabs SET layout = ?1 WHERE id = ?2",
        params![bytes, sql(tab.0)],
    )?;
    Ok(())
}

impl From<StoreError> for ProtocolError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::UnknownProject(project) => ProtocolError::UnknownProject { project },
            StoreError::UnknownTab(tab) => ProtocolError::UnknownTab { tab },
            StoreError::UnknownCronJob(job) => ProtocolError::UnknownCronJob { job },
            StoreError::InvalidLayout(reason) => ProtocolError::InvalidLayout { reason },
            StoreError::DuplicateProject(name) => ProtocolError::DuplicateProject { name },
            StoreError::GlobalCronCannotUsePane => ProtocolError::GlobalCronCannotUsePane,
            other => ProtocolError::Storage {
                reason: other.to_string(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use trm_proto::SplitRequest;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn tab_with_project(store: &Store) -> Result<TabId, StoreError> {
        let project = store.create_project("p", "/tmp")?;
        Ok(store.create_tab(project.id, "t")?.id)
    }

    #[test]
    fn panes_build_and_collapse_the_layout() -> TestResult {
        let store = Store::in_memory()?;
        let tab = tab_with_project(&store)?;

        let (first, info) = store.create_pane(tab, None, Placement::Beside, None, None)?;
        assert_eq!(info.layout, Some(Layout::Pane(first.id)));
        assert_eq!(first.name, format!("pane-{}", first.id.0));
        assert_eq!(first.root, "/tmp");

        let split = SplitRequest {
            target: first.id,
            axis: SplitAxis::Vertical,
        };
        let (second, info) =
            store.create_pane(tab, Some("logs"), Placement::Split(split), None, None)?;
        assert_eq!(second.name, "logs");
        assert_eq!(
            info.layout.map(|l| l.panes()),
            Some(vec![first.id, second.id])
        );

        let (third, _) = store.create_pane(tab, None, Placement::Beside, None, None)?;
        let info = store.delete_pane(second.id)?.ok_or("pane vanished")?;
        assert_eq!(
            info.layout.map(|l| l.panes()),
            Some(vec![first.id, third.id])
        );
        assert_eq!(
            store.delete_pane(second.id)?,
            None,
            "deleting twice is a no-op"
        );

        store.delete_pane(first.id)?;
        let info = store.delete_pane(third.id)?.ok_or("pane vanished")?;
        assert_eq!(info.layout, None);
        assert!(store.tabs()?.is_empty(), "the tab ends with its last pane");
        Ok(())
    }

    #[test]
    fn invalid_requests_are_typed_errors() -> TestResult {
        let store = Store::in_memory()?;
        assert!(matches!(
            store.create_tab(ProjectId(9), "t"),
            Err(StoreError::UnknownProject(ProjectId(9)))
        ));
        assert!(matches!(
            store.create_pane(TabId(9), None, Placement::Beside, None, None),
            Err(StoreError::UnknownTab(TabId(9)))
        ));

        let tab = tab_with_project(&store)?;
        let (pane, _) = store.create_pane(tab, None, Placement::Beside, None, None)?;
        let foreign = SplitRequest {
            target: SessionId(99),
            axis: SplitAxis::Horizontal,
        };
        assert!(matches!(
            store.create_pane(tab, None, Placement::Split(foreign), None, None),
            Err(StoreError::InvalidLayout(_))
        ));
        // The failed attempt must not leave a half-created pane behind.
        assert_eq!(store.panes()?.len(), 1);

        let bad = Layout::Pane(SessionId(99));
        assert!(matches!(
            store.set_layout(tab, bad),
            Err(StoreError::InvalidLayout(_))
        ));
        assert_eq!(store.set_layout(tab, Layout::Pane(pane.id))?.id, tab);
        Ok(())
    }

    #[test]
    fn closing_a_project_tab_removes_its_panes() -> TestResult {
        let store = Store::in_memory()?;
        let tab = tab_with_project(&store)?;
        store.create_pane(tab, None, Placement::Beside, None, None)?;
        let (last, _) = store.create_pane(tab, None, Placement::Beside, None, None)?;
        assert_eq!(store.panes_of_tab(tab)?.len(), 2);
        assert_eq!(store.delete_tab(tab)?.len(), 2);
        assert!(store.panes()?.is_empty(), "foreign keys must cascade");
        assert!(matches!(
            store.delete_tab(tab),
            Err(StoreError::UnknownTab(_))
        ));

        // Late news about the closed panes must not reach new ones.
        let p2 = store.create_project("p2", "/var/tmp")?;
        let other = store.create_tab(p2.id, "t")?.id;
        assert!(
            store
                .create_pane(other, None, Placement::Beside, None, None)?
                .0
                .id
                .0
                > last.id.0
        );
        Ok(())
    }

    #[test]
    fn default_tab_is_created_once() -> TestResult {
        let store = Store::in_memory()?;
        let first = store.default_tab("/home/u")?;
        assert_eq!(store.default_tab("/home/u")?, first);
        assert_eq!(store.projects()?.len(), 1);
        Ok(())
    }

    #[test]
    fn data_survives_reopening_the_file() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("workspace.db");
        let (pane, tab) = {
            let store = Store::open(&path)?;
            let tab = tab_with_project(&store)?;
            let (pane, _) = store.create_pane(tab, Some("keep"), Placement::Beside, None, None)?;
            (pane, tab)
        };
        let store = Store::open(&path)?;
        assert_eq!(store.pane(pane.id)?, Some(pane.clone()));
        let tabs = store.tabs()?;
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].id, tab);
        assert_eq!(tabs[0].layout, Some(Layout::Pane(pane.id)));
        let mode = fs::metadata(&path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        Ok(())
    }

    #[test]
    fn duplicate_project_root_is_rejected_across_trailing_slash_and_symlink() -> TestResult {
        let dir = tempfile::tempdir()?;
        let real = dir.path().join("repo");
        fs::create_dir_all(&real)?;
        let link = dir.path().join("repo-link");
        std::os::unix::fs::symlink(&real, &link)?;

        let store = Store::in_memory()?;
        store.create_project("repo", &real.to_string_lossy())?;

        let with_slash = format!("{}/", real.display());
        assert!(matches!(
            store.create_project("dup1", &with_slash),
            Err(StoreError::DuplicateProject(ref name)) if name == "repo"
        ));
        assert!(matches!(
            store.create_project("dup2", &link.to_string_lossy()),
            Err(StoreError::DuplicateProject(ref name)) if name == "repo"
        ));
        Ok(())
    }

    #[test]
    fn migration_v5_to_v6_preserves_jobs_runs_and_writes_backup() -> TestResult {
        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("workspace.db");
        {
            let conn = Connection::open(&db_path)?;
            conn.pragma_update(None, "foreign_keys", true)?;
            conn.execute_batch(&format!(
                "BEGIN; {MIGRATION_1} {MIGRATION_2} {MIGRATION_3} {MIGRATION_4} {MIGRATION_5}
                 PRAGMA user_version = 5;
                 INSERT INTO projects (id, name, root, closed) VALUES (1, 'app', '/tmp', 0);
                 INSERT INTO cron_jobs (id, project_id, name, schedule, command, mode, enabled, next_run)
                 VALUES (42, 1, 'check', 'every 5m', 'true', 0, 1, 12345);
                 INSERT INTO cron_runs (id, job_id, started, finished, status, summary)
                 VALUES (7, 42, 100, 101, 1, 'ok');
                 COMMIT;"
            ))?;
        }

        let store = Store::open(&db_path)?;
        let jobs = store.cron_jobs()?;
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].id, trm_proto::CronJobId(42));
        assert_eq!(jobs[0].project, Some(ProjectId(1)));
        let runs = store.cron_runs(Some(trm_proto::CronJobId(42)), 10)?;
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].id, trm_proto::CronRunId(7));

        let mut bak = db_path.as_os_str().to_owned();
        bak.push(".bak-v5");
        let bak_path = PathBuf::from(bak);
        assert!(bak_path.exists());
        assert_eq!(fs::metadata(&bak_path)?.permissions().mode() & 0o777, 0o600);
        Ok(())
    }

    #[test]
    fn rename_tab_persists_and_rejects_unknown_tab() -> TestResult {
        let store = Store::in_memory()?;
        let project = store.create_project("app", "/tmp")?;
        let tab = store.create_tab(project.id, "tab 1")?;

        let renamed = store.rename_tab(tab.id, "backend")?;
        assert_eq!(renamed.title, "backend");
        let tabs = store.tabs()?;
        assert_eq!(tabs[0].title, "backend");

        assert!(matches!(
            store.rename_tab(TabId(999), "nope"),
            Err(StoreError::UnknownTab(TabId(999)))
        ));
        Ok(())
    }

    #[test]
    fn columns_equal_adds_and_rebalances_on_close() -> TestResult {
        let store = Store::in_memory()?;
        let project = store.create_project("app", "/tmp")?;
        let tab = store.create_tab(project.id, "agents")?.id;

        let (p1, _) = store.create_pane(tab, None, Placement::ColumnsEqual, None, None)?;
        let (p2, _) = store.create_pane(tab, None, Placement::ColumnsEqual, None, None)?;
        let (p3, info3) = store.create_pane(tab, None, Placement::ColumnsEqual, None, None)?;
        let (p4, info4) = store.create_pane(tab, None, Placement::ColumnsEqual, None, None)?;

        assert_eq!(
            info3.layout,
            Some(Layout::Split {
                axis: SplitAxis::Horizontal,
                ratio: 333,
                first: Box::new(Layout::Pane(p1.id)),
                second: Box::new(Layout::Split {
                    axis: SplitAxis::Horizontal,
                    ratio: 500,
                    first: Box::new(Layout::Pane(p2.id)),
                    second: Box::new(Layout::Pane(p3.id)),
                }),
            })
        );
        assert!(info4.layout.as_ref().is_some_and(|l| l.is_uniform_axis(SplitAxis::Horizontal)));

        // Closing one of 4 columns rebalances the remaining 3 to 333 / 500.
        let after_del_p4 = store.delete_pane(p2.id)?.ok_or("tab missing")?;
        assert_eq!(
            after_del_p4.layout,
            Some(Layout::Split {
                axis: SplitAxis::Horizontal,
                ratio: 333,
                first: Box::new(Layout::Pane(p1.id)),
                second: Box::new(Layout::Split {
                    axis: SplitAxis::Horizontal,
                    ratio: 500,
                    first: Box::new(Layout::Pane(p3.id)),
                    second: Box::new(Layout::Pane(p4.id)),
                }),
            })
        );

        // Closing one of 3 columns rebalances the remaining 2 to 500 / 500.
        let after_del_p3 = store.delete_pane(p1.id)?.ok_or("tab missing")?;
        assert_eq!(
            after_del_p3.layout,
            Some(Layout::Split {
                axis: SplitAxis::Horizontal,
                ratio: 500,
                first: Box::new(Layout::Pane(p3.id)),
                second: Box::new(Layout::Pane(p4.id)),
            })
        );

        // Closing down to 1 pane leaves a single leaf (100%).
        let after_del_p4_last = store.delete_pane(p4.id)?.ok_or("tab missing")?;
        assert_eq!(after_del_p4_last.layout, Some(Layout::Pane(p3.id)));
        Ok(())
    }
}
