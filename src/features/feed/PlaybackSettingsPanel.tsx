import { Button, SegmentedControl, Surface } from "../../shared/ui/ios/controls";
import { Toggle } from "../../shared/ui/ui";
import { IBoltF, IClock, IClose, IDownload, IExpand } from "../../shared/ui/icons";
import { tr } from "../../shared/i18n";
import { downloadProgressLabel, useDownloadStatusVersion, useDownloadsOptional } from "../downloads/DownloadProvider";

const RATES = [0.5, 0.75, 1, 1.25, 1.5, 2];

export function PlaybackSettingsPanel({ rate, onRate, preferHevc, onPreferHevc, portraitFit, onPortraitFit, onClose, videoId, ep, title, coverUrl, description, tags, score, author, episodeCount, finished }: {
  rate: number;
  onRate: (rate: number) => void;
  preferHevc: boolean;
  onPreferHevc: (on: boolean) => void;
  portraitFit: "contain" | "cover";
  onPortraitFit: (fit: "contain" | "cover") => void;
  onClose: () => void;
  videoId?: number;
  ep?: number;
  title?: string;
  coverUrl?: string | null;
  description?: string | null;
  tags?: string[];
  score?: number | null;
  author?: string | null;
  episodeCount?: number | null;
  finished?: boolean | null;
}) {
  const downloads = useDownloadsOptional();
  const statusVersion = useDownloadStatusVersion();
  void statusVersion;
  const state = videoId != null && ep != null ? downloads?.episodeState(videoId, ep) : null;
  const done = Boolean(state?.done);
  const active = Boolean(state?.job && (state.job.status === "queued" || state.job.status === "fetching" || state.job.status === "remuxing"));
  const downloadLabel = done
    ? tr("已下载")
    : active
      ? downloadProgressLabel(state?.job)
      : tr("下载本集");

  return <div className="playback-settings-sheet">
    <header className="playback-settings-header">
      <div><h2>{tr("播放设置")}</h2><p>{tr("不影响当前播放进度")}</p></div>
      <Button aria-label={tr("关闭播放设置")} className="ios-icon-button" onClick={onClose}><IClose size={18} /></Button>
    </header>
    <div className="playback-settings-list">
      <Surface className="ios-setting-group playback-settings-group">
        {downloads && videoId != null && ep != null && (
          <div className="ios-settings-row playback-setting-row">
            <span className="ios-setting-icon"><IDownload size={16} /></span>
            <div className="flex-1 min-w-0">
              <div className="text-[14px] text-on">{tr("下载本集")}</div>
              <div className="text-[12px] text-mut">{downloadLabel}</div>
            </div>
            <Button
              disabled={done || active}
              className="ios-filter-pill !min-h-8 px-3 text-[12px]"
              onClick={() => {
                void downloads.enqueue({
                  videoId,
                  title: title || tr("未命名"),
                  coverUrl,
                  episodes: [ep],
                  description,
                  tags,
                  score,
                  author,
                  episodeCount,
                  finished,
                });
              }}
            >
              {done ? tr("已完成") : active ? tr("进行中") : tr("下载")}
            </Button>
          </div>
        )}
        <div className="ios-settings-row playback-setting-row">
          <span className="ios-setting-icon"><IBoltF size={16} /></span>
          <div className="flex-1 min-w-0">
            <div className="text-[14px] text-on">{tr("优先高清")}</div>
            <div className="text-[12px] text-mut">{tr("开启后默认高清，关闭后默认标清")}</div>
          </div>
          <Toggle desktop on={preferHevc} onChange={onPreferHevc} label={tr("优先高清")} />
        </div>
        <div className="ios-settings-row playback-setting-row">
          <span className="ios-setting-icon"><IExpand size={16} /></span>
          <div className="flex-1 min-w-0">
            <div className="text-[14px] text-on">{tr("画面尺寸")}</div>
            <div className="text-[12px] text-mut">{tr("竖屏视频的填充方式")}</div>
          </div>
          <SegmentedControl className="playback-setting-size" aria-label={tr("画面尺寸")} activeIndex={portraitFit === "contain" ? 0 : 1}>
            <Button aria-pressed={portraitFit === "contain"} onClick={() => onPortraitFit("contain")}>{tr("适应")}</Button>
            <Button aria-pressed={portraitFit === "cover"} onClick={() => onPortraitFit("cover")}>{tr("铺满")}</Button>
          </SegmentedControl>
        </div>
        <div className="ios-settings-row playback-setting-row playback-setting-rate-row">
          <span className="ios-setting-icon"><IClock size={16} /></span>
          <div className="flex-1 min-w-0">
            <div className="text-[14px] text-on">{tr("倍速")}</div>
            <div className="text-[12px] text-mut">{tr("立即应用到当前视频")}</div>
          </div>
          <SegmentedControl className="playback-setting-rates" aria-label={tr("播放倍速")} activeIndex={RATES.indexOf(rate)}>
            {RATES.map(value => <Button key={value} aria-pressed={rate === value} aria-label={tr("倍速 {0} 倍", value)} onClick={() => onRate(value)}>{value}×</Button>)}
          </SegmentedControl>
        </div>
      </Surface>
    </div>
  </div>;
}
