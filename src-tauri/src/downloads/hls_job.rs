//! Fetch HLS playlists/segments through the existing secure net stack, stage locally.

use crate::net::{fetch_bytes, fetch_bytes_with_url};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub struct ProgressFn {
    pub inner: Arc<dyn Fn(u32, u32, u64) + Send + Sync>,
}

impl ProgressFn {
    pub fn call(&self, done: u32, total: u32, bytes: u64) {
        (self.inner)(done, total, bytes);
    }
}

fn absolutize(base: &str, target: &str) -> String {
    if target.starts_with("http://") || target.starts_with("https://") {
        return target.to_string();
    }
    if let Ok(b) = url::Url::parse(base) {
        if let Ok(j) = b.join(target) {
            return j.to_string();
        }
    }
    target.to_string()
}

fn extract_uri(attr_line: &str) -> Option<String> {
    let upper = attr_line.to_ascii_uppercase();
    let idx = upper.find("URI=\"")?;
    let rest = &attr_line[idx + 5..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn is_master_playlist(text: &str) -> bool {
    text.lines().any(|l| l.trim_start().starts_with("#EXT-X-STREAM-INF:"))
}

fn first_variant_url(base: &str, text: &str) -> Option<String> {
    let mut after_inf = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with("#EXT-X-STREAM-INF:") {
            after_inf = true;
            continue;
        }
        if after_inf {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            return Some(absolutize(base, line));
        }
    }
    None
}

struct MediaAssets {
    playlist_text: String,
    key_url: Option<String>,
    map_url: Option<String>,
    segment_urls: Vec<String>,
}

fn parse_media_playlist(base: &str, text: &str) -> Result<MediaAssets, String> {
    let mut key_url = None;
    let mut map_url = None;
    let mut segment_urls = Vec::new();
    for raw in text.trim_start_matches('\u{feff}').lines() {
        let line = raw.trim();
        if line.starts_with("#EXT-X-KEY:") {
            if !line.to_ascii_uppercase().contains("METHOD=NONE") {
                if let Some(uri) = extract_uri(line) {
                    key_url = Some(absolutize(base, &uri));
                }
            }
            continue;
        }
        if line.starts_with("#EXT-X-MAP:") {
            if let Some(uri) = extract_uri(line) {
                map_url = Some(absolutize(base, &uri));
            }
            continue;
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        segment_urls.push(absolutize(base, line));
    }
    if segment_urls.is_empty() {
        return Err("播放列表没有媒体分片".into());
    }
    let _ = base;
    Ok(MediaAssets {
        playlist_text: text.to_string(),
        key_url,
        map_url,
        segment_urls,
    })
}

async fn load_media_assets(stream_url: &str) -> Result<MediaAssets, String> {
    let (final_url, _, bytes) = fetch_bytes_with_url(stream_url).await?;
    let text = std::str::from_utf8(&bytes).map_err(|_| "播放列表不是 UTF-8 文本")?;
    let text = text.trim_start_matches('\u{feff}');
    if !text.starts_with("#EXTM3U") {
        return Err("响应不是 HLS 播放列表".into());
    }
    if is_master_playlist(text) {
        let variant = first_variant_url(&final_url, text).ok_or("主播放列表无可用变体")?;
        let (v_url, _, v_bytes) = fetch_bytes_with_url(&variant).await?;
        let v_text = std::str::from_utf8(&v_bytes).map_err(|_| "变体播放列表不是 UTF-8 文本")?;
        return parse_media_playlist(&v_url, v_text);
    }
    parse_media_playlist(&final_url, text)
}

fn rewrite_local_playlist(assets: &MediaAssets, key_name: &str, map_name: Option<&str>, seg_ext: &str) -> String {
    let mut out = String::with_capacity(assets.playlist_text.len() + 256);
    let mut seg_i = 0usize;
    for raw in assets.playlist_text.trim_start_matches('\u{feff}').lines() {
        let line = raw.trim_end();
        if line.starts_with("#EXT-X-KEY:") {
            if line.to_ascii_uppercase().contains("METHOD=NONE") {
                out.push_str(line);
            } else if let Some(uri) = extract_uri(line) {
                out.push_str(&line.replacen(&format!("URI=\"{uri}\""), &format!("URI=\"{key_name}\""), 1));
            } else {
                out.push_str(line);
            }
        } else if line.starts_with("#EXT-X-MAP:") {
            if let (Some(name), Some(uri)) = (map_name, extract_uri(line)) {
                out.push_str(&line.replacen(&format!("URI=\"{uri}\""), &format!("URI=\"{name}\""), 1));
            } else {
                out.push_str(line);
            }
        } else if !line.is_empty() && !line.starts_with('#') {
            let name = format!("seg_{seg_i:05}.{seg_ext}");
            seg_i += 1;
            out.push_str(&name);
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

async fn write_url_file(url: &str, path: &Path, cancel: &AtomicBool) -> Result<u64, String> {
    if cancel.load(Ordering::Acquire) {
        return Err("已取消".into());
    }
    let (_ctype, bytes) = fetch_bytes(url).await?;
    if cancel.load(Ordering::Acquire) {
        return Err("已取消".into());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建临时目录失败：{e}"))?;
    }
    std::fs::write(path, &bytes).map_err(|e| format!("写入分片失败：{e}"))?;
    Ok(bytes.len() as u64)
}

/// Download stream into `work_dir` and remux to `output_mp4`.
pub async fn download_stream_to_mp4(
    stream_url: &str,
    work_dir: &Path,
    output_mp4: &Path,
    cancel: Arc<AtomicBool>,
    progress: Option<ProgressFn>,
) -> Result<u64, String> {
    let _ = std::fs::remove_dir_all(work_dir);
    std::fs::create_dir_all(work_dir).map_err(|e| format!("创建临时目录失败：{e}"))?;

    let assets = load_media_assets(stream_url).await?;
    let total = assets.segment_urls.len() as u32
        + u32::from(assets.key_url.is_some())
        + u32::from(assets.map_url.is_some());
    let mut done = 0u32;
    let mut bytes_total = 0u64;

    let key_name = "key.bin";
    if let Some(ref key_url) = assets.key_url {
        bytes_total += write_url_file(key_url, &work_dir.join(key_name), &cancel).await?;
        done += 1;
        if let Some(ref p) = progress {
            p.call(done, total.max(1), bytes_total);
        }
    }

    let map_name = "init.mp4";
    let has_map = if let Some(ref map_url) = assets.map_url {
        bytes_total += write_url_file(map_url, &work_dir.join(map_name), &cancel).await?;
        done += 1;
        if let Some(ref p) = progress {
            p.call(done, total.max(1), bytes_total);
        }
        true
    } else {
        false
    };

    let seg_ext = if has_map { "m4s" } else { "ts" };
    for (i, seg_url) in assets.segment_urls.iter().enumerate() {
        let name = format!("seg_{i:05}.{seg_ext}");
        bytes_total += write_url_file(seg_url, &work_dir.join(&name), &cancel).await?;
        done += 1;
        if let Some(ref p) = progress {
            p.call(done, total.max(1), bytes_total);
        }
    }

    let local_pl = rewrite_local_playlist(&assets, key_name, has_map.then_some(map_name), seg_ext);
    let pl_path = work_dir.join("index.m3u8");
    std::fs::write(&pl_path, local_pl.as_bytes()).map_err(|e| format!("写入本地播放列表失败：{e}"))?;

    if cancel.load(Ordering::Acquire) {
        return Err("已取消".into());
    }

    let out = output_mp4.to_path_buf();
    let pl = pl_path.clone();
    let final_path = tokio::task::spawn_blocking(move || super::remux::remux_hls_to_mp4(&pl, &out))
        .await
        .map_err(|e| format!("转封装任务失败：{e}"))??;

    let meta = std::fs::metadata(&final_path).map_err(|e| format!("读取输出文件失败：{e}"))?;
    // Encode actual relative file name after the series dir via a side channel file when
    // the fallback packs HLS instead of a single MP4.
    if final_path != output_mp4 {
        let marker = output_mp4.with_extension("mp4.actual");
        let name = final_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("index.m3u8");
        // Prefer path relative to series directory (parent of intended mp4).
        let rel = if let Some(series) = output_mp4.parent() {
            final_path
                .strip_prefix(series)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| {
                    let stem = output_mp4
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("episode");
                    format!("{stem}/{name}")
                })
        } else {
            name.to_string()
        };
        let _ = std::fs::write(marker, rel.as_bytes());
    }
    Ok(meta.len())
}

pub fn pick_play_url(info: &Value, prefer_hevc: bool) -> Option<String> {
    let non_empty = |v: Option<&Value>| {
        v.and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let streams = info.get("streams");
    if prefer_hevc {
        if let Some(u) = non_empty(streams.and_then(|s| s.get("hevc"))) {
            return Some(u);
        }
        if let Some(u) = non_empty(info.get("video_url_hevc")) {
            return Some(u);
        }
    }
    if let Some(u) = non_empty(streams.and_then(|s| s.get("main"))) {
        return Some(u);
    }
    if let Some(u) = non_empty(info.get("video_url")) {
        return Some(u);
    }
    if let Some(u) = non_empty(streams.and_then(|s| s.get("hevc"))) {
        return Some(u);
    }
    non_empty(info.get("video_url_hevc"))
}

pub async fn fetch_poster_jpeg(cover_url: &str, dest: &Path) -> Result<(), String> {
    if cover_url.trim().is_empty() {
        return Ok(());
    }
    if dest.is_file() {
        return Ok(());
    }
    let encoded = utf8_percent_encode(cover_url, NON_ALPHANUMERIC).to_string();
    let query = format!("u={encoded}");
    let resp = crate::media::handle("/img", &query, crate::media::LOCAL_ORIGIN, None).await;
    if resp.status().as_u16() != 200 {
        return Err("封面下载失败".into());
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建剧目录失败：{e}"))?;
    }
    std::fs::write(dest, resp.body()).map_err(|e| format!("写入封面失败：{e}"))?;
    Ok(())
}

pub fn ensure_series_folder(root: &Path, folder: &str) -> Result<PathBuf, String> {
    let rel = PathBuf::from(folder);
    let path = super::layout::resolve_under_root(root, &rel)?;
    std::fs::create_dir_all(&path).map_err(|e| format!("创建剧目录失败：{e}"))?;
    Ok(path)
}
