import { useEffect, useRef, useState } from "react";
import Hls from "hls.js";
import { Button } from "../../shared/ui/ios/controls";
import { IBack } from "../../shared/ui/icons";
import { tr } from "../../shared/i18n";
import { platform } from "../../shared/api/api";
import { useStore } from "../../shared/model/store";
import { connectNativeMedia } from "../playback/mediaTransport";
import { localVodRoute, localVodUrl } from "./downloadPaths";
import { useDownloadsOptional } from "./DownloadProvider";

const RATES = [0.5, 0.75, 1, 1.25, 1.5, 2];
const RATE_KEY = "hghubx_local_play_rate";

function readSavedRate(): number {
  try {
    const raw = localStorage.getItem(RATE_KEY);
    const n = raw == null ? 1 : Number(raw);
    return RATES.includes(n) ? n : 1;
  } catch {
    return 1;
  }
}

/** Lightweight offline player for completed downloads (scoped `/vod`). */
export default function LocalPlayerPage({
  title,
  ep,
  vodKey,
  videoId,
  onBack,
}: {
  title: string;
  ep: number;
  vodKey: string;
  videoId: number;
  onBack: () => void;
}) {
  const ref = useRef<HTMLVideoElement>(null);
  const downloads = useDownloadsOptional();
  const { toast, addHistory, history } = useStore();
  const toastRef = useRef(toast);
  toastRef.current = toast;
  const addHistoryRef = useRef(addHistory);
  addHistoryRef.current = addHistory;
  const route = localVodRoute(vodKey);
  const src = localVodUrl(vodKey);
  const record = downloads?.episodes.find(
    (item) => item.vodKey === vodKey || (item.videoId === videoId && item.ep === ep),
  );
  const hasRecord = Boolean(record);
  const isHls = Boolean(record?.fileName?.toLowerCase().endsWith(".m3u8"));
  const [rate, setRate] = useState(readSavedRate);
  const resumeAt = history.find((row) => row.id === videoId && row.ep === ep)?.t ?? 0;

  useEffect(() => {
    const video = ref.current;
    if (!video) return;
    let hls: Hls | null = null;
    let stopNative: (() => void) | null = null;
    let cancelled = false;
    let resumed = false;

    const applyRate = () => {
      if (ref.current) ref.current.playbackRate = rate;
    };

    const tryResume = () => {
      const videoEl = ref.current;
      if (!videoEl || resumed || resumeAt < 3) return;
      const dur = videoEl.duration;
      if (!Number.isFinite(dur) || dur <= 0) return;
      if (resumeAt >= dur - 3) return;
      resumed = true;
      try {
        videoEl.currentTime = resumeAt;
      } catch {
        /* ignore seek failures on freshly attached media */
      }
    };

    const playNative = () => {
      // iOS AVFoundation cannot read `hg://`; connectNativeMedia swaps in the capability loopback origin there.
      stopNative = connectNativeMedia(video, { engine: "native", url: src, route }, {
        isCurrent: () => !cancelled,
        onReady: () => {
          applyRate();
          tryResume();
          void video.play().catch(() => {});
        },
        onError: (message) => toastRef.current(message, "info"),
      });
    };

    const start = async () => {
      // Indexed file type decides; only probe the playlist magic (a 16-byte range) when the
      // record is not loaded yet.
      let useHls = isHls;
      if (!useHls && !hasRecord) {
        try {
          const head = await fetch(src, { method: "GET", headers: { Range: "bytes=0-15" } });
          const text = await head.text();
          useHls = text.trimStart().startsWith("#EXTM3U");
        } catch {
          useHls = false;
        }
      }
      if (cancelled) return;
      if (useHls && platform !== "ios" && Hls.isSupported()) {
        hls = new Hls({ enableWorker: true, autoStartLoad: true });
        hls.loadSource(src);
        hls.attachMedia(video);
        hls.on(Hls.Events.MANIFEST_PARSED, () => {
          applyRate();
          tryResume();
          void video.play().catch(() => {});
        });
      } else {
        playNative();
      }
    };

    let lastSaved = 0;
    const onTime = () => {
      const videoEl = ref.current;
      if (!videoEl || videoId <= 0) return;
      const t = videoEl.currentTime;
      const dur = videoEl.duration;
      if (!Number.isFinite(t) || t < 3) return;
      const now = Date.now();
      if (now - lastSaved < 5000) return;
      lastSaved = now;
      addHistoryRef.current(
        videoId,
        ep,
        t,
        Number.isFinite(dur) && dur > 0 ? dur : undefined,
      );
    };

    void start();
    video.addEventListener("timeupdate", onTime);
    video.addEventListener("loadedmetadata", tryResume);
    return () => {
      cancelled = true;
      video.removeEventListener("timeupdate", onTime);
      video.removeEventListener("loadedmetadata", tryResume);
      hls?.destroy();
      stopNative?.();
      video.removeAttribute("src");
      video.load();
    };
  }, [src, route, isHls, hasRecord, resumeAt, videoId, ep, rate]);

  useEffect(() => {
    if (ref.current) ref.current.playbackRate = rate;
    try { localStorage.setItem(RATE_KEY, String(rate)); } catch { /* ignore */ }
  }, [rate]);

  return (
    <div className="ios-page absolute inset-0 bg-black flex flex-col">
      <div className="shrink-0 flex items-center gap-2 px-3 pt-[max(12px,env(safe-area-inset-top))] pb-2 bg-gradient-to-b from-black/70 to-transparent absolute inset-x-0 top-0 z-10">
        <Button onClick={onBack} aria-label={tr("返回")} className="ios-icon-button text-white">
          <IBack size={18} />
        </Button>
        <div className="min-w-0 flex-1">
          <div className="text-[14px] font-semibold text-white truncate">{title}</div>
          <div className="text-[12px] text-white/70">{tr("第 {0} 集 · 本地", ep)}</div>
        </div>
        <label className="shrink-0 text-[12px] text-white/80 flex items-center gap-1">
          <span className="sr-only">{tr("播放速度")}</span>
          <select
            aria-label={tr("播放速度")}
            className="bg-white/15 text-white rounded px-1.5 py-1 text-[12px]"
            value={rate}
            onChange={(e) => setRate(Number(e.target.value))}
          >
            {RATES.map((v) => (
              <option key={v} value={v} className="text-black">
                {v === 1 ? tr("正常") : `${v}x`}
              </option>
            ))}
          </select>
        </label>
      </div>
      <div className="flex-1 grid place-items-center">
        <video
          ref={ref}
          className="w-full h-full max-h-full object-contain bg-black"
          controls
          playsInline
        />
      </div>
    </div>
  );
}
