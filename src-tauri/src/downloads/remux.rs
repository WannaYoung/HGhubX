//! Remux local HLS package to MP4 via ffmpeg, or Android-friendly fallbacks.

use aes::cipher::{BlockDecrypt, KeyInit};
use aes::Aes128;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// ffmpeg 转封装（`-c copy`）的整体上限；超过说明进程卡死，改走内置转封装。
const FFMPEG_TIMEOUT: Duration = Duration::from_secs(20 * 60);

#[cfg(target_os = "android")]
fn android_native_lib_dir() -> Option<PathBuf> {
    let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
    for line in maps.lines() {
        if let Some(idx) = line.find('/') {
            let path = Path::new(line[idx..].trim());
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains("hghubx") && n.ends_with(".so"))
            {
                if let Some(dir) = path.parent() {
                    return Some(dir.to_path_buf());
                }
            }
        }
    }
    None
}

fn sidecar_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    #[cfg(target_os = "android")]
    if let Some(dir) = android_native_lib_dir() {
        out.push(dir.join("libffmpeg.so"));
    }
    let names = [
        "ffmpeg",
        "ffmpeg.exe",
        #[cfg(target_os = "windows")]
        "ffmpeg-x86_64-pc-windows-msvc.exe",
        #[cfg(target_os = "macos")]
        "ffmpeg-aarch64-apple-darwin",
        #[cfg(target_os = "macos")]
        "ffmpeg-x86_64-apple-darwin",
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        "ffmpeg-x86_64-unknown-linux-gnu",
        // Android trick: ship executable as libffmpeg.so so PackageManager extracts it.
        #[cfg(target_os = "android")]
        "libffmpeg.so",
    ];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for name in names {
                out.push(dir.join(name));
                out.push(dir.join("sidecars").join(name));
                // nativeLibraryDir style: .../lib/arm64/libffmpeg.so
                out.push(dir.join("lib").join("arm64").join(name));
                out.push(dir.join("lib").join("arm64-v8a").join(name));
            }
        }
    }
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("sidecars");
    for name in names {
        out.push(manifest.join(name));
    }
    out
}

fn resolve_ffmpeg() -> Option<PathBuf> {
    for candidate in sidecar_candidates() {
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    which_ffmpeg()
}

fn which_ffmpeg() -> Option<PathBuf> {
    let cmd = if cfg!(target_os = "windows") {
        "where"
    } else {
        "which"
    };
    let output = std::process::Command::new(cmd)
        .arg("ffmpeg")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let first = text.lines().next()?.trim();
    if first.is_empty() {
        return None;
    }
    let path = PathBuf::from(first);
    path.is_file().then_some(path)
}

fn remux_with_ffmpeg(ffmpeg: &Path, playlist: &Path, output_mp4: &Path, cancel: &AtomicBool) -> Result<(), String> {
    if let Some(parent) = output_mp4.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建输出目录失败：{e}"))?;
    }
    let part = output_mp4.with_extension("mp4.part");
    let _ = std::fs::remove_file(&part);

    let mut child = std::process::Command::new(ffmpeg)
        .arg("-y")
        .arg("-loglevel")
        .arg("error")
        .arg("-allowed_extensions")
        .arg("ALL")
        .arg("-protocol_whitelist")
        .arg("file,crypto,data")
        .arg("-i")
        .arg(playlist)
        .arg("-c")
        .arg("copy")
        .arg("-bsf:a")
        .arg("aac_adtstoasc")
        .arg("-movflags")
        .arg("+faststart")
        .arg("-f")
        .arg("mp4")
        .arg(&part)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("启动 ffmpeg 失败：{e}"))?;

    // 单独线程取走 stderr，避免输出塞满管道让 ffmpeg 阻塞。
    let stderr_reader = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = pipe.by_ref().take(64 * 1024).read_to_string(&mut text);
            text
        })
    });

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                let _ = child.kill();
                let _ = std::fs::remove_file(&part);
                return Err(format!("等待 ffmpeg 失败：{e}"));
            }
        }
        if cancel.load(Ordering::Acquire) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&part);
            return Err("已取消".into());
        }
        if started.elapsed() > FFMPEG_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&part);
            return Err("转封装超时".into());
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let stderr_text = stderr_reader
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();

    if !status.success() {
        let _ = std::fs::remove_file(&part);
        let detail = stderr_text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" | ")
            .chars()
            .take(240)
            .collect::<String>();
        return Err(if detail.is_empty() {
            "转封装失败，请确认媒体格式受支持".into()
        } else {
            format!("转封装失败：{detail}")
        });
    }
    std::fs::rename(&part, output_mp4).map_err(|e| {
        let _ = std::fs::remove_file(&part);
        format!("写出 MP4 失败：{e}")
    })?;
    Ok(())
}

fn aes_cbc_decrypt(data: &[u8], key: &[u8; 16], iv: &[u8; 16]) -> Option<Vec<u8>> {
    if data.is_empty() || data.len() % 16 != 0 {
        return None;
    }
    let cipher = Aes128::new_from_slice(key).ok()?;
    let mut prev = *iv;
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.chunks(16) {
        let mut ct = [0u8; 16];
        ct.copy_from_slice(chunk);
        let mut block = ct;
        cipher.decrypt_block((&mut block).into());
        for i in 0..16 {
            out.push(block[i] ^ prev[i]);
        }
        prev = ct;
    }
    // PKCS7 strip
    let pad = *out.last()? as usize;
    if pad > 0 && pad <= 16 && out.len() >= pad && out[out.len() - pad..].iter().all(|b| *b as usize == pad)
    {
        out.truncate(out.len() - pad);
    }
    Some(out)
}

fn parse_hex_iv(raw: &str) -> Option<[u8; 16]> {
    let s = raw.trim().trim_start_matches("0x").trim_start_matches("0X");
    if s.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for i in 0..16 {
        out[i] = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn media_seq_iv(seq: u64) -> [u8; 16] {
    let mut iv = [0u8; 16];
    iv[8..].copy_from_slice(&seq.to_be_bytes());
    iv
}

fn extract_attr(line: &str, key: &str) -> Option<String> {
    let upper = line.to_ascii_uppercase();
    let needle = format!("{}=", key.to_ascii_uppercase());
    let idx = upper.find(&needle)?;
    let rest = &line[idx + needle.len()..];
    if let Some(stripped) = rest.strip_prefix('"') {
        let end = stripped.find('"')?;
        Some(stripped[..end].to_string())
    } else {
        let end = rest.find(',').unwrap_or(rest.len());
        Some(rest[..end].trim().to_string())
    }
}

/// Decrypt AES-128 segments in-place and rewrite playlist to clear METHOD=NONE form.
fn prepare_clear_package(work: &Path, playlist: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(playlist).map_err(|e| format!("读取播放列表失败：{e}"))?;
    let mut media_seq = 0u64;
    let mut key: Option<[u8; 16]> = None;
    let mut iv_explicit: Option<[u8; 16]> = None;
    let mut method_aes = false;
    let mut out = String::with_capacity(text.len());
    let mut seg_i = 0u64;

    for raw in text.trim_start_matches('\u{feff}').lines() {
        let line = raw.trim_end();
        if line.starts_with("#EXT-X-MEDIA-SEQUENCE:") {
            media_seq = line
                .split(':')
                .nth(1)
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or(0);
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if line.starts_with("#EXT-X-KEY:") {
            let method = extract_attr(line, "METHOD").unwrap_or_default();
            if method.eq_ignore_ascii_case("NONE") {
                method_aes = false;
                key = None;
                out.push_str(line);
                out.push('\n');
                continue;
            }
            if !method.eq_ignore_ascii_case("AES-128") {
                return Err("仅支持 AES-128 或无加密的媒体".into());
            }
            method_aes = true;
            let key_name = extract_attr(line, "URI").unwrap_or_else(|| "key.bin".into());
            let key_bytes = std::fs::read(work.join(&key_name)).map_err(|_| "读取密钥失败")?;
            if key_bytes.len() != 16 {
                return Err("密钥长度无效".into());
            }
            let mut k = [0u8; 16];
            k.copy_from_slice(&key_bytes);
            key = Some(k);
            iv_explicit = extract_attr(line, "IV").as_deref().and_then(parse_hex_iv);
            // Drop encrypted KEY line; segments will be clear.
            continue;
        }
        if line.is_empty() || line.starts_with('#') {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        let seg_name = line.trim();
        let seg_path = work.join(seg_name);
        let bytes = std::fs::read(&seg_path).map_err(|e| format!("读取分片失败：{e}"))?;
        let clear = if method_aes {
            let k = key.ok_or("缺少解密密钥")?;
            let iv = iv_explicit.unwrap_or_else(|| media_seq_iv(media_seq + seg_i));
            aes_cbc_decrypt(&bytes, &k, &iv).ok_or("分片解密失败")?
        } else {
            bytes
        };
        std::fs::write(&seg_path, &clear).map_err(|e| format!("写入解密分片失败：{e}"))?;
        out.push_str(seg_name);
        out.push('\n');
        seg_i += 1;
    }
    std::fs::write(playlist, out.as_bytes()).map_err(|e| format!("写入清晰播放列表失败：{e}"))?;
    Ok(())
}

fn segment_names(playlist: &Path) -> Result<Vec<String>, String> {
    let text = std::fs::read_to_string(playlist).map_err(|e| format!("读取播放列表失败：{e}"))?;
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect())
}

fn concat_fmp4(work: &Path, playlist: &Path, output_mp4: &Path) -> Result<PathBuf, String> {
    let init = work.join("init.mp4");
    if !init.is_file() {
        return Err("缺少 fMP4 init 段".into());
    }
    if let Some(parent) = output_mp4.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建输出目录失败：{e}"))?;
    }
    let part = output_mp4.with_extension("mp4.part");
    // 逐段读写，内存里同一时刻只有一个分片，不随整集大小增长。
    let result = (|| -> Result<(), String> {
        let file = std::fs::File::create(&part).map_err(|e| format!("写入 MP4 失败：{e}"))?;
        let mut out = std::io::BufWriter::with_capacity(256 * 1024, file);
        let mut append = |path: &Path, what: &str| -> Result<(), String> {
            let mut input = std::fs::File::open(path).map_err(|e| format!("读取{what}失败：{e}"))?;
            std::io::copy(&mut input, &mut out).map_err(|e| format!("写入 MP4 失败：{e}"))?;
            Ok(())
        };
        append(&init, " init ")?;
        for name in segment_names(playlist)? {
            append(&work.join(&name), "分片")?;
        }
        out.flush().map_err(|e| format!("写入 MP4 失败：{e}"))
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    std::fs::rename(&part, output_mp4).map_err(|e| {
        let _ = std::fs::remove_file(&part);
        format!("写出 MP4 失败：{e}")
    })?;
    Ok(output_mp4.to_path_buf())
}

/// Pack clear HLS into `{stem}/index.m3u8` next to the intended mp4 path (no ffmpeg).
fn pack_local_hls(work: &Path, playlist: &Path, output_mp4: &Path) -> Result<PathBuf, String> {
    let pack_dir = output_mp4.with_extension("");
    let _ = std::fs::remove_dir_all(&pack_dir);
    std::fs::create_dir_all(&pack_dir).map_err(|e| format!("创建本地片包失败：{e}"))?;
    let names = segment_names(playlist)?;
    for name in &names {
        std::fs::copy(work.join(name), pack_dir.join(name)).map_err(|e| format!("复制分片失败：{e}"))?;
    }
    if work.join("init.mp4").is_file() {
        let _ = std::fs::copy(work.join("init.mp4"), pack_dir.join("init.mp4"));
    }
    let dest = pack_dir.join("index.m3u8");
    std::fs::copy(playlist, &dest).map_err(|e| format!("复制播放列表失败：{e}"))?;
    Ok(dest)
}

/// Remux (or pack) a staged HLS directory. Returns the final playable file path
/// (`.mp4` or `…/index.m3u8` for the no-ffmpeg MPEG-TS fallback).
pub fn remux_hls_to_mp4(playlist: &Path, output_mp4: &Path, cancel: &AtomicBool) -> Result<PathBuf, String> {
    let work = playlist
        .parent()
        .ok_or_else(|| "临时目录无效".to_string())?;

    // Decrypt AES-128 segments in Rust first so ffmpeg never depends on crypto protocol
    // and both ffmpeg / pure-Rust paths receive clean local segments.
    prepare_clear_package(work, playlist)?;

    if let Some(ffmpeg) = resolve_ffmpeg() {
        match remux_with_ffmpeg(&ffmpeg, playlist, output_mp4, cancel) {
            Ok(()) => return Ok(output_mp4.to_path_buf()),
            Err(e) if cancel.load(Ordering::Acquire) || e.contains("取消") => return Err(e),
            // ffmpeg 版本不兼容、被杀毒拦截或卡死时，内置转封装通常仍能处理，不必让下载失败。
            Err(_) => {}
        }
    }

    if work.join("init.mp4").is_file() {
        return concat_fmp4(work, playlist, output_mp4);
    }

    // MPEG-TS without ffmpeg: remux directly to a single `.mp4` using the built-in pure-Rust remuxer.
    let seg_paths: Vec<PathBuf> = segment_names(playlist)?
        .into_iter()
        .map(|name| work.join(name))
        .collect();
    if super::ts2mp4::remux_ts_segments_to_mp4(&seg_paths, output_mp4).is_ok() {
        return Ok(output_mp4.to_path_buf());
    }

    // Last-resort fallback: clear local HLS package (playable via hls.js + /vod).
    pack_local_hls(work, playlist, output_mp4)
}

#[cfg(test)]
mod tests {
    use super::{media_seq_iv, parse_hex_iv, sidecar_candidates};

    #[test]
    fn sidecar_search_includes_manifest_dir() {
        let list = sidecar_candidates();
        assert!(list.iter().any(|p| p.to_string_lossy().contains("sidecars")));
    }

    #[test]
    fn iv_helpers() {
        let iv = parse_hex_iv("0x00000000000000000000000000000001").unwrap();
        assert_eq!(iv[15], 1);
        let seq = media_seq_iv(1);
        assert_eq!(seq[15], 1);
    }
}
