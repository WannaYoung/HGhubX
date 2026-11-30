# 离线下载

## 责任与边界

下载子系统负责单集/整剧入队、HLS 分片拉取、ffmpeg 转封装为 MP4、下载索引与受限本地点播（`/vod`）。
不改写在线播放主路径（`requestPlay` / `VideoSurface` / `/hls` `/seg` 契约）。

不在这里负责：TV 版 UI、底栏 tab、把下载目录纳入「清理缓存」。

## 事实来源

- Rust：[`src-tauri/src/downloads/`](../../src-tauri/src/downloads/)（`queue` / `hls_job` / `remux` / `index` / `layout` / `commands`）
- 前端：[`src/features/downloads/`](../../src/features/downloads/)
- 薄挂钩：选集面板下载菜单、播放设置「下载本集」、我的「收藏 / 历史 / 下载」三 tab、设置「本地数据」、`Page` kind `downloads` / `localPlay`
- 协议：`lib.rs` / `linux_http.rs` / `ios_media_http.rs` 对 `/vod?k=` 走 `downloads::serve_vod`；iOS 的 AVFoundation 读不了 `hg://`，离线播放经 `media_http_origin()` 的 capability loopback（只多放行 `/vod`，仍受 capability、Host、Origin 约束）
- 前端离线播放页复用 `features/playback/mediaTransport` 的 `connectNativeMedia`（iOS 换成 loopback 基址；其它平台直接用 `LOCAL`），这是 `downloads → playback` 的明确功能复用

## 目录规范

用户可选下载根目录：

- 桌面：原生文件夹选择器
- Android：常用公开目录预设（`Download` / `Movies` / `Documents` / `HGhubX`），默认不落在 `/data/user/0/...`
- 其它：应用默认目录（iOS 优先 Documents）

```text
{root}/{剧名}/
  poster.jpg
  {剧名}.nfo          # Kodi/Jellyfin <tvshow>：简介、标签、评分等
  {剧名}_S01E01.mp4
```

同一部剧（`source_id` + `video_id`）的所有集永远写入索引里已登记的目录；只有新剧遇到被其它剧占用、
或用户已有的非空同名目录时，才改用 `剧名 (video_id)`。目录里只有 `poster.jpg`/`*.nfo` 的空壳（首集失败后的残留）可被复用。
剧名落盘前会去掉首尾的 `.` 与空白，Windows 保留设备名（`CON`、`NUL`、`COM1` 等）追加 `_`；
`resolve_under_root` 拒绝解析成下载根本身的路径（空路径、`.`），删除整剧不会清空下载根。
「删除整剧」会清理该剧涉及的全部目录（旧版本曾把后续集写进 `剧名 (id)`），仍被其它剧占用的目录保留。

NFO 在首集落盘时与封面一并写入（有简介/标签时会刷新）；文件名用清洗后的剧名，与文件夹同名。

索引保存在 `{app_data_dir}/download-index.json`（相对 root 的路径），避免用户挪目录后丢元数据映射。

每条剧/集记录自带落盘时的 `root`。更换下载目录时（`download_set_root` / `download_pick_root` / 「恢复默认」）：
队列里有排队或进行中的任务则拒绝（「有下载任务进行中…」）；否则先给 `root` 为空的旧记录补记旧根目录，
再切换。因此换目录后旧下载仍留在原位置，可继续播放与删除，只有之后的新下载写进新目录；
`/vod` 的越界检查针对记录自己的根目录。同名目录是否被其它剧占用也按根目录区分。

## 选集下载交互

选集顶栏「下载」打开菜单：当前集 / 整剧（未下载）/ 多选。多选模式下点集数勾选，底栏「下载选中」。格上只显示已下载/进行中角标，不再每格挂独立下载按钮。

## 状态转换

`queued → fetching → remuxing → done | error | canceled`

`remuxing` 只在分片全部落盘、转封装真正开始时设置；进度事件至少间隔 250 ms（完成时立即发出），已取消或已进入转封装的任务不接受迟到的进度。索引写入失败时任务落为失败（文件保留，重试直接命中「文件已存在」重新登记）。

并发：单 worker，整剧入队即多集依次执行；单个 HLS 任务内分片 4 路并发下载（按序号落盘，任一片失败整任务失败）。每个任务在独立 task 中运行，任务 panic 只记为该任务失败
（「下载任务异常中止，请重试」），队列继续执行后续任务，`running` 与 `active` 始终复位。

任务只能在创建它的视频源下执行：`source_call("playback")` 走当前激活源，执行前与取得播放信息后各核对一次
`active_source_id() == job.source_id`，不一致则落为失败（「视频源已切换，请切回原视频源后重试」），
避免把旧源的 `video_id` 发给新源。

## 失败行为

- 主播放列表有多个变体时选带宽最高者（偏好 HEVC 时优先 `hvc1`/`hev1`）；多个 `EXT-X-KEY` 分别保存为 `key_{i}.bin`；出现多个不同 `EXT-X-MAP` 的流直接报「暂不支持」。开始下载前用 `statvfs` / `GetDiskFreeSpaceExW` 检查根目录所在卷，剩余不足 256 MB 时任务失败
- 有 ffmpeg：转封装为 `{剧名}_S01Exx.mp4`；ffmpeg 失败、超时（20 分钟）时回退到下面的内置路径，取消会立即终止子进程
- 无 ffmpeg（常见于 Android）：先 AES-128 解密；fMP4 流式拼接为 `.mp4`；MPEG-TS 通过内置纯 Rust `ts2mp4` 转封装为单文件 `{剧名}_S01Exx.mp4`（支持 H.264/HEVC + AAC）；仅在解析失败时才兜底落盘本地片包 `{剧名}_S01Exx/index.m3u8`
- 直链（非 HLS）下载走 `stream::download_to_file`：流式写 `.part` 后 `rename`，只对连接（15 秒）与持续 30 秒无数据设上限，服务器给出 `Content-Length` 时校验完整；取消、失败、长度不符都会删除 `.part`；URL/DNS/重定向检查与其它抓取一致（`get_with_dns`）
- 无播放地址 / 拉流失败：脱敏错误写入任务，可再入队
- `/vod` 仅映射索引内文件及其同目录安全分片名，越界 403；视频文件只读取请求的 Range 区间（单次最多 8 MiB，无 Range 时才整读 200），播放列表整读并改写

## 清缓存与暂存目录

`cache_clear` 只清 WebView/媒体内存缓存，**永不删除**下载根目录，也跳过缓存目录下的 `dl-work`（进行中任务的分片暂存）。设置页文案已声明保留已下载剧集。
分片暂存在 `{app_cache_dir}/dl-work`；应用启动时（恢复队列前）整个 `dl-work` 会被清空。未完成任务写入 `{app_data_dir}/download-queue.json`，启动后按「排队中」恢复并从头下载（暂存不续传）。

`vod_key` 是随机 16 字节十六进制令牌，写在索引里，不能由剧集编号推出；重新下载沿用已有令牌，旧版本形如 `source:video:ep` 的令牌在加载索引时升级为随机令牌。

`download_root`、`download_list`、`download_enqueue`、`download_set_root`、`download_delete_*` 为 `async` 命令，阻塞的文件系统操作放在 `spawn_blocking`；`download_pick_root` 保持同步（桌面文件对话框需要主线程）。

## 本地播放

`LocalPlayerPage`：按账号观看历史续播同一 `videoId`+集数；顶部可选倍速（写入 `hghubx_local_play_rate`）；播放中每 5 秒把进度写入账号历史。

前端 `DownloadProvider` 把库数据与任务进度拆开：设置页等只订库数据；选集角标订状态指纹；下载列表订完整进度。

## 验证

```sh
cargo test --manifest-path src-tauri/Cargo.toml --lib downloads::
```

手动：单集下载 → 检查目录结构 → 断网从「已下载」播放；整剧取消；清缓存后文件仍在。
