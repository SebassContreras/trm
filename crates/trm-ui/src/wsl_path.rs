//! Pure classification of Windows folder-picker paths into WSL Linux paths or RPC lookups.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsPathKind {
    /// Already a path inside the daemon's own WSL distro (`\\wsl.localhost\<distro>\...` or `\\wsl$\...`).
    WslLinux(String),
    /// A Windows drive path (`C:\...`) that must be translated by the daemon via `wslpath -u`.
    DrivePath(String),
    /// A path belonging to a different WSL distro (deferred to the multi-node epic).
    OtherDistro(String),
    /// Unrecognized or unsafe path (e.g. containing `..`).
    Unsupported(String),
}

pub fn classify(raw: &str, daemon_distro: Option<&str>) -> WindowsPathKind {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return WindowsPathKind::Unsupported("empty path".to_owned());
    }
    let normalized = trimmed.replace('/', "\\");
    if normalized.split('\\').any(|seg| seg == "..") {
        return WindowsPathKind::Unsupported("parent traversal (`..`) is not allowed".to_owned());
    }

    if let Some(rest) = strip_unc_prefix(&normalized) {
        let mut parts = rest.splitn(2, '\\');
        let distro = parts.next().unwrap_or("");
        if distro.is_empty() {
            return WindowsPathKind::Unsupported("missing WSL distro name in UNC path".to_owned());
        }
        let sub = parts.next().unwrap_or("").trim_end_matches('\\');
        if let Some(expected) = daemon_distro
            && !distro.eq_ignore_ascii_case(expected)
        {
            return WindowsPathKind::OtherDistro(distro.to_owned());
        }
        let linux_path = if sub.is_empty() {
            "/".to_owned()
        } else {
            format!("/{}", sub.replace('\\', "/"))
        };
        return WindowsPathKind::WslLinux(linux_path);
    }

    let bytes = normalized.as_bytes();
    if bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || bytes[2] == b'\\')
    {
        return WindowsPathKind::DrivePath(trimmed.to_owned());
    }

    if trimmed.starts_with('/') {
        return WindowsPathKind::WslLinux(trimmed.trim_end_matches('/').to_owned());
    }

    WindowsPathKind::Unsupported(trimmed.to_owned())
}

pub fn folder_name(linux_path: &str) -> String {
    let trimmed = linux_path.trim_end_matches('/');
    trimmed
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("project")
        .to_owned()
}

pub fn is_windows_drive_mount(linux_path: &str) -> bool {
    let rest = linux_path.strip_prefix("/mnt/");
    rest.is_some_and(|r| {
        let first = r.as_bytes().first().copied();
        first.is_some_and(|b| b.is_ascii_alphabetic())
            && matches!(r.as_bytes().get(1), None | Some(b'/'))
    })
}

fn strip_unc_prefix(path: &str) -> Option<&str> {
    let lower = path.to_ascii_lowercase();
    if lower.starts_with("\\\\wsl.localhost\\") {
        Some(&path["\\\\wsl.localhost\\".len()..])
    } else if lower.starts_with("\\\\wsl$\\") {
        Some(&path["\\\\wsl$\\".len()..])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_wsl_unc_paths_case_insensitively() {
        assert_eq!(
            classify(r"\\wsl.localhost\Ubuntu\home\user\repo\", Some("ubuntu")),
            WindowsPathKind::WslLinux("/home/user/repo".to_owned())
        );
        assert_eq!(
            classify(r"\\wsl$\Ubuntu-24.04\srv\app", Some("Ubuntu-24.04")),
            WindowsPathKind::WslLinux("/srv/app".to_owned())
        );
        assert_eq!(
            classify(r"\\wsl.localhost\Ubuntu", Some("Ubuntu")),
            WindowsPathKind::WslLinux("/".to_owned())
        );
    }

    #[test]
    fn rejects_other_distros_and_parent_traversal() {
        assert_eq!(
            classify(r"\\wsl.localhost\Debian\home\user", Some("Ubuntu")),
            WindowsPathKind::OtherDistro("Debian".to_owned())
        );
        assert!(matches!(
            classify(r"\\wsl.localhost\Ubuntu\home\..\etc", Some("Ubuntu")),
            WindowsPathKind::Unsupported(_)
        ));
        assert!(matches!(
            classify(r"C:\code\..\secret", Some("Ubuntu")),
            WindowsPathKind::Unsupported(_)
        ));
    }

    #[test]
    fn classifies_drive_paths_and_extracts_folder_names() {
        assert_eq!(
            classify(r"C:\Users\dev\my-app", Some("Ubuntu")),
            WindowsPathKind::DrivePath(r"C:\Users\dev\my-app".to_owned())
        );
        assert_eq!(folder_name("/home/dev/my-app/"), "my-app");
        assert!(is_windows_drive_mount("/mnt/c/Users/dev"));
        assert!(!is_windows_drive_mount("/home/dev"));
    }
}
