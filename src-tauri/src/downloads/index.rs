//! Persistent download index (app-private JSON; files live under user root).

use super::layout::{episode_key, series_key};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpisodeRecord {
    pub source_id: String,
    pub video_id: i64,
    pub ep: u32,
    pub title: String,
    pub folder: String,
    pub file_name: String,
    pub prefer_hevc: bool,
    pub bytes: u64,
    pub completed_at: i64,
    /// Opaque key for `/vod?k=`
    pub vod_key: String,
    /// 落盘时的下载根目录；为空表示旧记录（首次更换下载目录时会补记），按当前根目录解析。
    #[serde(default)]
    pub root: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeriesRecord {
    pub source_id: String,
    pub video_id: i64,
    pub title: String,
    pub folder: String,
    pub cover_url: Option<String>,
    pub has_poster: bool,
    /// 同 `EpisodeRecord::root`。
    #[serde(default)]
    pub root: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IndexFile {
    /// Absolute or unresolved path string; empty means default app_data/downloads.
    root: String,
    series: HashMap<String, SeriesRecord>,
    episodes: HashMap<String, EpisodeRecord>,
}

/// 播放令牌：随机、不可由 `source:video:ep` 推出。旧版本直接用 `episode_key` 当令牌。
pub fn new_vod_key() -> Option<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).ok()?;
    Some(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// 旧式令牌形如 `source:video:ep`（含冒号）；随机令牌是纯十六进制。
pub fn is_legacy_vod_key(key: &str) -> bool {
    key.contains(':')
}

fn preferred_default_root(app_data_dir: &Path) -> PathBuf {
    #[cfg(target_os = "android")]
    {
        // Prefer a user-visible public folder over /data/user/0/... sandbox.
        for candidate in [
            PathBuf::from("/storage/emulated/0/Download/HGhubX"),
            PathBuf::from("/sdcard/Download/HGhubX"),
        ] {
            if std::fs::create_dir_all(&candidate).is_ok() {
                return candidate;
            }
        }
    }
    #[cfg(target_os = "ios")]
    {
        // Documents is visible in the Files app when UIFileSharingEnabled.
        let docs = app_data_dir
            .parent()
            .map(|p| p.join("Documents").join("HGhubX"))
            .unwrap_or_else(|| app_data_dir.join("downloads"));
        if std::fs::create_dir_all(&docs).is_ok() {
            return docs;
        }
    }
    app_data_dir.join("downloads")
}

pub struct DownloadIndex {
    path: Mutex<Option<PathBuf>>,
    data: Mutex<IndexFile>,
    default_root: Mutex<Option<PathBuf>>,
}

impl DownloadIndex {
    pub fn new() -> Self {
        Self {
            path: Mutex::new(None),
            data: Mutex::new(IndexFile::default()),
            default_root: Mutex::new(None),
        }
    }

    pub fn bind(&self, app_data_dir: &Path) {
        let default_root = preferred_default_root(app_data_dir);
        let _ = std::fs::create_dir_all(&default_root);
        let index_path = app_data_dir.join("download-index.json");
        let loaded = std::fs::read(&index_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<IndexFile>(&bytes).ok())
            .unwrap_or_default();
        if let Ok(mut guard) = self.path.lock() {
            *guard = Some(index_path);
        }
        if let Ok(mut guard) = self.default_root.lock() {
            *guard = Some(default_root);
        }
        if let Ok(mut guard) = self.data.lock() {
            *guard = loaded;
            // 把旧式（可猜）令牌升级为随机令牌；失败则保留旧令牌，播放不受影响。
            let mut upgraded = false;
            for record in guard.episodes.values_mut() {
                if is_legacy_vod_key(&record.vod_key) {
                    if let Some(key) = new_vod_key() {
                        record.vod_key = key;
                        upgraded = true;
                    }
                }
            }
            if upgraded {
                let _ = self.persist_locked(&guard);
            }
        }
    }

    fn persist_locked(&self, data: &IndexFile) -> Result<(), String> {
        let path = self
            .path
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .ok_or_else(|| "下载索引尚未初始化".to_string())?;
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let bytes = serde_json::to_vec_pretty(data).map_err(|e| format!("序列化下载索引失败：{e}"))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, &bytes).map_err(|e| format!("写入下载索引失败：{e}"))?;
        std::fs::rename(&tmp, &path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("保存下载索引失败：{e}")
        })
    }

    pub fn default_root(&self) -> Result<PathBuf, String> {
        self.default_root
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .ok_or_else(|| "下载目录尚未初始化".to_string())
    }

    pub fn root(&self) -> Result<PathBuf, String> {
        let data = self.data.lock().map_err(|_| "下载索引锁失败".to_string())?;
        if data.root.trim().is_empty() {
            drop(data);
            return self.default_root();
        }
        Ok(PathBuf::from(data.root.trim()))
    }

    pub fn root_display(&self) -> Result<String, String> {
        Ok(self.root()?.to_string_lossy().into_owned())
    }

    pub fn is_custom_root(&self) -> bool {
        self.data
            .lock()
            .ok()
            .map(|d| !d.root.trim().is_empty())
            .unwrap_or(false)
    }

    /// 记录自带的下载根目录；为空（旧记录）时退回当前根目录。
    pub fn effective_root(&self, record_root: &str) -> Result<PathBuf, String> {
        if record_root.trim().is_empty() {
            self.root()
        } else {
            Ok(PathBuf::from(record_root.trim()))
        }
    }

    /// 更换下载根目录。已有记录先补记旧根目录，因此换目录后旧下载仍能按原位置播放、删除；
    /// 只有之后新下载的文件才落在新目录。
    pub fn set_root(&self, path: Option<PathBuf>) -> Result<String, String> {
        if let Some(ref p) = path {
            std::fs::create_dir_all(p).map_err(|e| format!("创建下载目录失败：{e}"))?;
        }
        let old_root = self.root_display()?;
        let mut data = self.data.lock().map_err(|_| "下载索引锁失败".to_string())?;
        for record in data.series.values_mut() {
            if record.root.trim().is_empty() {
                record.root = old_root.clone();
            }
        }
        for record in data.episodes.values_mut() {
            if record.root.trim().is_empty() {
                record.root = old_root.clone();
            }
        }
        data.root = path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.persist_locked(&data)?;
        drop(data);
        self.root_display()
    }

    pub fn upsert_series(&self, record: SeriesRecord) -> Result<(), String> {
        let key = series_key(&record.source_id, record.video_id);
        let mut data = self.data.lock().map_err(|_| "下载索引锁失败".to_string())?;
        data.series.insert(key, record);
        self.persist_locked(&data)
    }

    pub fn upsert_episode(&self, record: EpisodeRecord) -> Result<(), String> {
        let key = episode_key(&record.source_id, record.video_id, record.ep);
        let mut data = self.data.lock().map_err(|_| "下载索引锁失败".to_string())?;
        data.episodes.insert(key, record);
        self.persist_locked(&data)
    }

    pub fn get_episode(&self, source_id: &str, video_id: i64, ep: u32) -> Option<EpisodeRecord> {
        let key = episode_key(source_id, video_id, ep);
        self.data.lock().ok()?.episodes.get(&key).cloned()
    }

    /// 该剧已登记的目录：优先取剧记录，其次取任一已完成集的目录。
    pub fn series_folder(&self, source_id: &str, video_id: i64) -> Option<String> {
        let data = self.data.lock().ok()?;
        data.series
            .get(&series_key(source_id, video_id))
            .map(|s| s.folder.clone())
            .filter(|f| !f.is_empty())
            .or_else(|| {
                data.episodes
                    .values()
                    .filter(|e| e.source_id == source_id && e.video_id == video_id)
                    .map(|e| e.folder.clone())
                    .find(|f| !f.is_empty())
            })
    }

    /// `root` 下的 `folder` 是否已被另一部剧（不同 source/video）的记录占用。
    pub fn folder_claimed_by_other(&self, root: &str, folder: &str, source_id: &str, video_id: i64) -> bool {
        let Ok(current) = self.root_display() else {
            return true;
        };
        let Ok(data) = self.data.lock() else {
            return true;
        };
        let same_root = |record_root: &str| {
            let effective = if record_root.trim().is_empty() { current.as_str() } else { record_root.trim() };
            effective == root.trim()
        };
        let other = |s: &str, v: i64| s != source_id || v != video_id;
        data.series
            .values()
            .any(|s| s.folder == folder && same_root(&s.root) && other(&s.source_id, s.video_id))
            || data
                .episodes
                .values()
                .any(|e| e.folder == folder && same_root(&e.root) && other(&e.source_id, e.video_id))
    }

    pub fn get_by_vod_key(&self, vod_key: &str) -> Option<EpisodeRecord> {
        let data = self.data.lock().ok()?;
        data.episodes.values().find(|e| e.vod_key == vod_key).cloned()
    }

    pub fn list_series(&self) -> Vec<SeriesRecord> {
        self.data
            .lock()
            .ok()
            .map(|d| {
                let mut items: Vec<_> = d.series.values().cloned().collect();
                items.sort_by(|a, b| a.title.cmp(&b.title));
                items
            })
            .unwrap_or_default()
    }

    #[allow(dead_code)]
    pub fn list_episodes(&self, source_id: &str, video_id: i64) -> Vec<EpisodeRecord> {
        let prefix = format!("{source_id}:{video_id}:");
        self.data
            .lock()
            .ok()
            .map(|d| {
                let mut items: Vec<_> = d
                    .episodes
                    .values()
                    .filter(|e| {
                        episode_key(&e.source_id, e.video_id, e.ep).starts_with(&prefix)
                            || (e.source_id == source_id && e.video_id == video_id)
                    })
                    .cloned()
                    .collect();
                items.sort_by_key(|e| e.ep);
                items
            })
            .unwrap_or_default()
    }

    pub fn all_episodes(&self) -> Vec<EpisodeRecord> {
        self.data
            .lock()
            .ok()
            .map(|d| {
                let mut items: Vec<_> = d.episodes.values().cloned().collect();
                items.sort_by(|a, b| {
                    a.title
                        .cmp(&b.title)
                        .then(a.video_id.cmp(&b.video_id))
                        .then(a.ep.cmp(&b.ep))
                });
                items
            })
            .unwrap_or_default()
    }

    pub fn remove_episode(&self, source_id: &str, video_id: i64, ep: u32) -> Result<Option<EpisodeRecord>, String> {
        let key = episode_key(source_id, video_id, ep);
        let mut data = self.data.lock().map_err(|_| "下载索引锁失败".to_string())?;
        let removed = data.episodes.remove(&key);
        if removed.is_some() {
            let still = data
                .episodes
                .values()
                .any(|e| e.source_id == source_id && e.video_id == video_id);
            if !still {
                data.series.remove(&series_key(source_id, video_id));
            }
            self.persist_locked(&data)?;
        }
        Ok(removed)
    }

    pub fn remove_series(
        &self,
        source_id: &str,
        video_id: i64,
    ) -> Result<(Option<SeriesRecord>, Vec<EpisodeRecord>), String> {
        let sk = series_key(source_id, video_id);
        let mut data = self.data.lock().map_err(|_| "下载索引锁失败".to_string())?;
        let removed_series = data.series.remove(&sk);
        let keys: Vec<_> = data
            .episodes
            .iter()
            .filter(|(_, e)| e.source_id == source_id && e.video_id == video_id)
            .map(|(k, _)| k.clone())
            .collect();
        let mut removed = Vec::new();
        for key in keys {
            if let Some(ep) = data.episodes.remove(&key) {
                removed.push(ep);
            }
        }
        self.persist_locked(&data)?;
        Ok((removed_series, removed))
    }

    pub fn resolve_episode_path(&self, record: &EpisodeRecord) -> Result<PathBuf, String> {
        let root = self.effective_root(&record.root)?;
        let rel = Path::new(&record.folder).join(&record.file_name);
        super::layout::resolve_under_root(&root, &rel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_vod_keys_are_detected_and_random_keys_are_opaque() {
        assert!(is_legacy_vod_key("src:12:3"));
        assert!(!is_legacy_vod_key("aabbccddeeff00112233445566778899"));
        let key = new_vod_key().expect("rng");
        assert_eq!(key.len(), 32);
        assert!(!is_legacy_vod_key(&key));
        assert!(!key.contains(':'));
    }
}
