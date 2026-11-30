//! Tauri commands for offline downloads.

use super::index::{EpisodeRecord, SeriesRecord};
use super::queue::{self, DownloadJob};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::AppHandle;

struct WritableCache {
    path: PathBuf,
    writable: bool,
    checked_at: Instant,
}

static WRITABLE_CACHE: Mutex<Option<WritableCache>> = Mutex::new(None);
const WRITABLE_CACHE_TTL: Duration = Duration::from_secs(30);

fn invalidate_writable_cache() {
    if let Ok(mut guard) = WRITABLE_CACHE.lock() {
        *guard = None;
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadRootInfo {
    pub path: String,
    pub custom: bool,
    /// Desktop native folder dialog available.
    pub can_pick: bool,
    /// Whether the app currently has write permission to this root.
    pub writable: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadRootPreset {
    pub id: String,
    pub label: String,
    pub path: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadLibrary {
    pub series: Vec<SeriesRecord>,
    pub episodes: Vec<EpisodeRecord>,
    pub jobs: Vec<DownloadJob>,
    pub root: DownloadRootInfo,
    pub presets: Vec<DownloadRootPreset>,
}

/// 文件系统探测/递归删除/整库序列化都是阻塞调用，不能占着 IPC 异步线程。
async fn blocking<T, F>(f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| format!("后台任务失败：{e}"))?
}

fn can_native_pick() -> bool {
    cfg!(all(
        not(target_os = "android"),
        not(target_os = "ios"),
        not(target_env = "ohos")
    ))
}

fn probe_dir_writable(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".hghubx_write_probe");
    if std::fs::write(&probe, b"1").is_err() {
        return false;
    }
    let _ = std::fs::remove_file(&probe);
    true
}

fn is_dir_writable(dir: &Path) -> bool {
    if let Ok(guard) = WRITABLE_CACHE.lock() {
        if let Some(cache) = guard.as_ref() {
            if cache.path == dir && cache.checked_at.elapsed() < WRITABLE_CACHE_TTL {
                return cache.writable;
            }
        }
    }
    let writable = probe_dir_writable(dir);
    if let Ok(mut guard) = WRITABLE_CACHE.lock() {
        *guard = Some(WritableCache {
            path: dir.to_path_buf(),
            writable,
            checked_at: Instant::now(),
        });
    }
    writable
}

fn root_info() -> Result<DownloadRootInfo, String> {
    let root_path = super::INDEX.root()?;
    Ok(DownloadRootInfo {
        path: root_path.to_string_lossy().into_owned(),
        custom: super::INDEX.is_custom_root(),
        can_pick: can_native_pick(),
        writable: is_dir_writable(&root_path),
    })
}

fn root_presets() -> Vec<DownloadRootPreset> {
    #[cfg(target_os = "android")]
    {
        return vec![
            DownloadRootPreset {
                id: "download".into(),
                label: "系统「下载」".into(),
                path: "/storage/emulated/0/Download/HGhubX".into(),
            },
            DownloadRootPreset {
                id: "movies".into(),
                label: "系统「影片」".into(),
                path: "/storage/emulated/0/Movies/HGhubX".into(),
            },
            DownloadRootPreset {
                id: "documents".into(),
                label: "系统「文档」".into(),
                path: "/storage/emulated/0/Documents/HGhubX".into(),
            },
            DownloadRootPreset {
                id: "sdcard-download".into(),
                label: "SD 卡下载".into(),
                path: "/sdcard/Download/HGhubX".into(),
            },
        ];
    }
    #[cfg(not(target_os = "android"))]
    {
        let Ok(default) = super::INDEX.default_root() else {
            return Vec::new();
        };
        vec![DownloadRootPreset {
            id: "default".into(),
            label: "默认目录".into(),
            path: default.to_string_lossy().into_owned(),
        }]
    }
}

#[tauri::command]
pub async fn download_root() -> Result<DownloadRootInfo, String> {
    blocking(root_info).await
}

#[tauri::command]
pub fn download_root_presets() -> Result<Vec<DownloadRootPreset>, String> {
    Ok(root_presets())
}

/// 更换根目录前要求队列为空：任务按开始时的根目录写盘，运行中换目录只会让用户困惑。
/// 已完成的下载记录自带落盘根目录，换目录后仍可播放与删除。
fn ensure_no_active_jobs() -> Result<(), String> {
    if queue::has_active_jobs() {
        return Err("有下载任务进行中，请等待完成或先取消后再更换下载目录".into());
    }
    Ok(())
}

#[tauri::command]
pub async fn download_set_root(path: Option<String>) -> Result<DownloadRootInfo, String> {
    blocking(move || set_root_blocking(path)).await
}

fn set_root_blocking(path: Option<String>) -> Result<DownloadRootInfo, String> {
    ensure_no_active_jobs()?;
    let next = match path {
        None => None,
        Some(p) => {
            let trimmed = p.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(PathBuf::from(trimmed))
            }
        }
    };
    if let Some(ref p) = next {
        if let Err(e) = std::fs::create_dir_all(p) {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                return Err("没有该目录的写入权限，请先授予存储权限".into());
            }
            return Err(format!("无法使用该目录：{e}"));
        }
        if !is_dir_writable(p) {
            return Err("没有该目录的写入权限，请先授予存储权限".into());
        }
    }
    let _ = super::INDEX.set_root(next)?;
    invalidate_writable_cache();
    root_info()
}

#[tauri::command]
pub fn download_pick_root() -> Result<DownloadRootInfo, String> {
    ensure_no_active_jobs()?;
    #[cfg(all(
        not(target_os = "android"),
        not(target_os = "ios"),
        not(target_env = "ohos")
    ))]
    {
        let picked = rfd::FileDialog::new()
            .set_title("选择下载目录")
            .pick_folder()
            .ok_or_else(|| "未选择目录".to_string())?;
        std::fs::create_dir_all(&picked).map_err(|e| format!("无法使用该目录：{e}"))?;
        let _ = super::INDEX.set_root(Some(picked))?;
        invalidate_writable_cache();
        return root_info();
    }
    #[cfg(any(target_os = "android", target_os = "ios", target_env = "ohos"))]
    {
        Err("请从常用目录列表中选择".into())
    }
}

#[tauri::command]
pub fn download_open_root(app: AppHandle) -> Result<(), String> {
    let path = super::INDEX.root()?;
    std::fs::create_dir_all(&path).map_err(|e| format!("打开下载目录失败：{e}"))?;
    #[cfg(all(
        not(target_os = "android"),
        not(target_os = "ios"),
        not(target_env = "ohos")
    ))]
    {
        use tauri_plugin_opener::OpenerExt;
        app.opener()
            .open_path(path.to_string_lossy().as_ref(), None::<&str>)
            .map_err(|e| format!("打开下载目录失败：{e}"))?;
        return Ok(());
    }
    #[cfg(any(target_os = "android", target_os = "ios", target_env = "ohos"))]
    {
        let _ = app;
        let _ = path;
        Err("当前平台请在系统文件应用中查看应用数据目录".into())
    }
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnqueueRequest {
    pub source_id: String,
    pub video_id: i64,
    pub title: String,
    pub cover_url: Option<String>,
    pub episodes: Vec<u32>,
    pub prefer_hevc: Option<bool>,
    pub description: Option<String>,
    pub tags: Option<Vec<String>>,
    pub score: Option<f64>,
    pub author: Option<String>,
    pub episode_count: Option<u32>,
    pub finished: Option<bool>,
}

#[tauri::command]
pub async fn download_enqueue(app: AppHandle, req: EnqueueRequest) -> Result<Vec<DownloadJob>, String> {
    blocking(move || enqueue_blocking(app, req)).await
}

fn enqueue_blocking(app: AppHandle, req: EnqueueRequest) -> Result<Vec<DownloadJob>, String> {
    queue::enqueue(
        app,
        req.source_id,
        req.video_id,
        req.title,
        req.cover_url,
        req.episodes,
        req.prefer_hevc.unwrap_or(false),
        queue::EnqueueMeta {
            description: req.description,
            tags: req.tags.unwrap_or_default(),
            score: req.score,
            author: req.author,
            episode_count: req.episode_count,
            finished: req.finished,
        },
    )
}

#[tauri::command]
pub async fn download_list() -> Result<DownloadLibrary, String> {
    blocking(|| {
        Ok(DownloadLibrary {
            series: super::INDEX.list_series(),
            episodes: super::INDEX.all_episodes(),
            jobs: queue::list_jobs(),
            root: root_info()?,
            presets: root_presets(),
        })
    })
    .await
}

#[tauri::command]
pub fn download_cancel(app: AppHandle, job_id: String) -> Result<(), String> {
    queue::cancel_job(&app, &job_id)
}

#[tauri::command]
pub fn download_cancel_series(app: AppHandle, source_id: String, video_id: i64) -> Result<(), String> {
    queue::cancel_series(&app, &source_id, video_id)
}

#[tauri::command]
pub async fn download_delete_episode(source_id: String, video_id: i64, ep: u32) -> Result<(), String> {
    blocking(move || delete_episode_blocking(source_id, video_id, ep)).await
}

fn delete_episode_blocking(source_id: String, video_id: i64, ep: u32) -> Result<(), String> {
    let _ = queue::purge_episode(&source_id, video_id, ep);
    if let Some(rec) = super::INDEX.remove_episode(&source_id, video_id, ep)? {
        if let Ok(path) = super::INDEX.resolve_episode_path(&rec) {
            if rec.file_name.ends_with("/index.m3u8") {
                if let Some(pack_dir) = path.parent() {
                    let _ = std::fs::remove_dir_all(pack_dir);
                }
            } else {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn download_delete_series(source_id: String, video_id: i64) -> Result<(), String> {
    blocking(move || delete_series_blocking(source_id, video_id)).await
}

fn delete_series_blocking(source_id: String, video_id: i64) -> Result<(), String> {
    let _ = queue::purge_series(&source_id, video_id);
    let (removed_series, removed_eps) = super::INDEX.remove_series(&source_id, video_id)?;
    // 同一部剧的集可能分布在多个目录（旧版本曾把后续集写进 `剧名 (id)`；换过下载目录后
    // 还会分布在多个根目录），按各记录自带的根目录逐个清理。
    let mut folders: Vec<(String, String)> = Vec::new();
    if let Some(series) = removed_series {
        folders.push((series.root, series.folder));
    }
    for rec in removed_eps {
        if let Ok(path) = super::INDEX.resolve_episode_path(&rec) {
            if rec.file_name.ends_with("/index.m3u8") {
                if let Some(pack_dir) = path.parent() {
                    let _ = std::fs::remove_dir_all(pack_dir);
                }
            } else {
                let _ = std::fs::remove_file(path);
            }
        }
        folders.push((rec.root, rec.folder));
    }
    folders.retain(|(_, f)| !f.is_empty());
    folders.sort();
    folders.dedup();
    for (record_root, folder) in folders {
        let Ok(root) = super::INDEX.effective_root(&record_root) else {
            continue;
        };
        // 目录仍被其它剧占用时保留；`resolve_under_root` 拒绝指向下载根的路径。
        if super::INDEX.folder_claimed_by_other(&root.to_string_lossy(), &folder, &source_id, video_id) {
            continue;
        }
        if let Ok(dir) = super::layout::resolve_under_root(&root, std::path::Path::new(&folder)) {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
    Ok(())
}

#[tauri::command]
pub fn download_episode_status(
    source_id: String,
    video_id: i64,
    ep: u32,
) -> Result<Option<EpisodeRecord>, String> {
    Ok(super::INDEX.get_episode(&source_id, video_id, ep).filter(|rec| {
        super::INDEX
            .resolve_episode_path(rec)
            .ok()
            .is_some_and(|p| p.is_file())
    }))
}
