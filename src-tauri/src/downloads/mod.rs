//! Offline episode downloads: queue, disk layout, scoped local VOD.

mod commands;
mod hls_job;
mod index;
mod layout;
mod nfo;
mod queue;
mod remux;
mod ts2mp4;

pub use commands::*;

use index::DownloadIndex;
use once_cell::sync::Lazy;
use std::path::{Component, Path, PathBuf};
use tauri::http::{Response, StatusCode};

pub static INDEX: Lazy<DownloadIndex> = Lazy::new(DownloadIndex::new);

pub fn bind(app_data_dir: &Path) {
    INDEX.bind(app_data_dir);
}

/// Whether `path` is inside the configured download root (for cache_clear safety).
pub fn is_under_download_root(path: &Path) -> bool {
    let Ok(root) = INDEX.root() else {
        return false;
    };
    let root_canon = root.canonicalize().unwrap_or(root);
    let path_canon = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    path_canon.starts_with(&root_canon)
}

fn plain(status: u16, msg: &str) -> Response<Vec<u8>> {
    Response::builder()
        .status(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
        .header("Content-Type", "text/plain")
        .header("Cache-Control", "no-store")
        .body(msg.as_bytes().to_vec())
        .unwrap_or_else(|_| Response::new(Vec::new()))
}

fn decode_query_value(raw: &str) -> String {
    percent_encoding::percent_decode_str(raw)
        .decode_utf8_lossy()
        .into_owned()
}

fn content_type_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "m3u8" => "application/vnd.apple.mpegurl",
        "mp4" | "m4s" | "m4a" | "m4v" => "video/mp4",
        "ts" => "video/mp2t",
        "aac" => "audio/aac",
        _ => "application/octet-stream",
    }
}

fn safe_child_name(name: &str) -> Option<&str> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains("..")
    {
        return None;
    }
    if Path::new(trimmed).components().any(|c| !matches!(c, Component::Normal(_))) {
        return None;
    }
    Some(trimmed)
}

fn rewrite_vod_playlist(text: &str, origin: &str, key: &str) -> String {
    let mut out = String::with_capacity(text.len() + 256);
    for raw in text.lines() {
        let line = raw.trim_end();
        if line.is_empty() || line.starts_with('#') {
            // Rewrite URI="..." attrs that point at local sibling files.
            if line.to_ascii_uppercase().contains("URI=\"") {
                if let Some(uri) = line.split("URI=\"").nth(1).and_then(|s| s.split('"').next()) {
                    if !uri.contains("://") && safe_child_name(uri).is_some() {
                        let mapped = format!(
                            "{origin}/vod?k={}&f={}",
                            percent_encoding::utf8_percent_encode(key, percent_encoding::NON_ALPHANUMERIC),
                            percent_encoding::utf8_percent_encode(uri, percent_encoding::NON_ALPHANUMERIC),
                        );
                        out.push_str(&line.replacen(&format!("URI=\"{uri}\""), &format!("URI=\"{mapped}\""), 1));
                        out.push('\n');
                        continue;
                    }
                }
            }
            out.push_str(line);
        } else if safe_child_name(line.trim()).is_some() {
            out.push_str(&format!(
                "{origin}/vod?k={}&f={}",
                percent_encoding::utf8_percent_encode(key, percent_encoding::NON_ALPHANUMERIC),
                percent_encoding::utf8_percent_encode(line.trim(), percent_encoding::NON_ALPHANUMERIC),
            ));
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

fn resolve_vod_file(record_path: &Path, file: Option<&str>) -> Result<PathBuf, String> {
    match file {
        None => Ok(record_path.to_path_buf()),
        Some(name) => {
            let safe = safe_child_name(name).ok_or_else(|| "非法分片名".to_string())?;
            let parent = record_path
                .parent()
                .ok_or_else(|| "分片目录无效".to_string())?;
            Ok(parent.join(safe))
        }
    }
}

/// Serve a completed download via `/vod?k=<episodeKey>&f=<optionalSibling>` with optional Range.
pub async fn serve_vod(query: &str, range: Option<&str>, origin: &str) -> Response<Vec<u8>> {
    let mut key = String::new();
    let mut file: Option<String> = None;
    for kv in query.split('&') {
        if let Some(v) = kv.strip_prefix("k=") {
            key = decode_query_value(v);
        } else if let Some(v) = kv.strip_prefix("f=") {
            file = Some(decode_query_value(v));
        }
    }
    if key.is_empty() {
        return plain(400, "missing k");
    }
    let Some(record) = INDEX.get_by_vod_key(&key) else {
        return plain(404, "not found");
    };
    let Ok(base_path) = INDEX.resolve_episode_path(&record) else {
        return plain(404, "not found");
    };
    let Ok(path) = resolve_vod_file(&base_path, file.as_deref()) else {
        return plain(400, "bad file");
    };
    if !path.is_file() {
        return plain(404, "not found");
    }
    if !is_under_download_root(&path) {
        return plain(403, "forbidden");
    }
    let Ok(bytes) = std::fs::read(&path) else {
        return plain(500, "read failed");
    };

    let ctype = content_type_for(&path);
    let body = if ctype.contains("mpegurl") {
        let text = String::from_utf8_lossy(&bytes);
        rewrite_vod_playlist(&text, origin, &key).into_bytes()
    } else {
        bytes
    };

    let response = Response::builder()
        .status(StatusCode::OK)
        .header("Content-Type", ctype)
        .header("Content-Length", body.len().to_string())
        .header(
            "Access-Control-Expose-Headers",
            "Content-Length, Content-Type, Accept-Ranges, Content-Range",
        )
        .header("X-Content-Type-Options", "nosniff")
        .header("Cache-Control", "no-store")
        .header("Accept-Ranges", "bytes")
        .body(body)
        .unwrap_or_else(|_| Response::new(Vec::new()));
    crate::media::apply_byte_range_pub(response, range)
}
