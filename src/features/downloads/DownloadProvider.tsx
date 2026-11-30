import { listen } from "@tauri-apps/api/event";
import {
  createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, useSyncExternalStore,
  type ReactNode,
} from "react";
import { api } from "../../shared/api/api";
import { useStore } from "../../shared/model/store";
import { tr } from "../../shared/i18n";
import type {
  DownloadEpisodeRecord, DownloadJob, DownloadLibrary, DownloadRootInfo, DownloadRootPreset, DownloadSeriesRecord,
} from "./types";

type EnqueueArgs = {
  videoId: number;
  title: string;
  coverUrl?: string | null;
  episodes: number[];
  description?: string | null;
  tags?: string[];
  score?: number | null;
  author?: string | null;
  episodeCount?: number | null;
  finished?: boolean | null;
};

type DownloadLibraryValue = {
  ready: boolean;
  root: DownloadRootInfo | null;
  presets: DownloadRootPreset[];
  series: DownloadSeriesRecord[];
  episodes: DownloadEpisodeRecord[];
  refresh: () => Promise<void>;
  enqueue: (args: EnqueueArgs) => Promise<void>;
  cancelJob: (jobId: string) => Promise<void>;
  cancelSeries: (sourceId: string, videoId: number) => Promise<void>;
  deleteEpisode: (sourceId: string, videoId: number, ep: number) => Promise<void>;
  deleteSeries: (sourceId: string, videoId: number) => Promise<void>;
  pickRoot: () => Promise<void>;
  setRootPath: (path: string) => Promise<boolean>;
  resetRoot: () => Promise<void>;
  openRoot: () => Promise<void>;
  requestStoragePermission: () => boolean;
  canRequestStoragePermission: boolean;
};

type DownloadContextValue = DownloadLibraryValue & {
  jobs: DownloadJob[];
  activeCount: number;
  episodeState: (videoId: number, ep: number) => {
    done: DownloadEpisodeRecord | null;
    job: DownloadJob | null;
  };
};

const LibraryContext = createContext<DownloadLibraryValue | null>(null);

/** Tauri `invoke` rejects with the Rust `Err(String)` itself, not an `Error`. */
function errorText(e: unknown, fallback: string): string {
  if (typeof e === "string" && e.trim()) return e;
  if (e instanceof Error && e.message) return e.message;
  return fallback;
}

function isActiveStatus(status: DownloadJob["status"]) {
  return status === "queued" || status === "fetching" || status === "remuxing";
}

function statusFingerprint(jobs: DownloadJob[]): string {
  return jobs
    .map((j) => `${j.sourceId}:${j.videoId}:${j.ep}:${j.status}`)
    .sort()
    .join("|");
}

/** 进度与状态分轨：选集面板只订阅状态指纹，避免每个字节进度拖着整棵树重渲染。 */
const jobsStore = {
  jobs: [] as DownloadJob[],
  version: 0,
  statusVersion: 0,
  statusKey: "",
  listeners: new Set<() => void>(),
  set(next: DownloadJob[]) {
    const prevKey = this.statusKey;
    const nextKey = statusFingerprint(next);
    this.jobs = next;
    this.version += 1;
    this.statusKey = nextKey;
    if (nextKey !== prevKey) this.statusVersion += 1;
    for (const listener of this.listeners) listener();
  },
  subscribe(listener: () => void) {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  },
};

function useJobsSnapshot(): DownloadJob[] {
  const version = useSyncExternalStore(
    (onStoreChange) => jobsStore.subscribe(onStoreChange),
    () => jobsStore.version,
    () => 0,
  );
  void version;
  return jobsStore.jobs;
}

/** 订阅完整任务列表（含进度字段）；下载列表页、进度环使用。 */
export function useDownloadJobs(): DownloadJob[] {
  return useJobsSnapshot();
}

/** 只在排队/下载/封装/完成等状态变化时更新，忽略纯进度字段。 */
export function useDownloadStatusVersion(): number {
  return useSyncExternalStore(
    (onStoreChange) => jobsStore.subscribe(onStoreChange),
    () => jobsStore.statusVersion,
    () => 0,
  );
}

export function DownloadProvider({ children }: { children: ReactNode }) {
  const { activeSource, preferHevc, toast } = useStore();
  const sourceId = activeSource?.id ?? "";
  const sourceIdRef = useRef(sourceId);
  sourceIdRef.current = sourceId;
  const [ready, setReady] = useState(false);
  const [root, setRoot] = useState<DownloadRootInfo | null>(null);
  const [presets, setPresets] = useState<DownloadRootPreset[]>([]);
  const [series, setSeries] = useState<DownloadSeriesRecord[]>([]);
  const [episodes, setEpisodes] = useState<DownloadEpisodeRecord[]>([]);

  const applyLibrary = useCallback((lib: DownloadLibrary) => {
    setRoot(lib.root);
    setPresets(lib.presets ?? []);
    setSeries(lib.series);
    setEpisodes(lib.episodes);
    jobsStore.set(lib.jobs);
  }, []);

  const refresh = useCallback(async () => {
    try {
      const lib = await api.downloadList();
      applyLibrary(lib);
      setReady(true);
    } catch {
      setReady(true);
    }
  }, [applyLibrary]);

  useEffect(() => {
    void refresh();
  }, [refresh, sourceId]);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    void listen<DownloadJob>("hg:download-progress", (event) => {
      const job = event.payload;
      const prev = jobsStore.jobs;
      const idx = prev.findIndex(
        (j) => j.id === job.id || (j.sourceId === job.sourceId && j.videoId === job.videoId && j.ep === job.ep),
      );
      const next = idx < 0 ? [...prev, job] : prev.map((j, i) => (i === idx ? job : j));
      jobsStore.set(next);
      if (job.status === "done") {
        void refresh();
      }
    }).then((fn) => { unlisten = fn; }).catch(() => {});
    return () => { unlisten?.(); };
  }, [refresh]);

  const enqueue = useCallback(async (args: EnqueueArgs) => {
    if (!sourceId) {
      toast(tr("请先导入并激活视频源"), "info");
      return;
    }
    if (!args.episodes.length) {
      toast(tr("没有可下载的集数"), "info");
      return;
    }
    try {
      const created = await api.downloadEnqueue({
        sourceId,
        videoId: args.videoId,
        title: args.title,
        coverUrl: args.coverUrl ?? null,
        episodes: args.episodes,
        preferHevc,
        description: args.description ?? null,
        tags: args.tags ?? [],
        score: args.score ?? null,
        author: args.author ?? null,
        episodeCount: args.episodeCount ?? null,
        finished: args.finished ?? null,
      });
      const queued = created.filter((j) => isActiveStatus(j.status)).length;
      const already = created.filter((j) => j.status === "done").length;
      if (queued > 0) toast(tr("已加入下载队列（{0} 集）", queued), "ok");
      else if (already > 0) toast(tr("所选剧集已下载"), "info");
      else toast(tr("没有新的下载任务"), "info");
      const keyOf = (j: DownloadJob) => `${j.sourceId}:${j.videoId}:${j.ep}`;
      const map = new Map(jobsStore.jobs.map((j) => [keyOf(j), j]));
      for (const job of created) map.set(keyOf(job), job);
      jobsStore.set([...map.values()]);
    } catch (e) {
      toast(errorText(e, tr("下载失败")), "info");
    }
  }, [preferHevc, sourceId, toast]);

  const cancelJob = useCallback(async (jobId: string) => {
    try {
      await api.downloadCancel(jobId);
      await refresh();
    } catch (e) {
      toast(errorText(e, tr("取消失败")), "info");
    }
  }, [refresh, toast]);

  const cancelSeries = useCallback(async (sid: string, videoId: number) => {
    try {
      await api.downloadCancelSeries(sid, videoId);
      await refresh();
    } catch (e) {
      toast(errorText(e, tr("取消失败")), "info");
    }
  }, [refresh, toast]);

  const deleteEpisode = useCallback(async (sid: string, videoId: number, ep: number) => {
    try {
      await api.downloadDeleteEpisode(sid, videoId, ep);
      await refresh();
      toast(tr("已删除本集下载"), "info");
    } catch (e) {
      toast(errorText(e, tr("删除失败")), "info");
    }
  }, [refresh, toast]);

  const deleteSeries = useCallback(async (sid: string, videoId: number) => {
    try {
      await api.downloadDeleteSeries(sid, videoId);
      await refresh();
      toast(tr("已删除整剧下载"), "info");
    } catch (e) {
      toast(errorText(e, tr("删除失败")), "info");
    }
  }, [refresh, toast]);

  const pickRoot = useCallback(async () => {
    try {
      const next = await api.downloadPickRoot();
      setRoot(next);
      toast(tr("已更新下载目录"), "ok");
      await refresh();
    } catch (e) {
      toast(errorText(e, tr("未能选择目录")), "info");
    }
  }, [refresh, toast]);

  const setRootPath = useCallback(async (path: string): Promise<boolean> => {
    try {
      const next = await api.downloadSetRoot(path);
      setRoot(next);
      toast(tr("已更新下载目录"), "ok");
      await refresh();
      return true;
    } catch (e) {
      toast(errorText(e, tr("未能设置目录")), "info");
      return false;
    }
  }, [refresh, toast]);

  const canRequestStoragePermission = Boolean(
    typeof window !== "undefined"
      && (window as unknown as { __HG_ANDROID__?: { requestStoragePermission?: () => boolean } })
        .__HG_ANDROID__?.requestStoragePermission,
  );

  const requestStoragePermission = useCallback((): boolean => {
    const bridge = (window as unknown as {
      __HG_ANDROID__?: { requestStoragePermission?: () => boolean };
    }).__HG_ANDROID__;
    if (!bridge?.requestStoragePermission) return false;
    try {
      return Boolean(bridge.requestStoragePermission());
    } catch {
      return false;
    }
  }, []);

  useEffect(() => {
    const onResume = () => {
      if (document.visibilityState === "visible") void refresh();
    };
    document.addEventListener("visibilitychange", onResume);
    window.addEventListener("focus", onResume);
    return () => {
      document.removeEventListener("visibilitychange", onResume);
      window.removeEventListener("focus", onResume);
    };
  }, [refresh]);

  const resetRoot = useCallback(async () => {
    try {
      const next = await api.downloadSetRoot(null);
      setRoot(next);
      toast(tr("已恢复默认下载目录"), "ok");
      await refresh();
    } catch (e) {
      toast(errorText(e, tr("重置失败")), "info");
    }
  }, [refresh, toast]);

  const openRoot = useCallback(async () => {
    try {
      await api.downloadOpenRoot();
    } catch (e) {
      toast(errorText(e, tr("无法打开下载目录")), "info");
    }
  }, [toast]);

  const library = useMemo<DownloadLibraryValue>(() => ({
    ready, root, presets, series, episodes,
    refresh, enqueue, cancelJob, cancelSeries, deleteEpisode, deleteSeries,
    pickRoot, setRootPath, resetRoot, openRoot,
    requestStoragePermission, canRequestStoragePermission,
  }), [
    ready, root, presets, series, episodes,
    refresh, enqueue, cancelJob, cancelSeries, deleteEpisode, deleteSeries,
    pickRoot, setRootPath, resetRoot, openRoot,
    requestStoragePermission, canRequestStoragePermission,
  ]);

  return <LibraryContext.Provider value={library}>{children}</LibraryContext.Provider>;
}

function pickEpisodeJob(jobs: DownloadJob[], sourceId: string, videoId: number, ep: number): DownloadJob | null {
  return jobs
    .filter((j) => j.sourceId === sourceId && j.videoId === videoId && j.ep === ep)
    .sort((a, b) => {
      const rank = (s: DownloadJob["status"]) =>
        s === "fetching" || s === "remuxing" ? 0 : s === "queued" ? 1 : s === "error" ? 2 : 3;
      return rank(a.status) - rank(b.status);
    })[0] ?? null;
}

export function useDownloads(): DownloadContextValue {
  const library = useContext(LibraryContext);
  if (!library) {
    throw new Error("useDownloads must be used within DownloadProvider");
  }
  const jobs = useJobsSnapshot();
  const { activeSource } = useStore();
  const sourceId = activeSource?.id ?? "";
  const activeCount = useMemo(
    () => jobs.filter((j) => isActiveStatus(j.status)).length,
    [jobs],
  );
  const episodeState = useCallback((videoId: number, ep: number) => {
    const done = library.episodes.find((e) => e.sourceId === sourceId && e.videoId === videoId && e.ep === ep) ?? null;
    return { done, job: pickEpisodeJob(jobs, sourceId, videoId, ep) };
  }, [jobs, library.episodes, sourceId]);
  return { ...library, jobs, activeCount, episodeState };
}

/** 库数据 + 动作；不订阅字节级进度（设置页、选目录等）。 */
export function useDownloadsOptional(): DownloadContextValue | null {
  const library = useContext(LibraryContext);
  const { activeSource } = useStore();
  const sourceId = activeSource?.id ?? "";
  return useMemo(() => {
    if (!library) return null;
    const jobs = jobsStore.jobs;
    return {
      ...library,
      jobs,
      activeCount: jobs.filter((j) => isActiveStatus(j.status)).length,
      episodeState: (videoId: number, ep: number) => {
        const done = library.episodes.find((e) => e.sourceId === sourceId && e.videoId === videoId && e.ep === ep) ?? null;
        return { done, job: pickEpisodeJob(jobsStore.jobs, sourceId, videoId, ep) };
      },
    };
  }, [library, sourceId, library?.episodes]);
}

/** Safe hook for panels that may render outside the provider during tests. */
export function useDownloadsLibraryOptional(): DownloadLibraryValue | null {
  return useContext(LibraryContext);
}

export function downloadProgressPercent(job: DownloadJob | null | undefined): number {
  if (!job) return 0;
  if (job.status === "done") return 100;
  if (job.status === "remuxing") return 99;
  if (job.status === "fetching" && job.totalParts > 0) {
    return Math.min(99, Math.round((job.doneParts / job.totalParts) * 99));
  }
  return 0;
}

export function downloadProgressLabel(job: DownloadJob | null | undefined): string {
  if (!job) return "";
  if (job.status === "queued") return tr("排队中");
  if (job.status === "fetching") {
    if (job.totalParts > 0) {
      if (job.doneParts >= job.totalParts) return tr("封装中 99%");
      return tr("下载中 {0}%", downloadProgressPercent(job));
    }
    return tr("准备中 0%");
  }
  if (job.status === "remuxing") return tr("封装中 99%");
  if (job.status === "error") return job.error || tr("下载失败");
  if (job.status === "canceled") return tr("已取消");
  if (job.status === "done") return tr("已下载");
  return "";
}
