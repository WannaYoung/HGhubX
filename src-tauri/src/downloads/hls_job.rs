//! Fetch HLS playlists/segments through the existing secure net stack, stage locally.

use crate::net::{fetch_bytes, fetch_bytes_with_url};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// 同时在途的分片数。分片通常很小，串行下载时延迟（连接/TLS/首字节）占大头。
const SEGMENT_CONCURRENCY: usize = 4;

pub struct ProgressFn {
    pub inner: Arc<dyn Fn(u32, u32, u64) + Send + Sync>,
}

impl ProgressFn {
    pub fn call(&self, done: u32, total: u32, bytes: u64) {
        (self.inner)(done, total, bytes);
    }
}

/// 下载完成的结果。`actual_name` 仅在没有产出单个 MP4、而是落成本地片包时给出
/// （相对剧目录，如 `剧名_S01E01/index.m3u8`）。
pub struct Fetched {
    pub bytes: u64,
    pub actual_name: Option<String>,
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

/// 取 `KEY=value` 属性（值可带引号，引号内允许逗号，如 `CODECS="avc1.64001f,mp4a.40.2"`）。
fn attr_value(line: &str, key: &str) -> Option<String> {
    let body = line.split_once(':').map(|(_, rest)| rest).unwrap_or(line);
    let mut rest = body;
    while !rest.is_empty() {
        let (name, after) = rest.split_once('=')?;
        let (value, next) = if let Some(quoted) = after.strip_prefix('"') {
            let end = quoted.find('"')?;
            (&quoted[..end], quoted[end + 1..].trim_start_matches(','))
        } else {
            match after.split_once(',') {
                Some((v, n)) => (v, n),
                None => (after, ""),
            }
        };
        if name.trim().eq_ignore_ascii_case(key) {
            return Some(value.trim().to_string());
        }
        rest = next;
    }
    None
}

fn is_master_playlist(text: &str) -> bool {
    text.lines().any(|l| l.trim_start().starts_with("#EXT-X-STREAM-INF:"))
}

/// 主播放列表选变体：按偏好编码过滤后取带宽最高者；没有可比信息时退回第一个。
/// `prefer_hevc` 时优先 hvc1/hev1，否则优先非 HEVC（兼容性更好）；偏好的编码不存在则不过滤。
fn pick_variant_url(base: &str, text: &str, prefer_hevc: bool) -> Option<String> {
    struct Variant {
        url: String,
        bandwidth: u64,
        hevc: bool,
    }
    let mut variants: Vec<Variant> = Vec::new();
    let mut pending: Option<(u64, bool)> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with("#EXT-X-STREAM-INF:") {
            let bandwidth = attr_value(line, "BANDWIDTH")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let hevc = attr_value(line, "CODECS").is_some_and(|c| {
                let c = c.to_ascii_lowercase();
                c.contains("hvc1") || c.contains("hev1")
            });
            pending = Some((bandwidth, hevc));
            continue;
        }
        if let Some((bandwidth, hevc)) = pending {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            variants.push(Variant { url: absolutize(base, line), bandwidth, hevc });
            pending = None;
        }
    }
    let preferred: Vec<&Variant> = variants.iter().filter(|v| v.hevc == prefer_hevc).collect();
    let pool: Vec<&Variant> = if preferred.is_empty() { variants.iter().collect() } else { preferred };
    // `max_by_key` 取同带宽中最后一个；这里要第一个，所以倒序再取最大。
    pool.into_iter().rev().max_by_key(|v| v.bandwidth).map(|v| v.url.clone())
}

struct MediaAssets {
    playlist_text: String,
    base: String,
    /// 去重后的密钥地址，本地文件名为 `key_{index}.bin`。
    key_urls: Vec<String>,
    map_url: Option<String>,
    segment_urls: Vec<String>,
}

fn key_file_name(index: usize) -> String {
    format!("key_{index}.bin")
}

fn parse_media_playlist(base: &str, text: &str) -> Result<MediaAssets, String> {
    let mut key_urls: Vec<String> = Vec::new();
    let mut map_url: Option<String> = None;
    let mut segment_urls = Vec::new();
    for raw in text.trim_start_matches('\u{feff}').lines() {
        let line = raw.trim();
        if line.starts_with("#EXT-X-KEY:") {
            if !line.to_ascii_uppercase().contains("METHOD=NONE") {
                if let Some(uri) = extract_uri(line) {
                    let abs = absolutize(base, &uri);
                    if !key_urls.contains(&abs) {
                        key_urls.push(abs);
                    }
                }
            }
            continue;
        }
        if line.starts_with("#EXT-X-MAP:") {
            if let Some(uri) = extract_uri(line) {
                let abs = absolutize(base, &uri);
                match &map_url {
                    Some(existing) if *existing != abs => {
                        // 多个初始化段（编码参数中途变化）无法安全拼成单个文件，
                        // 与其静默只取最后一个导致花屏，不如明确失败。
                        return Err("暂不支持包含多个初始化段的视频流".into());
                    }
                    _ => map_url = Some(abs),
                }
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
    Ok(MediaAssets {
        playlist_text: text.to_string(),
        base: base.to_string(),
        key_urls,
        map_url,
        segment_urls,
    })
}

async fn load_media_assets(stream_url: &str, prefer_hevc: bool) -> Result<MediaAssets, String> {
    let (final_url, _, bytes) = fetch_bytes_with_url(stream_url).await?;
    let text = std::str::from_utf8(&bytes).map_err(|_| "播放列表不是 UTF-8 文本")?;
    let text = text.trim_start_matches('\u{feff}');
    if !text.starts_with("#EXTM3U") {
        return Err("响应不是 HLS 播放列表".into());
    }
    if is_master_playlist(text) {
        let variant = pick_variant_url(&final_url, text, prefer_hevc).ok_or("主播放列表无可用变体")?;
        let (v_url, _, v_bytes) = fetch_bytes_with_url(&variant).await?;
        let v_text = std::str::from_utf8(&v_bytes).map_err(|_| "变体播放列表不是 UTF-8 文本")?;
        return parse_media_playlist(&v_url, v_text);
    }
    parse_media_playlist(&final_url, text)
}

fn rewrite_local_playlist(assets: &MediaAssets, map_name: Option<&str>, seg_ext: &str) -> String {
    let mut out = String::with_capacity(assets.playlist_text.len() + 256);
    let mut seg_i = 0usize;
    for raw in assets.playlist_text.trim_start_matches('\u{feff}').lines() {
        let line = raw.trim_end();
        if line.starts_with("#EXT-X-KEY:") {
            if line.to_ascii_uppercase().contains("METHOD=NONE") {
                out.push_str(line);
            } else if let Some(uri) = extract_uri(line) {
                let abs = absolutize(&assets.base, &uri);
                let name = assets
                    .key_urls
                    .iter()
                    .position(|k| *k == abs)
                    .map(key_file_name)
                    .unwrap_or_else(|| key_file_name(0));
                out.push_str(&line.replacen(&format!("URI=\"{uri}\""), &format!("URI=\"{name}\""), 1));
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

/// 并发下载 `jobs`（本地路径, 远端地址），任一失败或取消即中止其余任务。
/// `on_done(字节数)` 在每个文件完成时调用。
async fn download_files(
    jobs: Vec<(PathBuf, String)>,
    cancel: &Arc<AtomicBool>,
    mut on_done: impl FnMut(u64),
) -> Result<(), String> {
    let mut set = tokio::task::JoinSet::new();
    let mut queue = jobs.into_iter();
    loop {
        while set.len() < SEGMENT_CONCURRENCY {
            let Some((path, url)) = queue.next() else { break };
            let cancel = cancel.clone();
            set.spawn(async move { write_url_file(&url, &path, &cancel).await });
        }
        let Some(joined) = set.join_next().await else {
            return Ok(());
        };
        match joined {
            Ok(Ok(bytes)) => on_done(bytes),
            Ok(Err(e)) => {
                set.abort_all();
                return Err(e);
            }
            Err(_) => {
                set.abort_all();
                return Err("下载分片任务异常中止".into());
            }
        }
    }
}

/// Download stream into `work_dir` and remux to `output_mp4`.
/// `on_remux` 在分片全部落盘、开始转封装之前调用，用于切换任务状态。
pub async fn download_stream_to_mp4(
    stream_url: &str,
    prefer_hevc: bool,
    work_dir: &Path,
    output_mp4: &Path,
    cancel: Arc<AtomicBool>,
    progress: Option<ProgressFn>,
    on_remux: impl Fn(),
) -> Result<Fetched, String> {
    let _ = std::fs::remove_dir_all(work_dir);
    std::fs::create_dir_all(work_dir).map_err(|e| format!("创建临时目录失败：{e}"))?;

    let assets = load_media_assets(stream_url, prefer_hevc).await?;
    let total = (assets.segment_urls.len() + assets.key_urls.len() + usize::from(assets.map_url.is_some())) as u32;
    let mut done = 0u32;
    let mut bytes_total = 0u64;

    let map_name = "init.mp4";
    let has_map = assets.map_url.is_some();
    let seg_ext = if has_map { "m4s" } else { "ts" };

    // 密钥与初始化段排在队首，随后是分片；任务按顺序入池并发执行。
    let mut jobs: Vec<(PathBuf, String)> = assets
        .key_urls
        .iter()
        .enumerate()
        .map(|(i, url)| (work_dir.join(key_file_name(i)), url.clone()))
        .collect();
    if let Some(ref map_url) = assets.map_url {
        jobs.push((work_dir.join(map_name), map_url.clone()));
    }
    for (i, seg_url) in assets.segment_urls.iter().enumerate() {
        jobs.push((work_dir.join(format!("seg_{i:05}.{seg_ext}")), seg_url.clone()));
    }
    download_files(jobs, &cancel, |bytes| {
        bytes_total += bytes;
        done += 1;
        if let Some(ref p) = progress {
            p.call(done, total.max(1), bytes_total);
        }
    })
    .await?;

    let local_pl = rewrite_local_playlist(&assets, has_map.then_some(map_name), seg_ext);
    let pl_path = work_dir.join("index.m3u8");
    std::fs::write(&pl_path, local_pl.as_bytes()).map_err(|e| format!("写入本地播放列表失败：{e}"))?;

    if cancel.load(Ordering::Acquire) {
        return Err("已取消".into());
    }

    on_remux();
    let out = output_mp4.to_path_buf();
    let pl = pl_path.clone();
    let remux_cancel = cancel.clone();
    let final_path = tokio::task::spawn_blocking(move || super::remux::remux_hls_to_mp4(&pl, &out, &remux_cancel))
        .await
        .map_err(|e| format!("转封装任务失败：{e}"))??;

    let meta = std::fs::metadata(&final_path).map_err(|e| format!("读取输出文件失败：{e}"))?;
    // 没有产出单个 MP4（无 ffmpeg 且 TS 解析失败）时落成本地片包，把相对剧目录的路径带回去。
    let actual_name = (final_path != output_mp4).then(|| {
        let name = final_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("index.m3u8");
        if let Some(series) = output_mp4.parent() {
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
        }
    });
    Ok(Fetched { bytes: meta.len(), actual_name })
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

#[cfg(test)]
mod variant_tests {
    use super::pick_variant_url;

    #[test]
    fn pick_variant_prefers_hevc_when_requested_else_highest_bandwidth() {
        let text = r#"#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=800000,CODECS="avc1.4d401f"
http://ex/low.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2000000,CODECS="hvc1.1.6.L93.B0"
http://ex/hevc.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=3000000,CODECS="avc1.640028"
http://ex/high.m3u8
"#;
        let hevc = pick_variant_url("http://ex/master.m3u8", text, true).unwrap();
        assert!(hevc.contains("hevc"), "{hevc}");
        let high = pick_variant_url("http://ex/master.m3u8", text, false).unwrap();
        assert!(high.contains("high"), "{high}");
    }
}
