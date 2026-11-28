import { useMemo, useState } from "react";
import { Button, Surface } from "../../shared/ui/ios/controls";
import { Empty, Modal } from "../../shared/ui/ui";
import { IChevR, IDownload, IFilm, IFolder, ITrash } from "../../shared/ui/icons";
import { cover as imageCover, isMobile } from "../../shared/api/api";
import { useStore } from "../../shared/model/store";
import { tr } from "../../shared/i18n";
import { downloadProgressLabel, downloadProgressPercent, useDownloads } from "./DownloadProvider";
import type { DownloadEpisodeRecord, DownloadJob, DownloadRootInfo, DownloadSeriesRecord } from "./types";

function formatBytes(n: number): string {
  if (!n || n < 0) return "0 B";
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  if (n < 1024 * 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`;
  return `${(n / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

function jobIsActive(job: DownloadJob) {
  return job.status === "queued" || job.status === "fetching" || job.status === "remuxing";
}

function friendlyPath(path: string): string {
  if (!path) return path;
  // Hide opaque app sandbox prefixes for display.
  const trimmed = path
    .replace(/^\/data\/user\/\d+\//, "")
    .replace(/^\/data\/data\//, "");
  if (trimmed !== path) return tr("应用私有目录（不建议）");
  return path;
}

function RootPicker({
  root,
  presets,
  onPickPreset,
  onPickFolder,
  onReset,
  onOpen,
  onRequestPermission,
  canRequestPermission,
}: {
  root: DownloadRootInfo | null;
  presets: { id: string; label: string; path: string }[];
  onPickPreset: (path: string) => Promise<boolean>;
  onPickFolder: () => void;
  onReset: () => void;
  onOpen: () => void;
  onRequestPermission: () => void;
  canRequestPermission: boolean;
}) {
  const [open, setOpen] = useState(false);
  const [permPrompt, setPermPrompt] = useState(false);
  const needsPermission = Boolean(root && !root.writable);
  return (
    <>
      <Surface className="ios-setting-group">
        <div className="ios-settings-row">
          <span className="ios-setting-icon"><IFolder size={16} /></span>
          <div className="flex-1 min-w-0">
            <div className="text-[14px] text-on">{tr("下载目录")}</div>
            <div className="text-[12px] text-mut break-all">{friendlyPath(root?.path || "") || tr("加载中…")}</div>
          </div>
          <Button className="ios-filter-pill !min-h-8 px-3 text-[12px] shrink-0" onClick={() => setOpen(true)}>
            {tr("更改")}
          </Button>
        </div>
        {needsPermission && (
          <div className="ios-settings-row">
            <div className="flex-1 min-w-0">
              <div className="text-[13px] font-semibold text-danger">{tr("缺少目录写入权限")}</div>
              <div className="text-[12px] text-mut mt-0.5">
                {canRequestPermission
                  ? tr("请先在系统设置中授予文件存储权限，否则无法保存到该目录。")
                  : tr("当前目录不可写入，请更改下载目录或检查系统权限。")}
              </div>
            </div>
            {canRequestPermission && (
              <Button
                className="ios-filter-pill !min-h-8 px-3 text-[12px] bg-primary text-on-primary shrink-0"
                onClick={onRequestPermission}
              >
                {tr("去授权")}
              </Button>
            )}
          </div>
        )}
      </Surface>

      <Modal label={tr("选择下载目录")} open={open} onClose={() => setOpen(false)} width={340}>
        <div className="p-5">
          <div className="text-[15px] font-bold text-on">{tr("选择下载目录")}</div>
          <p className="text-[13px] text-mut leading-relaxed mt-2">
            {tr("文件会保存到所选文件夹下的剧名子目录中。")}
          </p>
          <div className="mt-3 flex flex-col gap-2">
            {presets.map((preset) => (
              <Button
                key={preset.id}
                className="ios-settings-row w-full text-left rounded-(--r-sm) bg-s3 pressable !min-h-12"
                onClick={() => {
                  void onPickPreset(preset.path).then((ok) => {
                    setOpen(false);
                    if (!ok && canRequestPermission) setPermPrompt(true);
                  });
                }}
              >
                <div className="flex-1 min-w-0">
                  <div className="text-[14px] text-on">{preset.label}</div>
                  <div className="text-[12px] text-mut break-all">{friendlyPath(preset.path)}</div>
                </div>
              </Button>
            ))}
            {root?.canPick && (
              <Button
                className="ios-settings-row w-full text-left rounded-(--r-sm) bg-s3 pressable !min-h-12"
                onClick={() => {
                  setOpen(false);
                  onPickFolder();
                }}
              >
                <div className="text-[14px] text-on">{tr("浏览文件夹…")}</div>
              </Button>
            )}
            {root?.custom && (
              <Button
                className="ios-filter-pill !min-h-9 px-3 text-[12px] self-start"
                onClick={() => {
                  onReset();
                  setOpen(false);
                }}
              >
                {tr("恢复默认")}
              </Button>
            )}
          </div>
          <div className="flex justify-end gap-2 mt-4">
            {!isMobile && (
              <Button className="ios-filter-pill !min-h-9 px-4" onClick={() => { onOpen(); }}>{tr("打开目录")}</Button>
            )}
            <Button className="ios-filter-pill !min-h-9 px-4" onClick={() => setOpen(false)}>{tr("关闭")}</Button>
          </div>
        </div>
      </Modal>

      <Modal label={tr("需要存储权限")} open={permPrompt} onClose={() => setPermPrompt(false)} width={330}>
        <div className="p-5">
          <div className="text-[15px] font-bold text-on">{tr("需要存储权限")}</div>
          <p className="text-[13px] text-mut leading-relaxed mt-2">
            {tr("访问系统「下载 / 影片 / 文档」等公开文件夹需要文件存储权限。授权后返回应用即可选择该目录。")}
          </p>
          <div className="flex justify-end gap-2 mt-4">
            <Button className="ios-filter-pill !min-h-9 px-4" onClick={() => setPermPrompt(false)}>{tr("稍后")}</Button>
            <Button
              className="ios-filter-pill !min-h-9 px-4 bg-primary text-on-primary"
              onClick={() => {
                setPermPrompt(false);
                onRequestPermission();
              }}
            >
              {tr("去授权")}
            </Button>
          </div>
        </div>
      </Modal>
    </>
  );
}

/** Shared download library UI for Profile tab and standalone page. */
export function DownloadsPanel({ embedded = false }: { embedded?: boolean }) {
  const { push } = useStore();
  const {
    root, series, episodes, jobs, activeCount, presets,
    enqueue, cancelJob, cancelSeries, deleteEpisode, deleteSeries,
    pickRoot, resetRoot, openRoot, setRootPath,
    requestStoragePermission, canRequestStoragePermission,
  } = useDownloads();
  const [expanded, setExpanded] = useState<string | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<
    | { kind: "episode"; sourceId: string; videoId: number; ep: number; title: string }
    | { kind: "series"; sourceId: string; videoId: number; title: string }
    | null
  >(null);

  const bySeries = useMemo(() => {
    const map = new Map<string, {
      series: DownloadSeriesRecord | null;
      episodes: DownloadEpisodeRecord[];
      jobs: DownloadJob[];
    }>();
    for (const s of series) {
      map.set(`${s.sourceId}:${s.videoId}`, { series: s, episodes: [], jobs: [] });
    }
    for (const ep of episodes) {
      const key = `${ep.sourceId}:${ep.videoId}`;
      const slot = map.get(key) ?? {
        series: {
          sourceId: ep.sourceId,
          videoId: ep.videoId,
          title: ep.title,
          folder: ep.folder,
          coverUrl: null,
          hasPoster: false,
        },
        episodes: [],
        jobs: [],
      };
      slot.episodes.push(ep);
      map.set(key, slot);
    }
    for (const job of jobs) {
      if (!jobIsActive(job) && job.status !== "error") continue;
      const key = `${job.sourceId}:${job.videoId}`;
      const slot = map.get(key) ?? {
        series: {
          sourceId: job.sourceId,
          videoId: job.videoId,
          title: job.title,
          folder: "",
          coverUrl: job.coverUrl ?? null,
          hasPoster: false,
        },
        episodes: [],
        jobs: [],
      };
      slot.jobs.push(job);
      map.set(key, slot);
    }
    return [...map.values()].sort((a, b) =>
      (a.series?.title || "").localeCompare(b.series?.title || "", "zh"),
    );
  }, [series, episodes, jobs]);

  return (
    <div className={embedded ? "flex flex-col gap-3" : ""}>
      {!embedded && activeCount > 0 && (
        <div className="text-[12px] text-mut tabular-nums">{tr("下载中 {0}", activeCount)}</div>
      )}

      <RootPicker
        root={root}
        presets={presets}
        onPickPreset={(path) => setRootPath(path)}
        onPickFolder={() => void pickRoot()}
        onReset={() => void resetRoot()}
        onOpen={() => void openRoot()}
        onRequestPermission={() => { requestStoragePermission(); }}
        canRequestPermission={canRequestStoragePermission}
      />

      {!bySeries.length ? (
        <Empty
          icon={<IDownload size={24} />}
          title={tr("还没有下载")}
          sub={tr("在选集里点「下载」，可选本集、多选或整剧")}
        />
      ) : (
        <div className="flex flex-col gap-3">
          {bySeries.map((group) => {
            const s = group.series!;
            const key = `${s.sourceId}:${s.videoId}`;
            const open = expanded === key;
            const poster = s.coverUrl ? imageCover(s.coverUrl) : undefined;
            const activeJobs = group.jobs.filter(jobIsActive);
            const failedJobs = group.jobs.filter((j) => j.status === "error");
            const totalBytes = group.episodes.reduce((sum, ep) => sum + (ep.bytes || 0), 0);
            const retryEpisodes = (eps: number[]) => {
              if (!eps.length) return;
              void enqueue({
                videoId: s.videoId,
                title: s.title,
                coverUrl: s.coverUrl,
                episodes: eps,
              });
            };
            return (
              <Surface key={key} className="ios-setting-group overflow-hidden">
                <Button
                  className="w-full text-left flex items-center gap-3 pressable !min-h-[72px]"
                  onClick={() => setExpanded(open ? null : key)}
                  aria-expanded={open}
                >
                  <div className="w-11 h-[58px] rounded-(--r-sm) bg-s3 overflow-hidden shrink-0 grid place-items-center">
                    {poster ? (
                      <img src={poster} alt="" className="w-full h-full object-cover" />
                    ) : (
                      <IFilm size={18} className="text-mut" />
                    )}
                  </div>
                  <div className="flex-1 min-w-0">
                    <div className="text-[15px] font-semibold text-on truncate">{s.title}</div>
                    <div className="text-[12px] text-mut mt-0.5">
                      {tr("{0} 集已下载", group.episodes.length)}
                      {totalBytes > 0 ? ` · ${formatBytes(totalBytes)}` : ""}
                      {activeJobs.length ? ` · ${tr("下载中 {0}", activeJobs.length)}` : ""}
                    </div>
                  </div>
                  <IChevR size={16} className={`text-mut shrink-0 transition-transform ${open ? "rotate-90" : ""}`} />
                </Button>

                {open && (
                  <div className="px-4 pb-3">
                    <div className="flex items-center gap-2 py-2">
                      {activeJobs.length > 0 && (
                        <Button
                          className="ios-filter-pill !min-h-8 px-3 text-[12px]"
                          onClick={() => void cancelSeries(s.sourceId, s.videoId)}
                        >
                          {tr("取消下载")}
                        </Button>
                      )}
                      <Button
                        className="ios-filter-pill !min-h-8 px-3 text-[12px] text-danger"
                        onClick={() => setDeleteTarget({
                          kind: "series",
                          sourceId: s.sourceId,
                          videoId: s.videoId,
                          title: s.title,
                        })}
                      >
                        {tr("删除整剧")}
                      </Button>
                      {failedJobs.length > 0 && (
                        <Button
                          className="ml-auto ios-filter-pill !min-h-8 px-3 text-[12px] text-primary"
                          onClick={() => retryEpisodes(failedJobs.map((j) => j.ep))}
                        >
                          {tr("重试失败")}
                        </Button>
                      )}
                    </div>

                    <div className="flex flex-col gap-2">
                      {group.episodes.map((ep) => (
                        <div key={`${ep.ep}-done`} className="flex items-center gap-2 rounded-(--r-sm) bg-s3/70 px-3 py-2.5">
                          <Button
                            className="flex-1 text-left min-w-0 pressable"
                            onClick={() => push({
                              kind: "localPlay",
                              title: s.title,
                              vodKey: ep.vodKey,
                              ep: ep.ep,
                              videoId: ep.videoId,
                            })}
                          >
                            <div className="text-[13px] font-semibold text-on">{tr("第 {0} 集", ep.ep)}</div>
                            <div className="text-[11px] text-mut truncate">{formatBytes(ep.bytes)}</div>
                          </Button>
                          <Button
                            aria-label={tr("删除本集")}
                            className="ios-icon-button text-danger"
                            onClick={() => setDeleteTarget({
                              kind: "episode",
                              sourceId: ep.sourceId,
                              videoId: ep.videoId,
                              ep: ep.ep,
                              title: s.title,
                            })}
                          >
                            <ITrash size={15} />
                          </Button>
                        </div>
                      ))}
                      {group.jobs.filter((j) => jobIsActive(j) || j.status === "error").map((job) => {
                        const pct = downloadProgressPercent(job);
                        return (
                          <div key={job.id} className="flex items-center gap-2 rounded-(--r-sm) bg-s3/70 px-3 py-2.5">
                            <div className="flex-1 min-w-0">
                              <div className="flex items-center justify-between gap-2">
                                <div className="text-[13px] font-semibold text-on">{tr("第 {0} 集", job.ep)}</div>
                                {jobIsActive(job) && job.bytes > 0 && (
                                  <span className="text-[11px] text-mut tabular-nums shrink-0">
                                    {formatBytes(job.bytes)}
                                  </span>
                                )}
                              </div>
                              <div className={`text-[11px] ${job.status === "error" ? "text-danger break-words" : "text-mut truncate"}`}>
                                {downloadProgressLabel(job)}
                              </div>
                              {jobIsActive(job) && (
                                <div className="mt-1.5 h-1 w-full rounded-full bg-s4 overflow-hidden">
                                  <div
                                    className="h-full rounded-full bg-primary transition-[width] duration-200"
                                    style={{ width: `${Math.max(pct, job.status === "fetching" ? 2 : 0)}%` }}
                                  />
                                </div>
                              )}
                            </div>
                            {jobIsActive(job) ? (
                              <Button
                                className="ios-filter-pill !min-h-8 px-3 text-[12px]"
                                onClick={() => void cancelJob(job.id)}
                              >
                                {tr("取消")}
                              </Button>
                            ) : job.status === "error" ? (
                              <Button
                                className="ios-filter-pill !min-h-8 px-3 text-[12px] text-primary"
                                onClick={() => retryEpisodes([job.ep])}
                              >
                                {tr("重试")}
                              </Button>
                            ) : null}
                          </div>
                        );
                      })}
                    </div>
                  </div>
                )}
              </Surface>
            );
          })}
        </div>
      )}

      <Modal
        label={tr("确认删除")}
        open={Boolean(deleteTarget)}
        onClose={() => setDeleteTarget(null)}
        width={330}
      >
        <div className="p-5">
          <div className="text-[15px] font-bold text-on">{tr("确认删除")}</div>
          <p className="text-[13px] text-mut leading-relaxed mt-2">
            {deleteTarget?.kind === "series"
              ? tr("将删除「{0}」的全部已下载文件，此操作不可恢复。", deleteTarget.title)
              : tr("将删除「{0}」第 {1} 集的本地下载文件。", deleteTarget?.title ?? "", deleteTarget?.kind === "episode" ? deleteTarget.ep : "")}
          </p>
          <div className="flex justify-end gap-2 mt-4">
            <Button className="ios-filter-pill !min-h-9 px-4" onClick={() => setDeleteTarget(null)}>{tr("取消")}</Button>
            <Button
              className="ios-filter-pill !min-h-9 px-4 bg-danger text-on-primary"
              onClick={() => {
                if (!deleteTarget) return;
                if (deleteTarget.kind === "series") {
                  void deleteSeries(deleteTarget.sourceId, deleteTarget.videoId);
                } else {
                  void deleteEpisode(deleteTarget.sourceId, deleteTarget.videoId, deleteTarget.ep);
                }
                setDeleteTarget(null);
              }}
            >
              {tr("删除")}
            </Button>
          </div>
        </div>
      </Modal>
    </div>
  );
}
