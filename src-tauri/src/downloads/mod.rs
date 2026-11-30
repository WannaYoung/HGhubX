//! Offline episode downloads: queue, disk layout, scoped local VOD.

mod commands;
mod disk;
mod hls_job;
mod index;
mod layout;
mod nfo;
mod queue;
mod remux;
mod stream;
mod ts2mp4;

pub use commands::*;

use index::DownloadIndex;
use once_cell::sync::Lazy;
use std::path::{Component, Path, PathBuf};
use tauri::http::{Response, StatusCode};

pub static INDEX: Lazy<DownloadIndex> = Lazy::new(DownloadIndex::new);

/// 启动时清掉 `dl-work` 暂存目录（上次崩溃/强杀遗留的分片）。
/// 排队任务会从 `download-queue.json` 恢复并从头下载（暂存不续传）。
pub fn cleanup_work_dirs(cache_dir: &std::path::Path) {
    let _ = std::fs::remove_dir_all(cache_dir.join("dl-work"));
}

pub fn bind(app_data_dir: &Path) {
    INDEX.bind(app_data_dir);
    queue::bind(app_data_dir);
}

pub fn restore_queue(app: tauri::AppHandle) {
    queue::restore(app);
}

/// Whether `path` is inside `root` (symlinks resolved), for `/vod` and cache_clear safety.
pub fn is_under_root(path: &Path, root: &Path) -> bool {
    let root_canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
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
    // 记录自带落盘时的根目录：更换下载目录后，旧下载仍在原位置可播放。
    let Ok(record_root) = INDEX.effective_root(&record.root) else {
        return plain(404, "not found");
    };
    if !is_under_root(&path, &record_root) {
        return plain(403, "forbidden");
    }
    let ctype = content_type_for(&path);
    let is_playlist = ctype.contains("mpegurl");
    let Ok(len) = path.metadata().map(|m| m.len()) else {
        return plain(500, "read failed");
    };

    // 视频文件按需读取请求的区间：整文件进内存会让每次拖动进度条都读一遍几百 MB。
    // 播放列表很小且要改写，仍整读。
    let selection = if is_playlist { RangeSel::Full } else { select_range(range, len) };
    let (status, body, content_range) = match selection {
        RangeSel::Unsatisfiable => (StatusCode::RANGE_NOT_SATISFIABLE, Vec::new(), Some(format!("bytes */{len}"))),
        RangeSel::Partial(start, end) => {
            // 客户端常发 `bytes=0-`（到文件尾）；单次最多回 VOD_MAX_CHUNK，后续请求继续取。
            let end = end.min(start.saturating_add(VOD_MAX_CHUNK - 1));
            let read_path = path.clone();
            let read = tokio::task::spawn_blocking(move || read_file_range(&read_path, start, end)).await;
            match read {
                Ok(Ok(bytes)) => (StatusCode::PARTIAL_CONTENT, bytes, Some(format!("bytes {start}-{end}/{len}"))),
                _ => return plain(500, "read failed"),
            }
        }
        RangeSel::Full => {
            let read_path = path.clone();
            let read = tokio::task::spawn_blocking(move || std::fs::read(&read_path)).await;
            let Ok(Ok(bytes)) = read else {
                return plain(500, "read failed");
            };
            let body = if is_playlist {
                let text = String::from_utf8_lossy(&bytes);
                rewrite_vod_playlist(&text, origin, &key).into_bytes()
            } else {
                bytes
            };
            (StatusCode::OK, body, None)
        }
    };

    let mut builder = Response::builder()
        .status(status)
        .header("Content-Type", ctype)
        .header("Content-Length", body.len().to_string())
        .header(
            "Access-Control-Expose-Headers",
            "Content-Length, Content-Type, Accept-Ranges, Content-Range",
        )
        .header("X-Content-Type-Options", "nosniff")
        .header("Cache-Control", "no-store")
        .header("Accept-Ranges", "bytes");
    if let Some(value) = content_range {
        builder = builder.header("Content-Range", value);
    }
    builder
        .body(body)
        .unwrap_or_else(|_| Response::new(Vec::new()))
}

/// 单次 Range 响应的字节上限。
const VOD_MAX_CHUNK: u64 = 8 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
enum RangeSel {
    /// 无 Range、或 Range 无效/多段：按 HTTP 语义回完整 200。
    Full,
    /// 闭区间 `[start, end]`，已限制在文件长度内。
    Partial(u64, u64),
    /// 起点越界：416。
    Unsatisfiable,
}

/// 与 `media::response::apply_byte_range` 同一套语义，但只算区间、不持有文件内容。
fn select_range(range: Option<&str>, len: u64) -> RangeSel {
    let Some((first, last)) = range
        .and_then(|v| v.trim().strip_prefix("bytes="))
        .and_then(|v| v.split_once('-'))
    else {
        return RangeSel::Full;
    };
    let number = |s: &str| -> Option<u64> {
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            None
        } else {
            s.parse().ok()
        }
    };
    if first.is_empty() {
        let Some(suffix) = number(last) else { return RangeSel::Full };
        return if suffix > 0 && len > 0 {
            RangeSel::Partial(len.saturating_sub(suffix), len - 1)
        } else {
            RangeSel::Unsatisfiable
        };
    }
    let Some(start) = number(first) else { return RangeSel::Full };
    let end = if last.is_empty() {
        len.saturating_sub(1)
    } else {
        let Some(end) = number(last) else { return RangeSel::Full };
        if end < start {
            return RangeSel::Full;
        }
        end
    };
    if start < len {
        RangeSel::Partial(start, end.min(len - 1))
    } else {
        RangeSel::Unsatisfiable
    }
}

fn read_file_range(path: &Path, start: u64, end: u64) -> std::io::Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    let want = end - start + 1;
    let mut buf = Vec::with_capacity(want.min(VOD_MAX_CHUNK) as usize);
    file.take(want).read_to_end(&mut buf)?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vod_range_selection_follows_http_semantics() {
        const LEN: u64 = 100;
        assert_eq!(select_range(None, LEN), RangeSel::Full);
        assert_eq!(select_range(Some("bytes=0-"), LEN), RangeSel::Partial(0, 99));
        assert_eq!(select_range(Some("bytes=10-19"), LEN), RangeSel::Partial(10, 19));
        assert_eq!(select_range(Some("bytes=90-999"), LEN), RangeSel::Partial(90, 99));
        assert_eq!(select_range(Some("bytes=-10"), LEN), RangeSel::Partial(90, 99));
        assert_eq!(select_range(Some("bytes=-1000"), LEN), RangeSel::Partial(0, 99));
        assert_eq!(select_range(Some("bytes=100-"), LEN), RangeSel::Unsatisfiable);
        assert_eq!(select_range(Some("bytes=-0"), LEN), RangeSel::Unsatisfiable);
        assert_eq!(select_range(Some("bytes=5-2"), LEN), RangeSel::Full);
        assert_eq!(select_range(Some("bytes=0-1,5-9"), LEN), RangeSel::Full);
        assert_eq!(select_range(Some("garbage"), LEN), RangeSel::Full);
    }
}
