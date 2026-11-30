//! Download path sanitization and on-disk naming.

use std::path::{Component, Path, PathBuf};

/// Windows 保留设备名（不分大小写，扩展名前的部分命中即视为保留）。
fn is_windows_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|p| {
            stem.strip_prefix(p)
                .is_some_and(|n| n.len() == 1 && matches!(n.as_bytes()[0], b'1'..=b'9'))
        })
}

fn trim_dots_and_space(s: &str) -> &str {
    s.trim_matches(|c: char| c == '.' || c.is_whitespace())
}

/// Strip characters illegal on common filesystems; collapse whitespace.
/// 首尾的 `.` 与空白一并去掉：`.`/`..` 不能成为目录名（否则会指向下载根或其父目录），
/// Windows 也不允许以点或空格结尾；Windows 保留设备名追加 `_`。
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
    // Keep folder names reasonably short for Windows path limits.
    let truncated: String = trim_dots_and_space(&out).chars().take(80).collect();
    let name = trim_dots_and_space(&truncated);
    if name.is_empty() {
        return format!("video_{video_id}");
    }
    if is_windows_reserved(name) {
        return format!("{name}_");
    }
    name.to_string()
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
    // 至少要有一个实际目录名：空路径与 `.` 会解析成下载根本身，
    // 对它做删除/写入都会波及其它剧集。
    if !relative.components().any(|c| matches!(c, Component::Normal(_))) {
        return Err("下载路径不能指向下载根目录".into());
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
    fn sanitize_never_yields_dot_names_or_reserved_devices() {
        assert_eq!(sanitize_title(".", 3), "video_3");
        assert_eq!(sanitize_title("..", 3), "video_3");
        assert_eq!(sanitize_title(" . . ", 3), "video_3");
        assert_eq!(sanitize_title("爱情.", 3), "爱情");
        assert_eq!(sanitize_title("con", 3), "con_");
        assert_eq!(sanitize_title("NUL.txt", 3), "NUL.txt_");
        assert_eq!(sanitize_title("COM1", 3), "COM1_");
        assert_eq!(sanitize_title("COM10", 3), "COM10");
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
        assert!(resolve_under_root(root, Path::new(".")).is_err());
        assert!(resolve_under_root(root, Path::new("")).is_err());
    }
}
