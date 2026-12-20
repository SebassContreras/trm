//! The tree shown by the file manager panel: what the rows are, and how to format sizes and
//! previews. Pure, so it is covered by unit tests.

use std::collections::{HashMap, HashSet};

use trm_proto::{FsEntry, FsKind, ProjectId};

/// One directory as last listed by the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    pub entries: Vec<FsEntry>,
    pub truncated: bool,
}

/// A file opened for preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    pub project: ProjectId,
    pub path: String,
    pub size: u64,
    pub truncated: bool,
    pub binary: bool,
    pub text: String,
}

/// One visible line of the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub depth: usize,
    pub name: String,
    /// Path relative to the project root.
    pub path: String,
    pub kind: FsKind,
    pub expanded: bool,
    pub size: u64,
    /// The directory's listing was cut at the daemon's entry cap.
    pub truncated: bool,
}

pub fn child_path(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

/// The directory that contains `path` ("" for the root).
pub fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

/// The rows to draw: the project root's entries, with every expanded directory's entries
/// listed under it. A directory that is expanded but not listed yet shows no children.
pub fn rows(
    project: ProjectId,
    listings: &HashMap<(ProjectId, String), Listing>,
    expanded: &HashSet<(ProjectId, String)>,
) -> Vec<Row> {
    let mut out = Vec::new();
    push_dir(project, "", 0, listings, expanded, &mut out);
    out
}

fn push_dir(
    project: ProjectId,
    dir: &str,
    depth: usize,
    listings: &HashMap<(ProjectId, String), Listing>,
    expanded: &HashSet<(ProjectId, String)>,
    out: &mut Vec<Row>,
) {
    let Some(listing) = listings.get(&(project, dir.to_owned())) else {
        return;
    };
    for entry in &listing.entries {
        let path = child_path(dir, &entry.name);
        let is_open = entry.kind == FsKind::Dir && expanded.contains(&(project, path.clone()));
        out.push(Row {
            depth,
            name: entry.name.clone(),
            path: path.clone(),
            kind: entry.kind,
            expanded: is_open,
            size: entry.size,
            truncated: false,
        });
        if is_open {
            push_dir(project, &path, depth + 1, listings, expanded, out);
            if listings.get(&(project, path)).is_some_and(|l| l.truncated) {
                out.push(Row {
                    depth: depth + 1,
                    name: "… more entries not shown".to_owned(),
                    path: String::new(),
                    kind: FsKind::Other,
                    expanded: false,
                    size: 0,
                    truncated: true,
                });
            }
        }
    }
}

/// "812 B", "4.0 KB", "1.5 MB".
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// The lines of a preview to draw: at most `max_lines`, each cut to `max_cols` characters,
/// with tabs widened so columns stay aligned.
pub fn preview_lines(text: &str, max_lines: usize, max_cols: usize) -> Vec<String> {
    text.lines()
        .take(max_lines)
        .map(|line| line.replace('\t', "    ").chars().take(max_cols).collect())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: ProjectId = ProjectId(1);

    fn entry(name: &str, kind: FsKind) -> FsEntry {
        FsEntry {
            name: name.to_owned(),
            kind,
            size: 10,
            modified: None,
        }
    }

    fn listing(entries: Vec<FsEntry>) -> Listing {
        Listing {
            entries,
            truncated: false,
        }
    }

    #[test]
    fn paths_join_and_split_at_the_root() {
        assert_eq!(child_path("", "a"), "a");
        assert_eq!(child_path("a/b", "c"), "a/b/c");
        assert_eq!(parent_of("a/b/c"), "a/b");
        assert_eq!(parent_of("a"), "");
    }

    #[test]
    fn only_expanded_directories_show_their_children() {
        let mut listings = HashMap::new();
        listings.insert(
            (P, String::new()),
            listing(vec![
                entry("src", FsKind::Dir),
                entry("a.txt", FsKind::File),
            ]),
        );
        listings.insert(
            (P, "src".to_owned()),
            listing(vec![entry("lib.rs", FsKind::File)]),
        );

        let collapsed = rows(P, &listings, &HashSet::new());
        assert_eq!(
            collapsed
                .iter()
                .map(|r| r.path.as_str())
                .collect::<Vec<_>>(),
            ["src", "a.txt"]
        );

        let open: HashSet<_> = [(P, "src".to_owned())].into();
        let tree = rows(P, &listings, &open);
        let shown: Vec<(usize, &str)> = tree.iter().map(|r| (r.depth, r.path.as_str())).collect();
        assert_eq!(shown, [(0, "src"), (1, "src/lib.rs"), (0, "a.txt")]);
        assert!(tree[0].expanded && !tree[2].expanded);
    }

    #[test]
    fn an_expanded_directory_not_listed_yet_is_empty_and_files_never_expand() {
        let mut listings = HashMap::new();
        listings.insert(
            (P, String::new()),
            listing(vec![entry("src", FsKind::Dir), entry("f", FsKind::File)]),
        );
        let open: HashSet<_> = [(P, "src".to_owned()), (P, "f".to_owned())].into();
        let tree = rows(P, &listings, &open);
        assert_eq!(tree.len(), 2);
        assert!(tree[0].expanded);
        assert!(!tree[1].expanded, "a file is never expanded");
    }

    #[test]
    fn cut_listings_say_so() {
        let mut listings = HashMap::new();
        listings.insert((P, String::new()), listing(vec![entry("d", FsKind::Dir)]));
        listings.insert(
            (P, "d".to_owned()),
            Listing {
                entries: vec![entry("x", FsKind::File)],
                truncated: true,
            },
        );
        let open: HashSet<_> = [(P, "d".to_owned())].into();
        let tree = rows(P, &listings, &open);
        assert!(tree.last().is_some_and(|r| r.truncated));
    }

    #[test]
    fn sizes_and_previews_are_readable() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(4096), "4.0 KB");
        assert_eq!(human_size(3 * 1024 * 1024 / 2), "1.5 MB");
        let lines = preview_lines("a\tb\nsecond line is long\nthird\nfourth", 3, 8);
        assert_eq!(lines, ["a    b", "second l", "third"]);
    }
}
