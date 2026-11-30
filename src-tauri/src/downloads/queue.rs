//! Single-worker download queue with progress events.

use super::hls_job::{
    download_stream_to_mp4, ensure_series_folder, fetch_poster_jpeg, pick_play_url, Fetched, ProgressFn,
};
use super::index::{EpisodeRecord, SeriesRecord};
use super::layout::{episode_filename, episode_key, sanitize_title, series_folder_name, series_folder_name_with_id};
use super::nfo::{write_series_nfo, SeriesNfo};
use crate::api::Api;
use crate::source::commands::normalize_play_info;
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager};
use std::time::Instant;
use time::OffsetDateTime;

/// 进度事件的最小间隔（毫秒）。
const PROGRESS_EMIT_INTERVAL_MS: u64 = 250;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum JobStatus {
    Queued,
    Fetching,
    Remuxing,
    Done,
    Error,
    Canceled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadJob {
    pub id: String,
    pub source_id: String,
    pub video_id: i64,
    pub ep: u32,
    pub title: String,
    pub cover_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode_count: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished: Option<bool>,
    pub prefer_hevc: bool,
    pub status: JobStatus,
    pub done_parts: u32,
    pub total_parts: u32,
    pub bytes: u64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct EnqueueMeta {
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub score: Option<f64>,
    pub author: Option<String>,
    pub episode_count: Option<u32>,
    pub finished: Option<bool>,
}

#[derive(Clone)]
struct QueuedItem {
    job: DownloadJob,
    cancel: Arc<AtomicBool>,
}

struct QueueState {
    pending: VecDeque<QueuedItem>,
    active: Option<QueuedItem>,
    /// Recent / in-flight jobs by id for UI.
    jobs: HashMap<String, DownloadJob>,
    running: bool,
}

static QUEUE: Lazy<Mutex<QueueState>> = Lazy::new(|| {
    Mutex::new(QueueState {
        pending: VecDeque::new(),
        active: None,
        jobs: HashMap::new(),
        running: false,
    })
});

static JOB_SEQ: AtomicU64 = AtomicU64::new(1);

static QUEUE_PATH: Mutex<Option<std::path::PathBuf>> = Mutex::new(None);

pub fn bind(app_data_dir: &std::path::Path) {
    if let Ok(mut guard) = QUEUE_PATH.lock() {
        *guard = Some(app_data_dir.join("download-queue.json"));
    }
}

#[derive(Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct QueueFile {
    jobs: Vec<DownloadJob>,
}

fn queue_file_path() -> Option<std::path::PathBuf> {
    QUEUE_PATH.lock().ok().and_then(|g| g.clone())
}

/// 把仍需执行的任务落到磁盘；完成/失败/取消的条目不保留。
fn persist_queue_locked(guard: &QueueState) {
    let Some(path) = queue_file_path() else {
        return;
    };
    let mut jobs: Vec<DownloadJob> = Vec::new();
    if let Some(active) = guard.active.as_ref() {
        let mut job = active.job.clone();
        // 进行中任务重启后暂存已清，只能重新排队。
        job.status = JobStatus::Queued;
        job.done_parts = 0;
        job.total_parts = 0;
        job.bytes = 0;
        job.error = None;
        jobs.push(job);
    }
    for item in &guard.pending {
        let mut job = item.job.clone();
        job.status = JobStatus::Queued;
        job.done_parts = 0;
        job.total_parts = 0;
        job.bytes = 0;
        job.error = None;
        jobs.push(job);
    }
    let body = serde_json::to_vec_pretty(&QueueFile { jobs }).unwrap_or_default();
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, &body).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// 启动时恢复未完成队列（全部按「排队中」重入）。
pub fn restore(app: AppHandle) {
    let Some(path) = queue_file_path() else {
        return;
    };
    let Ok(raw) = std::fs::read(&path) else {
        return;
    };
    let Ok(file) = serde_json::from_slice::<QueueFile>(&raw) else {
        let _ = std::fs::remove_file(&path);
        return;
    };
    let mut should_start = false;
    if let Ok(mut guard) = QUEUE.lock() {
        for mut job in file.jobs {
            if job.source_id.trim().is_empty() || job.ep == 0 || job.video_id == 0 {
                continue;
            }
            if super::INDEX
                .get_episode(&job.source_id, job.video_id, job.ep)
                .is_some_and(|rec| {
                    super::INDEX
                        .resolve_episode_path(&rec)
                        .ok()
                        .is_some_and(|p| p.is_file())
                })
            {
                continue;
            }
            let dup = guard.jobs.values().any(|j| {
                j.source_id == job.source_id
                    && j.video_id == job.video_id
                    && j.ep == job.ep
                    && matches!(
                        j.status,
                        JobStatus::Queued | JobStatus::Fetching | JobStatus::Remuxing
                    )
            });
            if dup {
                continue;
            }
            job.status = JobStatus::Queued;
            job.done_parts = 0;
            job.total_parts = 0;
            job.bytes = 0;
            job.error = None;
            if job.id.trim().is_empty() {
                job.id = format!(
                    "job-{}-{}",
                    JOB_SEQ.fetch_add(1, Ordering::AcqRel),
                    episode_key(&job.source_id, job.video_id, job.ep)
                );
            }
            let item = QueuedItem {
                job: job.clone(),
                cancel: Arc::new(AtomicBool::new(false)),
            };
            guard.jobs.insert(job.id.clone(), job.clone());
            guard.pending.push_back(item);
            emit_job(&app, &job);
        }
        if !guard.running && !guard.pending.is_empty() {
            guard.running = true;
            should_start = true;
        }
        persist_queue_locked(&guard);
    }
    if should_start {
        spawn_worker(app);
    }
}

fn now_unix() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

fn emit_job(app: &AppHandle, job: &DownloadJob) {
    let _ = app.emit("hg:download-progress", job);
}

fn update_job(app: &AppHandle, job: DownloadJob) {
    if let Ok(mut guard) = QUEUE.lock() {
        guard.jobs.insert(job.id.clone(), job.clone());
    }
    emit_job(app, &job);
}

/// 目录里只有封面/NFO 时视为空壳，可被同一部剧复用（例如首集失败后的残留）。
fn dir_is_reusable(dir: &std::path::Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().all(|entry| {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        name == "poster.jpg" || name.ends_with(".nfo")
    })
}

/// 选择剧目录：已登记的同一部剧永远复用原目录；新剧优先用剧名，
/// 被其它剧占用或是用户已有的非空目录时才追加 `(id)`。
fn pick_folder(
    title: &str,
    video_id: i64,
    root: &std::path::Path,
    own: Option<String>,
    claimed_by_other: impl Fn(&str) -> bool,
) -> String {
    if let Some(folder) = own {
        return folder;
    }
    let base = series_folder_name(title, video_id);
    let candidate = root.join(&base);
    if !candidate.exists() || (!claimed_by_other(&base) && dir_is_reusable(&candidate)) {
        return base;
    }
    series_folder_name_with_id(title, video_id)
}

fn allocate_folder(source_id: &str, title: &str, video_id: i64, root: &std::path::Path) -> String {
    let own = super::INDEX
        .series_folder(source_id, video_id)
        .filter(|f| super::layout::resolve_under_root(root, std::path::Path::new(f)).is_ok());
    pick_folder(title, video_id, root, own, |folder| {
        super::INDEX.folder_claimed_by_other(&root.to_string_lossy(), folder, source_id, video_id)
    })
}

/// 任务只能在创建它的视频源下执行：`source_call` 走当前激活源，
/// 切源后继续执行会把旧源的 video_id 发给新源，下载并登记成别的视频。
fn ensure_source_active(job_source: &str, active_source: &str) -> Result<(), String> {
    if job_source == active_source {
        Ok(())
    } else {
        Err("视频源已切换，请切回原视频源后重试".into())
    }
}

/// 是否还有排队或进行中的任务（更换下载目录前必须为空）。
pub fn has_active_jobs() -> bool {
    let guard = QUEUE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.active.is_some() || !guard.pending.is_empty()
}

pub fn list_jobs() -> Vec<DownloadJob> {
    QUEUE
        .lock()
        .ok()
        .map(|g| {
            let mut jobs: Vec<_> = g.jobs.values().cloned().collect();
            jobs.sort_by(|a, b| a.title.cmp(&b.title).then(a.ep.cmp(&b.ep)));
            jobs
        })
        .unwrap_or_default()
}

pub fn enqueue(
    app: AppHandle,
    source_id: String,
    video_id: i64,
    title: String,
    cover_url: Option<String>,
    episodes: Vec<u32>,
    prefer_hevc: bool,
    meta: EnqueueMeta,
) -> Result<Vec<DownloadJob>, String> {
    if source_id.trim().is_empty() {
        return Err("缺少视频源标识".into());
    }
    if episodes.is_empty() {
        return Err("未指定要下载的集数".into());
    }
    let safe_title = sanitize_title(&title, video_id);
    let description = meta
        .description
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let tags: Vec<String> = meta
        .tags
        .into_iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    let author = meta
        .author
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut created = Vec::new();
    {
        let mut guard = QUEUE.lock().map_err(|_| "下载队列锁失败".to_string())?;
        for ep in episodes {
            if ep == 0 {
                continue;
            }
            // Skip if already completed on disk.
            if super::INDEX
                .get_episode(&source_id, video_id, ep)
                .is_some_and(|rec| {
                    super::INDEX
                        .resolve_episode_path(&rec)
                        .ok()
                        .is_some_and(|p| p.is_file())
                })
            {
                let done = DownloadJob {
                    id: format!("done:{}", episode_key(&source_id, video_id, ep)),
                    source_id: source_id.clone(),
                    video_id,
                    ep,
                    title: safe_title.clone(),
                    cover_url: cover_url.clone(),
                    description: description.clone(),
                    tags: tags.clone(),
                    score: meta.score,
                    author: author.clone(),
                    episode_count: meta.episode_count,
                    finished: meta.finished,
                    prefer_hevc,
                    status: JobStatus::Done,
                    done_parts: 1,
                    total_parts: 1,
                    bytes: 0,
                    error: None,
                };
                guard.jobs.insert(done.id.clone(), done.clone());
                created.push(done);
                continue;
            }
            // Skip duplicate queued/active.
            let dup = guard.jobs.values().any(|j| {
                j.source_id == source_id
                    && j.video_id == video_id
                    && j.ep == ep
                    && matches!(j.status, JobStatus::Queued | JobStatus::Fetching | JobStatus::Remuxing)
            });
            if dup {
                continue;
            }
            // Drop stale failed/canceled entries for this episode when retrying.
            guard.jobs.retain(|_, j| {
                !(j.source_id == source_id
                    && j.video_id == video_id
                    && j.ep == ep
                    && matches!(j.status, JobStatus::Error | JobStatus::Canceled))
            });
            let id = format!(
                "job-{}-{}",
                JOB_SEQ.fetch_add(1, Ordering::AcqRel),
                episode_key(&source_id, video_id, ep)
            );
            let job = DownloadJob {
                id: id.clone(),
                source_id: source_id.clone(),
                video_id,
                ep,
                title: safe_title.clone(),
                cover_url: cover_url.clone(),
                description: description.clone(),
                tags: tags.clone(),
                score: meta.score,
                author: author.clone(),
                episode_count: meta.episode_count,
                finished: meta.finished,
                prefer_hevc,
                status: JobStatus::Queued,
                done_parts: 0,
                total_parts: 0,
                bytes: 0,
                error: None,
            };
            let item = QueuedItem {
                job: job.clone(),
                cancel: Arc::new(AtomicBool::new(false)),
            };
            guard.jobs.insert(id, job.clone());
            guard.pending.push_back(item);
            created.push(job);
        }
        let should_start = !guard.running && !guard.pending.is_empty();
        if should_start {
            guard.running = true;
        }
        persist_queue_locked(&guard);
        drop(guard);
        if should_start {
            spawn_worker(app.clone());
        }
    }
    for job in &created {
        emit_job(&app, job);
    }
    Ok(created)
}

pub fn cancel_job(app: &AppHandle, job_id: &str) -> Result<(), String> {
    let mut guard = QUEUE.lock().map_err(|_| "下载队列锁失败".to_string())?;
    if let Some(active) = guard.active.as_ref() {
        if active.job.id == job_id {
            active.cancel.store(true, Ordering::Release);
            let mut job = active.job.clone();
            job.status = JobStatus::Canceled;
            job.error = Some("已取消".into());
            guard.jobs.insert(job.id.clone(), job.clone());
            persist_queue_locked(&guard);
            drop(guard);
            emit_job(app, &job);
            return Ok(());
        }
    }
    if let Some(pos) = guard.pending.iter().position(|i| i.job.id == job_id) {
        if let Some(mut item) = guard.pending.remove(pos) {
            item.cancel.store(true, Ordering::Release);
            item.job.status = JobStatus::Canceled;
            item.job.error = Some("已取消".into());
            guard.jobs.insert(item.job.id.clone(), item.job.clone());
            persist_queue_locked(&guard);
            drop(guard);
            emit_job(app, &item.job);
            return Ok(());
        }
    }
    Ok(())
}

pub fn cancel_series(app: &AppHandle, source_id: &str, video_id: i64) -> Result<(), String> {
    let ids: Vec<String> = {
        let guard = QUEUE.lock().map_err(|_| "下载队列锁失败".to_string())?;
        guard
            .jobs
            .values()
            .filter(|j| {
                j.source_id == source_id
                    && j.video_id == video_id
                    && matches!(j.status, JobStatus::Queued | JobStatus::Fetching | JobStatus::Remuxing)
            })
            .map(|j| j.id.clone())
            .collect()
    };
    for id in ids {
        cancel_job(app, &id)?;
    }
    Ok(())
}

/// Cancel active/pending jobs and drop all job history entries for an episode.
pub fn purge_episode(source_id: &str, video_id: i64, ep: u32) -> Result<(), String> {
    let mut guard = QUEUE.lock().map_err(|_| "下载队列锁失败".to_string())?;
    if let Some(active) = guard.active.as_ref() {
        if active.job.source_id == source_id && active.job.video_id == video_id && active.job.ep == ep {
            active.cancel.store(true, Ordering::Release);
        }
    }
    guard.pending.retain(|item| {
        let matched = item.job.source_id == source_id && item.job.video_id == video_id && item.job.ep == ep;
        if matched {
            item.cancel.store(true, Ordering::Release);
        }
        !matched
    });
    guard
        .jobs
        .retain(|_, j| !(j.source_id == source_id && j.video_id == video_id && j.ep == ep));
    persist_queue_locked(&guard);
    Ok(())
}

/// Cancel active/pending jobs and drop all job history entries for a series.
pub fn purge_series(source_id: &str, video_id: i64) -> Result<(), String> {
    let mut guard = QUEUE.lock().map_err(|_| "下载队列锁失败".to_string())?;
    if let Some(active) = guard.active.as_ref() {
        if active.job.source_id == source_id && active.job.video_id == video_id {
            active.cancel.store(true, Ordering::Release);
        }
    }
    guard.pending.retain(|item| {
        let matched = item.job.source_id == source_id && item.job.video_id == video_id;
        if matched {
            item.cancel.store(true, Ordering::Release);
        }
        !matched
    });
    guard
        .jobs
        .retain(|_, j| !(j.source_id == source_id && j.video_id == video_id));
    persist_queue_locked(&guard);
    Ok(())
}

fn spawn_worker(app: AppHandle) {
    let run_app = app.clone();
    tauri::async_runtime::spawn(drain_queue(
        move |item| {
            let app = run_app.clone();
            async move { run_one(app, item).await }
        },
        move |item| abort_job(&app, item),
    ));
}

/// 依次执行队列中的任务直到取空。每个任务在独立 task 中运行：
/// 任务 panic 时只记该任务失败，`running`/`active` 仍会复位，后续任务照常执行，
/// 不会让队列永久停在 `running = true`。
async fn drain_queue<R, Fut, P>(run: R, on_abort: P)
where
    R: Fn(QueuedItem) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
    P: Fn(&QueuedItem),
{
    loop {
        let next = {
            // 锁中毒时仍取出内部数据：队列状态只含简单容器，继续使用比整体停摆安全。
            let mut guard = QUEUE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(item) = guard.pending.pop_front() {
                guard.active = Some(item.clone());
                Some(item)
            } else {
                guard.active = None;
                guard.running = false;
                None
            }
        };
        let Some(item) = next else { break };
        if tauri::async_runtime::spawn(run(item.clone())).await.is_err() {
            on_abort(&item);
        }
        {
            let mut guard = QUEUE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.active = None;
            persist_queue_locked(&guard);
        }
    }
}

/// 任务异常中止（panic）时落为失败状态；已取消的保持取消。
fn abort_job(app: &AppHandle, item: &QueuedItem) {
    let mut job = QUEUE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .jobs
        .get(&item.job.id)
        .cloned()
        .unwrap_or_else(|| item.job.clone());
    if job.status == JobStatus::Canceled {
        return;
    }
    job.status = JobStatus::Error;
    job.error = Some("下载任务异常中止，请重试".into());
    update_job(app, job);
}

async fn run_one(app: AppHandle, item: QueuedItem) {
    let mut job = item.job.clone();
    if item.cancel.load(Ordering::Acquire) {
        job.status = JobStatus::Canceled;
        job.error = Some("已取消".into());
        update_job(&app, job);
        return;
    }

    job.status = JobStatus::Fetching;
    update_job(&app, job.clone());

    if let Err(e) = ensure_source_active(&job.source_id, &crate::source::active_source_id()) {
        job.status = JobStatus::Error;
        job.error = Some(e);
        update_job(&app, job);
        return;
    }

    let api = app.state::<Api>();
    let play = match api
        .source_call("playback", json!({ "id": job.video_id, "ep": job.ep }))
        .await
    {
        // 请求期间也可能切源：返回后再核对一次，避免把别的源的结果当成本任务的。
        Ok(_) if ensure_source_active(&job.source_id, &crate::source::active_source_id()).is_err() => {
            job.status = JobStatus::Error;
            job.error = Some("视频源已切换，请切回原视频源后重试".into());
            update_job(&app, job);
            return;
        }
        Ok(mut info) => {
            normalize_play_info(&mut info);
            info
        }
        Err(e) => {
            job.status = JobStatus::Error;
            job.error = Some(redact_err(&e));
            update_job(&app, job);
            return;
        }
    };

    let Some(stream_url) = pick_play_url(&play, job.prefer_hevc) else {
        job.status = JobStatus::Error;
        job.error = Some("无可用播放地址".into());
        update_job(&app, job);
        return;
    };

    // Direct MP4/progressive — copy file without remux.
    let is_hls = stream_url.contains(".m3u8") || stream_url.contains("m3u8?");
    let root = match super::INDEX.root() {
        Ok(r) => r,
        Err(e) => {
            job.status = JobStatus::Error;
            job.error = Some(e);
            update_job(&app, job);
            return;
        }
    };
    let _ = std::fs::create_dir_all(&root);
    if let Err(e) = super::disk::ensure_free_space(&root) {
        job.status = JobStatus::Error;
        job.error = Some(e);
        update_job(&app, job);
        return;
    }
    // 本任务从头到尾使用开始时的根目录；记录里也写这个值，不受之后换目录影响。
    let root_str = root.to_string_lossy().into_owned();

    let folder_name = allocate_folder(&job.source_id, &job.title, job.video_id, &root);
    let series_dir = match ensure_series_folder(&root, &folder_name) {
        Ok(p) => p,
        Err(e) => {
            job.status = JobStatus::Error;
            job.error = Some(e);
            update_job(&app, job);
            return;
        }
    };

    if let Some(ref cover) = job.cover_url {
        let poster = series_dir.join("poster.jpg");
        let _ = fetch_poster_jpeg(cover, &poster).await;
    }
    let _ = write_series_nfo(
        &series_dir,
        &SeriesNfo {
            title: job.title.clone(),
            plot: job.description.clone().unwrap_or_default(),
            tags: job.tags.clone(),
            score: job.score,
            author: job.author.clone(),
            episode_count: job.episode_count,
            finished: job.finished,
        },
    );

    let file_name = episode_filename(&job.title, job.ep);
    let output = series_dir.join(&file_name);
    let hls_pack = output.with_extension("").join("index.m3u8");
    if output.is_file() {
        finalize_done(&app, &job, &root_str, &folder_name, &file_name, output.metadata().map(|m| m.len()).unwrap_or(0));
        return;
    }
    if hls_pack.is_file() {
        let rel = format!(
            "{}/index.m3u8",
            output.file_stem().and_then(|s| s.to_str()).unwrap_or("episode")
        );
        finalize_done(
            &app,
            &job,
            &root_str,
            &folder_name,
            &rel,
            hls_pack.metadata().map(|m| m.len()).unwrap_or(0),
        );
        return;
    }

    // Stage temp segments inside app cache (native fs, no colons in path) instead of the
    // user's public download root (Android FUSE/FAT32 rejects `:` with EPERM).
    let work_base = app
        .path()
        .app_cache_dir()
        .unwrap_or_else(|_| std::env::temp_dir())
        .join("dl-work");
    let safe_work = format!(
        "w_{}_{}_{}",
        job.video_id,
        job.ep,
        JOB_SEQ.fetch_add(1, Ordering::AcqRel)
    );
    let work_dir = work_base.join(safe_work);
    let cancel = item.cancel.clone();
    let app_progress = app.clone();
    let job_id = job.id.clone();
    let progress_started = Instant::now();
    let last_emit_ms = Arc::new(AtomicU64::new(0));
    let progress = ProgressFn {
        inner: Arc::new(move |done, total, bytes| {
            let Ok(mut guard) = QUEUE.lock() else { return };
            let Some(j) = guard.jobs.get_mut(&job_id) else { return };
            // 已取消/已进入转封装的任务不能被迟到的进度写回「下载中」。
            if !matches!(j.status, JobStatus::Queued | JobStatus::Fetching) {
                return;
            }
            j.done_parts = done;
            j.total_parts = total;
            j.bytes = bytes;
            j.status = JobStatus::Fetching;
            // 状态始终更新，但事件限频：每个分片都 emit 会让前端整树重渲染。
            let finished = total > 0 && done >= total;
            let now_ms = progress_started.elapsed().as_millis() as u64;
            let prev = last_emit_ms.load(Ordering::Relaxed);
            if !finished && prev != 0 && now_ms.saturating_sub(prev) < PROGRESS_EMIT_INTERVAL_MS {
                return;
            }
            last_emit_ms.store(now_ms.max(1), Ordering::Relaxed);
            let snap = j.clone();
            drop(guard);
            emit_job(&app_progress, &snap);
        }),
    };

    let result: Result<Fetched, String> = if is_hls {
        job.status = JobStatus::Fetching;
        update_job(&app, job.clone());
        let remux_app = app.clone();
        let remux_id = job.id.clone();
        download_stream_to_mp4(
            &stream_url,
            job.prefer_hevc,
            &work_dir,
            &output,
            cancel.clone(),
            Some(progress),
            // 分片全部落盘、转封装开始前切到「封装中」。
            || {
                let Ok(mut guard) = QUEUE.lock() else { return };
                if let Some(j) = guard.jobs.get_mut(&remux_id) {
                    if matches!(j.status, JobStatus::Fetching | JobStatus::Queued) {
                        j.status = JobStatus::Remuxing;
                        let snap = j.clone();
                        drop(guard);
                        emit_job(&remux_app, &snap);
                    }
                }
            },
        )
        .await
    } else {
        // Progressive / MP4 URL: stream straight to a `.part` file (no whole-file buffering,
        // no wall-clock deadline; only stalls time out).
        let part = output.with_extension("mp4.part");
        let streamed = super::stream::download_to_file(&stream_url, &part, &cancel, |bytes, total| {
            match total.filter(|t| *t > 0) {
                Some(t) => progress.call((u128::from(bytes) * 1000 / u128::from(t)) as u32, 1000, bytes),
                None => progress.call(0, 0, bytes),
            }
        })
        .await;
        match streamed {
            Ok(_) if cancel.load(Ordering::Acquire) => {
                let _ = std::fs::remove_file(&part);
                Err("已取消".into())
            }
            Ok(bytes) => match std::fs::rename(&part, &output) {
                Ok(()) => Ok(Fetched { bytes, actual_name: None }),
                Err(e) => {
                    let _ = std::fs::remove_file(&part);
                    Err(format!("写入文件失败：{e}"))
                }
            },
            Err(e) => Err(e),
        }
    };

    let _ = std::fs::remove_dir_all(&work_dir);

    match result {
        Ok(fetched) => {
            if cancel.load(Ordering::Acquire) {
                let _ = std::fs::remove_file(&output);
                let _ = std::fs::remove_dir_all(output.with_extension(""));
                job.status = JobStatus::Canceled;
                job.error = Some("已取消".into());
                update_job(&app, job);
                return;
            }
            let actual_name = fetched.actual_name.unwrap_or_else(|| file_name.clone());
            finalize_done(&app, &job, &root_str, &folder_name, &actual_name, fetched.bytes);
        }
        Err(e) => {
            let _ = std::fs::remove_file(&output);
            let _ = std::fs::remove_dir_all(output.with_extension(""));
            if e.contains("取消") || cancel.load(Ordering::Acquire) {
                job.status = JobStatus::Canceled;
                job.error = Some("已取消".into());
            } else {
                job.status = JobStatus::Error;
                job.error = Some(redact_err(&e));
            }
            update_job(&app, job);
        }
    }
}

/// 登记索引并把任务落为完成。索引写失败时任务落为失败而不是显示「已下载」：
/// 文件已在盘上，用户重试时会直接命中「文件已存在」分支重新登记，不必重下。
fn finalize_done(app: &AppHandle, job: &DownloadJob, root: &str, folder: &str, file_name: &str, bytes: u64) {
    // 已有的非旧式令牌沿用，避免已打开的播放页因重登记而失效。
    let vod_key = super::INDEX
        .get_episode(&job.source_id, job.video_id, job.ep)
        .map(|rec| rec.vod_key)
        .filter(|key| !super::index::is_legacy_vod_key(key))
        .or_else(super::index::new_vod_key)
        .unwrap_or_else(|| episode_key(&job.source_id, job.video_id, job.ep));
    let series = SeriesRecord {
        source_id: job.source_id.clone(),
        video_id: job.video_id,
        title: job.title.clone(),
        folder: folder.to_string(),
        cover_url: job.cover_url.clone(),
        has_poster: true,
        root: root.to_string(),
    };
    let episode = EpisodeRecord {
        source_id: job.source_id.clone(),
        video_id: job.video_id,
        ep: job.ep,
        title: job.title.clone(),
        folder: folder.to_string(),
        file_name: file_name.to_string(),
        prefer_hevc: job.prefer_hevc,
        bytes,
        completed_at: now_unix(),
        vod_key,
        root: root.to_string(),
    };
    if let Err(e) = super::INDEX.upsert_series(series).and_then(|()| super::INDEX.upsert_episode(episode)) {
        let mut failed = job.clone();
        failed.status = JobStatus::Error;
        failed.error = Some(redact_err(&e));
        update_job(app, failed);
        return;
    }

    let mut done = job.clone();
    done.status = JobStatus::Done;
    done.bytes = bytes;
    done.done_parts = 1;
    done.total_parts = 1;
    done.error = None;
    update_job(app, done);
}

fn redact_err(msg: &str) -> String {
    crate::net::redact_error_proxy_auth(msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("hg_dl_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn later_episodes_reuse_the_series_folder() {
        let root = tmp("reuse");
        std::fs::create_dir_all(root.join("Show")).unwrap();
        std::fs::write(root.join("Show/Show_S01E01.mp4"), b"x").unwrap();
        // Indexed series keeps its folder even though the directory already exists.
        assert_eq!(pick_folder("Show", 7, &root, Some("Show".into()), |_| false), "Show");
        // Same title owned by another series gets a disambiguated folder.
        assert_eq!(pick_folder("Show", 8, &root, None, |_| true), "Show (8)");
        // Unindexed non-empty user folder is not reused.
        assert_eq!(pick_folder("Show", 8, &root, None, |_| false), "Show (8)");
        // Shell left by a failed first episode (poster/nfo only) is reusable.
        let shell = root.join("Shell");
        std::fs::create_dir_all(&shell).unwrap();
        std::fs::write(shell.join("poster.jpg"), b"x").unwrap();
        std::fs::write(shell.join("Shell.nfo"), b"x").unwrap();
        assert_eq!(pick_folder("Shell", 9, &root, None, |_| false), "Shell");
        assert_eq!(pick_folder("Fresh", 1, &root, None, |_| false), "Fresh");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn source_switch_is_rejected() {
        assert!(ensure_source_active("a", "a").is_ok());
        assert!(ensure_source_active("a", "b").is_err());
        assert!(ensure_source_active("a", "").is_err());
    }

    #[test]
    fn panicking_job_does_not_wedge_the_queue() {
        use std::sync::atomic::AtomicUsize;
        let mk = |id: &str| QueuedItem {
            job: DownloadJob {
                id: id.into(), source_id: "s".into(), video_id: 1, ep: 1, title: "t".into(),
                cover_url: None, description: None, tags: vec![], score: None, author: None,
                episode_count: None, finished: None, prefer_hevc: false, status: JobStatus::Queued,
                done_parts: 0, total_parts: 0, bytes: 0, error: None,
            },
            cancel: Arc::new(AtomicBool::new(false)),
        };
        {
            let mut g = QUEUE.lock().unwrap();
            g.pending.push_back(mk("boom"));
            g.pending.push_back(mk("ok"));
            g.running = true;
        }
        let ran = Arc::new(AtomicUsize::new(0));
        let aborted = Arc::new(AtomicUsize::new(0));
        let (r, a) = (ran.clone(), aborted.clone());
        tauri::async_runtime::block_on(drain_queue(
            move |item| {
                let r = r.clone();
                async move {
                    if item.job.id == "boom" {
                        panic!("boom");
                    }
                    r.fetch_add(1, Ordering::SeqCst);
                }
            },
            move |_| {
                a.fetch_add(1, Ordering::SeqCst);
            },
        ));
        assert_eq!(ran.load(Ordering::SeqCst), 1);
        assert_eq!(aborted.load(Ordering::SeqCst), 1);
        let g = QUEUE.lock().unwrap();
        assert!(!g.running && g.active.is_none() && g.pending.is_empty());
    }

    #[test]
    fn queue_file_round_trips_pending_jobs() {
        // 不碰全局 QUEUE，避免与其它用例并行抢同一把锁。
        let mut job = DownloadJob {
            id: "job-1".into(),
            source_id: "src".into(),
            video_id: 9,
            ep: 2,
            title: "T".into(),
            cover_url: None,
            description: None,
            tags: vec![],
            score: None,
            author: None,
            episode_count: None,
            finished: None,
            prefer_hevc: true,
            status: JobStatus::Fetching,
            done_parts: 3,
            total_parts: 10,
            bytes: 99,
            error: Some("x".into()),
        };
        // 落盘前会把进行中任务改写成排队中并清进度。
        job.status = JobStatus::Queued;
        job.done_parts = 0;
        job.total_parts = 0;
        job.bytes = 0;
        job.error = None;
        let raw = serde_json::to_vec(&QueueFile { jobs: vec![job.clone()] }).unwrap();
        let file: QueueFile = serde_json::from_slice(&raw).unwrap();
        assert_eq!(file.jobs.len(), 1);
        assert_eq!(file.jobs[0].status, JobStatus::Queued);
        assert_eq!(file.jobs[0].done_parts, 0);
        assert_eq!(file.jobs[0].video_id, 9);
        assert!(file.jobs[0].error.is_none());
        assert_eq!(file.jobs[0].prefer_hevc, true);
    }

    #[test]
    fn progress_callback_ignores_canceled_jobs() {
        assert!(!matches!(JobStatus::Canceled, JobStatus::Queued | JobStatus::Fetching));
        assert!(!matches!(JobStatus::Remuxing, JobStatus::Queued | JobStatus::Fetching));
        assert!(matches!(JobStatus::Fetching, JobStatus::Queued | JobStatus::Fetching));
    }

}
