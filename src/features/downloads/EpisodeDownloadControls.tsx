import { useMemo, useState, type ReactNode } from "react";
import { Button } from "../../shared/ui/ios/controls";
import { ICheck, IClose, IDownload } from "../../shared/ui/icons";
import { Modal } from "../../shared/ui/ui";
import { tr } from "../../shared/i18n";
import { useDownloadStatusVersion, useDownloadsOptional } from "./DownloadProvider";

export type EpisodeDlState = "done" | "active" | "idle";

export function useEpisodeDownloadStates(videoId: number, episodes: number[]) {
  const downloads = useDownloadsOptional();
  // 只跟状态指纹，不跟字节进度。
  const statusVersion = useDownloadStatusVersion();
  return useMemo(() => {
    const map = new Map<number, EpisodeDlState>();
    if (!downloads) return map;
    for (const ep of episodes) {
      const { done, job } = downloads.episodeState(videoId, ep);
      if (done) map.set(ep, "done");
      else if (job && (job.status === "queued" || job.status === "fetching" || job.status === "remuxing")) map.set(ep, "active");
      else map.set(ep, "idle");
    }
    return map;
  }, [downloads, episodes, videoId, downloads?.episodes, statusVersion]);
}

export type EpisodeDownloadMeta = {
  description?: string | null;
  tags?: string[];
  score?: number | null;
  author?: string | null;
  episodeCount?: number | null;
  finished?: boolean | null;
};

export function EpisodeDownloadToolbar({
  videoId,
  title,
  coverUrl,
  meta,
  episodes,
  current,
  picking,
  selected,
  onPickingChange,
  onSelectedChange,
}: {
  videoId: number;
  title: string;
  coverUrl?: string | null;
  meta?: EpisodeDownloadMeta;
  episodes: number[];
  current: number;
  picking: boolean;
  selected: number[];
  onPickingChange: (on: boolean) => void;
  onSelectedChange: (eps: number[]) => void;
}): ReactNode {
  const downloads = useDownloadsOptional();
  const states = useEpisodeDownloadStates(videoId, episodes);
  const [menuOpen, setMenuOpen] = useState(false);
  if (!downloads || !episodes.length) return null;

  const doneCount = episodes.filter((ep) => states.get(ep) === "done").length;
  const pending = episodes.filter((ep) => states.get(ep) !== "done");
  const currentState = states.get(current) ?? "idle";
  const allDone = episodes.length > 0 && doneCount === episodes.length;
  const showTitle = title || tr("未命名");
  const enqueue = (eps: number[]) => {
    const targets = eps.filter((ep) => states.get(ep) !== "done" && states.get(ep) !== "active");
    if (!targets.length) return;
    void downloads.enqueue({
      videoId,
      title: showTitle,
      coverUrl,
      episodes: targets,
      description: meta?.description,
      tags: meta?.tags,
      score: meta?.score,
      author: meta?.author,
      episodeCount: meta?.episodeCount ?? episodes.length,
      finished: meta?.finished,
    });
  };

  return (
    <>
      {!picking ? (
        <Button className="ios-filter-pill !min-h-8 px-3 text-[12px] text-on/90 pressable" onClick={() => setMenuOpen(true)}>
          <span className="inline-flex items-center gap-1">
            {allDone ? <ICheck size={13} /> : <IDownload size={13} />}
            {allDone
              ? tr("已下载")
              : doneCount > 0
                ? tr("已下 {0}/{1}", doneCount, episodes.length)
                : tr("下载")}
          </span>
        </Button>
      ) : (
        <Button
          className="ios-filter-pill !min-h-8 px-3 text-[12px] text-on/90 pressable"
          onClick={() => { onPickingChange(false); onSelectedChange([]); }}
        >
          {tr("取消选择")}
        </Button>
      )}

      <Modal label={tr("下载")} open={menuOpen} onClose={() => setMenuOpen(false)} width={320}>
        <div className="p-5">
          <div className="text-[15px] font-bold text-on">{tr("下载")}</div>
          <p className="text-[13px] text-mut mt-1.5">
            {allDone
              ? tr("全 {0} 集均已下载", episodes.length)
              : tr("共 {0} 集，已下载 {1} 集，未下载 {2} 集", episodes.length, doneCount, pending.length)}
          </p>
          <div className="mt-3 flex flex-col gap-2">
            <Button
              className="ios-settings-row w-full text-left rounded-(--r-sm) bg-s3 pressable !min-h-12"
              disabled={currentState === "done" || currentState === "active"}
              onClick={() => { enqueue([current]); setMenuOpen(false); }}
            >
              <div className="flex-1">
                <div className="text-[14px] text-on">{tr("下载当前集")}</div>
                <div className="text-[12px] text-mut">
                  {currentState === "done"
                    ? tr("第 {0} 集 · 已下载", current)
                    : currentState === "active"
                      ? tr("第 {0} 集 · 下载中", current)
                      : tr("第 {0} 集", current)}
                </div>
              </div>
              {currentState === "done" && <ICheck size={15} className="text-primary shrink-0" />}
            </Button>
            <Button
              className="ios-settings-row w-full text-left rounded-(--r-sm) bg-s3 pressable !min-h-12"
              disabled={!pending.length}
              onClick={() => { enqueue(pending); setMenuOpen(false); }}
            >
              <div className="flex-1">
                <div className="text-[14px] text-on">{tr("下载整剧")}</div>
                <div className="text-[12px] text-mut">
                  {allDone ? tr("全部已下载") : tr("未下载的 {0} 集", pending.length)}
                </div>
              </div>
              {allDone && <ICheck size={15} className="text-primary shrink-0" />}
            </Button>
            <Button
              className="ios-settings-row w-full text-left rounded-(--r-sm) bg-s3 pressable !min-h-12"
              onClick={() => { setMenuOpen(false); onPickingChange(true); onSelectedChange([]); }}
            >
              <div className="flex-1">
                <div className="text-[14px] text-on">{tr("选择多集…")}</div>
                <div className="text-[12px] text-mut">{tr("点选集数后再确认下载")}</div>
              </div>
            </Button>
          </div>
          <div className="flex justify-end mt-4">
            <Button className="ios-filter-pill !min-h-9 px-4" onClick={() => setMenuOpen(false)}>{tr("关闭")}</Button>
          </div>
        </div>
      </Modal>

      {picking && (
        <div className="pointer-events-none absolute inset-x-0 bottom-0 z-20 px-4 pb-3 pt-2">
          <div className="pointer-events-auto rounded-(--r-md) bg-s1 border border-line/50 shadow-lg px-3 py-2.5 flex items-center gap-2">
            <span className="text-[13px] text-on font-semibold tabular-nums">{tr("已选 {0}", selected.length)}</span>
            <Button
              className="ml-auto ios-filter-pill !min-h-9 px-3 text-[13px]"
              disabled={!selected.length}
              onClick={() => {
                enqueue(selected);
                onPickingChange(false);
                onSelectedChange([]);
              }}
            >
              {tr("下载选中")}
            </Button>
            <Button
              aria-label={tr("取消")}
              className="ios-icon-button"
              onClick={() => { onPickingChange(false); onSelectedChange([]); }}
            >
              <IClose size={16} />
            </Button>
          </div>
        </div>
      )}
    </>
  );
}

export function EpisodeCellBadge({ state }: { state: EpisodeDlState | "selected" }) {
  if (state === "idle") return null;
  if (state === "selected") {
    return (
      <span className="absolute -top-1 -right-1 w-5 h-5 rounded-full bg-primary text-on-primary grid place-items-center shadow-sm">
        <ICheck size={11} />
      </span>
    );
  }
  if (state === "done") {
    return (
      <span className="absolute -top-1 -right-1 w-5 h-5 rounded-full bg-s2 text-on/80 grid place-items-center shadow-sm" title={tr("已下载")}>
        <ICheck size={11} />
      </span>
    );
  }
  return (
    <span className="absolute -top-1 -right-1 w-5 h-5 rounded-full bg-s2 text-primary grid place-items-center shadow-sm text-[9px] font-bold">
      …
    </span>
  );
}
