# 离线下载待办清单

审查日期：2026-11-30，对象：`download` 分支的离线下载功能（`src-tauri/src/downloads/`、`src/features/downloads/`、`lib.rs` 与 `linux_http.rs` 的 `/vod` 挂钩）。
来源：只读代码审查；除 D-01 外均为按代码推演，未实跑，标「待核实」的需先复现。
子系统契约见 [`subsystems/downloads.md`](subsystems/downloads.md)。

处理规则（来自 `AGENTS.md`）：

- 一个 PR 只解决一个目标；纯移动与行为修复分开。
- 行为修复先加能在旧代码上失败的回归，再做最小修复；新增测试须先经维护者同意。
- 修完同步 `subsystems/downloads.md`，并在 `lessons.md` 补一行。

状态列：`待办` / `进行中` / `完成` / `待核实`。

## P0：必须修（数据错乱或功能不可用）

| 编号 | 问题 | 位置 | 影响 | 建议修法 | 状态 |
|---|---|---|---|---|---|
| D-01 | 同一部剧被拆成两个文件夹 | `queue.rs` 的 `allocate_folder` | 第 1 集落在 `Show`，之后落在 `Show (id)`；封面与 NFO 各写一份；「删除整剧」只清最后一个目录，残留文件。已用临时测试实测：`ep1 folder="Show" ep2 folder="Show (7)"` | 先查 `INDEX` 中该 `(source, video_id)` 已有的 `folder` 并复用；仅在不同 `video_id` 撞名时才加 `(id)` | 已修复 |
| D-02 | 切换视频源后，排队任务下载到错误内容 | `queue.rs` 的 `run_one`、`api/mod.rs` 的 `source_call` | `source_call` 走 `invoke_active`，不看 `job.source_id`；切源后旧 `video_id` 被拿去请求新源，却以旧源 key 入索引 | 执行前校验激活源等于 `job.source_id`，不一致则标记失败或暂停；或让调用支持指定源 | 已修复 |
| D-03 | 直链 MP4 无法下载大文件 | `queue.rs` 非 HLS 分支、`net/edge.rs` 的 `fetch_bytes` | `fetch_bytes` 整体 22 秒死线（单次 11 秒）且整文件进内存；超过 22 秒即失败 | 改为流式下载，边收边写 `.part` 再 `rename`；补进度与取消 | 已修复（常驻回归待核实） |
| D-04 | 本地播放每次读整个文件进内存 | `downloads/mod.rs` 的 `serve_vod`、`LocalPlayerPage.tsx` | `std::fs::read` 读全文件后才套 Range，拖动进度条一次整读一遍；MP4 还会先发 `Range: bytes=0-15` 探测，同样整读 | 用 `seek` + `take` 只读请求区间并返回 `206`；删除前端探测（`isHls` 已可由索引判断） | 已修复 |

## P1：高风险（需核实或决策）

| 编号 | 问题 | 位置 | 影响 | 建议修法 | 状态 |
|---|---|---|---|---|---|
| D-05 | 剧名为 `.` 时可能删掉整个下载根目录 | `layout.rs` 的 `sanitize_title`、`resolve_under_root`，`commands.rs` 的 `download_delete_series` | `.` 被判为合法目录，剧目录即 root；删除整剧会对 root 执行 `remove_dir_all` | `sanitize_title` 去掉首尾 `.` 与空格；拒绝 `.`、`..` 与 Windows 保留名（CON、NUL 等） | 已修复 |
| D-06 | 队列可能永久卡死 | `queue.rs` 的 `spawn_worker` | `running` 仅在队列取空时复位；`run_one` panic 或锁中毒后保持 `true`，后续入队不再启动 | 用 guard 或 `catch_unwind` 保证退出时复位 `running` 与 `active` | 已修复 |
| D-07 | iOS 离线播放可能不可用 | `ios_media_http.rs`（只放行 `/hls`、`/seg`） | 按不变量 5，iOS AVFoundation 只走 capability loopback，自定义协议可能播不了；文档却写 iOS 默认目录为 Documents | 真机验证；不可用则为 loopback 增加受限 `/vod` 路由，或文档注明限制 | 已修复（loopback 实测，iOS 真机待核实） |
| D-08 | 切换下载目录后旧下载「消失」，且与运行中任务竞态 | `index.rs` 的 `set_root`、`queue.rs` 的 `run_one` | 索引存相对 root 的路径，换 root 后旧文件解析不到、状态变未下载、会重复下载；任务开始读旧 root、完成写入新 root 下的相对路径 | 换 root 前提示或迁移；有活动任务时拒绝换 root | 已修复（常驻回归待核实） |

## P2：优化（性能与体验）

| 编号 | 问题 | 位置 | 建议 | 状态 |
|---|---|---|---|---|
| D-09 | 分片串行下载，无并发、无分片级重试 | `hls_job.rs` 的 `download_stream_to_mp4` | 4 至 6 路并发，按序落盘；单片失败重试 | 已修复（4 路并发，单片重试沿用 `net` 层；实测公开 HLS 流下载与封装成功，常驻回归待核实） |
| D-10 | 进度事件过密，前端整体重渲染 | `queue.rs` 的进度回调、`DownloadProvider.tsx` | 按百分比变化或 200ms 节流；拆分 Provider 的进度订阅，避免选集面板随之重渲染 | 部分完成（后端限频 250 ms；Provider 拆分订阅未做） |
| D-11 | ffmpeg 失败不回退内置转封装，且无超时与取消 | `remux.rs` 的 `remux_hls_to_mp4`、`remux_with_ffmpeg` | ffmpeg 失败后回退 `ts2mp4` 与 fMP4 拼接；给子进程加超时并响应取消 | 已修复（ffmpeg 失败回退内置路径、20 分钟超时、响应取消；常驻回归待核实） |
| D-12 | fMP4 拼接把整集读进内存 | `remux.rs` 的 `concat_fmp4` | 边读边写 `.part` | 已修复（流式拼接） |
| D-13 | 索引写失败被吞，UI 却显示完成 | `queue.rs` 的 `finalize_done`（`let _ = upsert_*`） | 失败时标记任务错误并清理文件 | 已修复（索引写失败落为任务失败；常驻回归待核实） |
| D-14 | 每集重复抓封面、重写 NFO | `queue.rs` 的 `run_one` | 封面与 NFO 已存在且内容未变时跳过 | 部分完成（NFO 内容未变不重写；封面原本已存在即跳过） |
| D-15 | 同步命令占用主线程 | `commands.rs`（`download_list` 每次写探针文件，`download_delete_*` 递归删除） | 改 `async` 或 `spawn_blocking`；探针结果缓存 | 部分完成（命令改 `async` + `spawn_blocking`；`download_list` 的写探针未缓存） |
| D-16 | 取消时状态闪烁；`Remuxing` 状态几乎看不到 | `queue.rs` 的 `cancel_job`、进度回调、`run_one` | 进度回调不覆盖 `Canceled`；在转封装真正开始时设状态；用返回值代替 `.mp4.actual` 边车文件 | 已修复（`Remuxing` 在转封装开始时设置，进度不覆盖终态，边车文件改为返回值；常驻回归待核实） |
| D-17 | `vod_key` 可猜测 | `layout.rs` 的 `episode_key`、`serve_vod` | 改为随机 token，仅索引内有效；同步 `subsystems/downloads.md` 中「opaque」的描述 | 已修复（随机令牌，旧令牌启动时升级；常驻回归待核实） |
| D-18 | HLS 解析限制 | `hls_job.rs` 的 `load_media_assets`、`parse_media_playlist` | 主列表按分辨率或 HEVC 选变体；多个 `EXT-X-KEY`、`EXT-X-MAP` 分别保存；下载前检查磁盘空间 | 部分完成（变体选择、多 key；多 `EXT-X-MAP` 明确拒绝；磁盘空间检查未做，依赖中无合适 crate） |
| D-19 | 任务不持久化，崩溃残留临时目录 | `queue.rs`、`dl-work` | 启动时清理 `dl-work`；评估是否持久化未完成队列 | 部分完成（启动清理 `dl-work`，清缓存跳过它；未完成队列不持久化） |
| D-20 | 前端细节 | `DownloadProvider.tsx` 的 `pickRoot`、`LocalPlayerPage.tsx` | `pickRoot` 选完后调用 `refresh()`；本地播放补续播、倍速、观看历史（需先确认范围） | 部分完成（`pickRoot` 后刷新；本地播放续播/倍速/历史需先确认范围，未做） |

## P3：测试与文档

| 编号 | 事项 | 说明 | 状态 |
|---|---|---|---|
| D-21 | 补回归测试 | 现有 `downloads/` 单测只覆盖 layout、nfo、remux 工具函数；队列、索引、`serve_vod` 无覆盖。建议每个 P0/P1 修复配一个红转绿回归，**新增前须先经维护者同意** | 待办 |
| D-22 | 同步文档 | 修复后更新 `subsystems/downloads.md`（目录规范、状态转换、失败行为、`vod_key`、换 root 行为）并在 `lessons.md` 补行 | 待办 |
| D-23 | 合并前的非下载项 | `make purity` 因 `DEFAULT_SOURCE_URL` 失败（`SourceOnboarding.tsx`、`SourceManager.tsx`），向 `main` 提 PR 前需处理或接受 CI 报红 | 待办 |

## 建议顺序

1. 小改动高收益：D-01、D-02、D-05、D-06。
2. 流式化：D-03、D-04。
3. 核实 D-07，再处理 D-08。
4. 按需推进 P2，再补 D-21、D-22。
