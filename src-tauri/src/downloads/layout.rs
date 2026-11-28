//! Download path sanitization and on-disk naming.

use std::path::{Component, Path, PathBuf};

/// Strip characters illegal on common filesystems; collapse whitespace.
pub fn sanitize_title(raw: &str, video_id: i64) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_space = false;
    for ch in raw.chars() {
        if matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0')
            || ch.is_control()
        {
            continue;
        }
        if ch.is_whitespace() {
            if !out.is_empty() && !last_space {
                out.push(' ');
                last_space = true;
            }
            continue;
        }
        last_space = false;
        out.push(ch);
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        format!("video_{video_id}")
    } else {
        // Keep folder names reasonably short for Windows path limits.
        let mut s = trimmed.chars().take(80).collect::<String>();
        if s.chars().count() == 80 {
            s = s.trim().to_string();
        }
        if s.is_empty() {
            format!("video_{video_id}")
        } else {
            s
        }
    }
}

/// Short-drama naming: always season 01; episode width at least 2.
pub fn episode_filename(title: &str, ep: u32) -> String {
    let width = if ep >= 100 {
        ((ep as f64).log10().floor() as usize) + 1
    } else {
        2
    };
    format!("{title}_S01E{ep:0width$}.mp4", width = width)
}

pub fn series_folder_name(title: &str, video_id: i64) -> String {
    // Disambiguate same-title shows by appending id when needed by caller;
    // default folder is sanitized title alone.
    let _ = video_id;
    title.to_string()
}

pub fn series_folder_name_with_id(title: &str, video_id: i64) -> String {
    format!("{title} ({video_id})")
}

/// Ensure `candidate` resolves under `root` (no `..` escape).
pub fn resolve_under_root(root: &Path, relative: &Path) -> Result<PathBuf, String> {
    if relative.is_absolute() {
        return Err("下载路径必须是相对路径".into());
    }
    for component in relative.components() {
        match component {
            Component::Normal(_) => {}
            Component::CurDir => {}
            _ => return Err("下载路径包含非法组件".into()),
        }
    }
    let joined = root.join(relative);
    let root_canon = root
        .canonicalize()
        .unwrap_or_else(|_| root.to_path_buf());
    // Parent may not exist yet; canonicalize what we can.
    let mut check = PathBuf::new();
    for component in joined.components() {
        check.push(component);
    }
    let check_str = check.to_string_lossy();
    let root_str = root_canon.to_string_lossy();
    let prefix_ok = check.starts_with(&root_canon)
        || check_str.starts_with(root_str.as_ref())
        || joined.starts_with(root);
    if !prefix_ok {
        return Err("下载路径越界".into());
    }
    Ok(joined)
}

pub fn episode_key(source_id: &str, video_id: i64, ep: u32) -> String {
    format!("{source_id}:{video_id}:{ep}")
}

pub fn series_key(source_id: &str, video_id: i64) -> String {
    format!("{source_id}:{video_id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_illegal_and_falls_back() {
        assert_eq!(sanitize_title("爱/情:戏?", 7), "爱情戏");
        assert_eq!(sanitize_title("   ", 9), "video_9");
        assert_eq!(sanitize_title("a\0b", 1), "ab");
    }

    #[test]
    fn episode_names_pad_two_digits() {
        assert_eq!(episode_filename("短剧", 1), "短剧_S01E01.mp4");
        assert_eq!(episode_filename("短剧", 12), "短剧_S01E12.mp4");
        assert_eq!(episode_filename("短剧", 100), "短剧_S01E100.mp4");
    }

    #[test]
    fn resolve_rejects_parent_escape() {
        let root = Path::new("/tmp/dl");
        assert!(resolve_under_root(root, Path::new("show/ep.mp4")).is_ok());
        assert!(resolve_under_root(root, Path::new("../etc/passwd")).is_err());
        assert!(resolve_under_root(root, Path::new("/etc/passwd")).is_err());
    }
}
