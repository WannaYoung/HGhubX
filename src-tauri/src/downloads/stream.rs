//! 渐进式（直链 MP4）下载：经现有安全网络栈流式写盘，不把整个文件读进内存。
//!
//! `net::fetch_bytes` 面向图片/分片，整体有 22 秒死线且整体进内存；这里只复用它背后的
//! `get_with_dns`（scheme/主机/IP 检查、DNS 固定、逐跳重定向检查），自己处理响应体。

use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// 等待响应头的上限（含 DNS 与重定向）。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// 单次读取响应体的空闲上限：只要持续有数据就不会超时，大文件可以下很久。
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// 交给 reqwest 的整体请求上限，仅作兜底，真正的停滞判断靠 `IDLE_TIMEOUT`。
const BODY_TOTAL_TIMEOUT: Duration = Duration::from_secs(6 * 60 * 60);
const MAX_ATTEMPTS: u32 = 3;
/// 进度回调的最小字节间隔，避免每个小块都触发事件。
const PROGRESS_STEP: u64 = 256 * 1024;

fn retryable(error: &str) -> bool {
    if let Some(status) = error
        .strip_prefix("HTTP ")
        .and_then(|s| s.split_whitespace().next())
        .and_then(|s| s.parse::<u16>().ok())
    {
        return matches!(status, 408 | 425 | 429 | 500..=599);
    }
    !matches!(
        crate::playback_log::error_kind(error),
        "https_downgrade_denied" | "private_address_denied" | "target_policy_denied" | "redirect_error"
    )
}

async fn connect(url: &str) -> Result<reqwest::Response, String> {
    let target = url::Url::parse(url).ok();
    let host = target
        .as_ref()
        .and_then(|t| t.host_str())
        .unwrap_or("")
        .to_string();
    let base = crate::net::base();
    let referer = (!base.is_empty()).then(|| format!("{base}/"));
    let mut public_dns = crate::net::prefers_public_dns(&host);
    let mut last = String::from("network error");
    for attempt in 0..MAX_ATTEMPTS {
        let result = match tokio::time::timeout(
            CONNECT_TIMEOUT,
            crate::net::get_with_dns(url, BODY_TOTAL_TIMEOUT, None, referer.as_deref(), public_dns),
        )
        .await
        {
            Ok(r) => r,
            Err(_) => Err("请求超时".to_string()),
        };
        let error = match result {
            Ok(resp) if resp.status().is_success() => {
                if public_dns {
                    crate::net::mark_public_dns(&host, true);
                }
                return Ok(resp);
            }
            Ok(resp) => format!("HTTP {}", resp.status()),
            Err(e) => e,
        };
        if public_dns {
            crate::net::mark_public_dns(&host, false);
        }
        if target.as_ref().is_some_and(|t| {
            !crate::net::proxy_active(t) && crate::media_dns::eligible(t, &error)
        }) {
            public_dns = !public_dns;
        }
        let stop = !retryable(&error);
        last = error;
        if stop {
            break;
        }
        crate::net::heal_client(&last);
        if attempt + 1 < MAX_ATTEMPTS {
            tokio::time::sleep(Duration::from_millis(350 * (attempt as u64 + 1))).await;
        }
    }
    Err(last)
}

/// 把 `url` 流式写入 `dest`（调用方负责用 `.part` 路径并在成功后 `rename`）。
/// `progress(已写字节, 总字节)`：总字节仅在服务器给出 `Content-Length` 时有值。
/// 失败、取消、长度不符时会删除 `dest`。
pub async fn download_to_file(
    url: &str,
    dest: &Path,
    cancel: &AtomicBool,
    progress: impl Fn(u64, Option<u64>),
) -> Result<u64, String> {
    if cancel.load(Ordering::Acquire) {
        return Err("已取消".into());
    }
    let result = stream_body(url, dest, cancel, &progress).await;
    if result.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    result
}

async fn stream_body(
    url: &str,
    dest: &Path,
    cancel: &AtomicBool,
    progress: &impl Fn(u64, Option<u64>),
) -> Result<u64, String> {
    let mut resp = connect(url).await?;
    let expected = resp.content_length();
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建输出目录失败：{e}"))?;
    }
    let file = std::fs::File::create(dest).map_err(|e| format!("写入文件失败：{e}"))?;
    let mut out = BufWriter::with_capacity(256 * 1024, file);
    let mut written = 0u64;
    let mut reported = 0u64;
    progress(0, expected);
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err("已取消".into());
        }
        let chunk = tokio::time::timeout(IDLE_TIMEOUT, resp.chunk())
            .await
            .map_err(|_| "下载停滞，请重试".to_string())?
            .map_err(|e| crate::net::err_text(&e))?;
        let Some(chunk) = chunk else { break };
        crate::media_stats::record_rx(chunk.len() as u64);
        out.write_all(&chunk).map_err(|e| format!("写入文件失败：{e}"))?;
        written += chunk.len() as u64;
        if written - reported >= PROGRESS_STEP {
            reported = written;
            progress(written, expected);
        }
    }
    out.flush().map_err(|e| format!("写入文件失败：{e}"))?;
    if written == 0 {
        return Err("下载内容为空".into());
    }
    if expected.is_some_and(|n| n != written) {
        return Err("下载不完整，请重试".into());
    }
    progress(written, expected);
    Ok(written)
}
