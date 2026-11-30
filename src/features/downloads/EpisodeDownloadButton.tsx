import { Button } from "../../shared/ui/ios/controls";
import { ICheck, IDownload } from "../../shared/ui/icons";
import { tr } from "../../shared/i18n";
import { downloadProgressLabel, useDownloadJobs, useDownloadsOptional } from "./DownloadProvider";

function Ring({ ratio }: { ratio: number }) {
  const r = 7;
  const c = 2 * Math.PI * r;
  const offset = c * (1 - Math.min(1, Math.max(0, ratio)));
  return (
    <svg width="18" height="18" viewBox="0 0 18 18" aria-hidden className="shrink-0">
      <circle cx="9" cy="9" r={r} fill="none" stroke="currentColor" strokeOpacity="0.25" strokeWidth="2" />
      <circle cx="9" cy="9" r={r} fill="none" stroke="currentColor" strokeWidth="2"
        strokeDasharray={c} strokeDashoffset={offset} strokeLinecap="round"
        transform="rotate(-90 9 9)" />
    </svg>
  );
}

/** Compact episode-cell / more-panel download control. No-ops outside DownloadProvider. */
export function EpisodeDownloadButton({
  videoId, title, coverUrl, ep, className = "",
}: {
  videoId: number;
  title: string;
  coverUrl?: string | null;
  ep: number;
  className?: string;
}) {
  const downloads = useDownloadsOptional();
  const jobs = useDownloadJobs();
  if (!downloads) return null;
  void jobs;
  const { done, job } = downloads.episodeState(videoId, ep);
  const active = job && (job.status === "queued" || job.status === "fetching" || job.status === "remuxing");
  const ratio = job && job.totalParts > 0 ? job.doneParts / job.totalParts : job?.status === "remuxing" ? 0.95 : 0.15;
  const label = done ? tr("已下载") : active ? downloadProgressLabel(job) : tr("下载本集");

  return (
    <Button
      aria-label={label}
      title={label}
      className={`ios-icon-button ${className}`}
      onClick={(event) => {
        event.stopPropagation();
        if (done || active) return;
        void downloads.enqueue({ videoId, title, coverUrl, episodes: [ep] });
      }}
    >
      {done ? <ICheck size={15} /> : active ? <Ring ratio={ratio} /> : <IDownload size={15} />}
    </Button>
  );
}

export function DownloadAllButton({
  videoId, title, coverUrl, episodes, className = "",
}: {
  videoId: number;
  title: string;
  coverUrl?: string | null;
  episodes: number[];
  className?: string;
}) {
  const downloads = useDownloadsOptional();
  if (!downloads || !episodes.length) return null;
  return (
    <Button
      className={`ios-filter-pill !min-h-8 px-3 text-[12px] text-on/90 pressable ${className}`}
      onClick={() => {
        const ok = window.confirm(tr("下载全部共 {0} 集？", episodes.length));
        if (!ok) return;
        void downloads.enqueue({ videoId, title, coverUrl, episodes });
      }}
    >
      {tr("下载全部")}
    </Button>
  );
}
