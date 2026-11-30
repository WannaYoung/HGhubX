import { useEffect, useRef } from "react";
import Hls from "hls.js";
import { Button } from "../../shared/ui/ios/controls";
import { IBack } from "../../shared/ui/icons";
import { tr } from "../../shared/i18n";
import { platform } from "../../shared/api/api";
import { useStore } from "../../shared/model/store";
import { connectNativeMedia } from "../playback/mediaTransport";
import { localVodRoute, localVodUrl } from "./downloadPaths";
import { useDownloadsOptional } from "./DownloadProvider";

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
  const { toast } = useStore();
  const toastRef = useRef(toast);
  toastRef.current = toast;
  const route = localVodRoute(vodKey);
  const src = localVodUrl(vodKey);
  const record = downloads?.episodes.find(
    (item) => item.vodKey === vodKey || (item.videoId === videoId && item.ep === ep),
  );
  const hasRecord = Boolean(record);
  const isHls = Boolean(record?.fileName?.toLowerCase().endsWith(".m3u8"));

  useEffect(() => {
    const video = ref.current;
    if (!video) return;
    let hls: Hls | null = null;
    let stopNative: (() => void) | null = null;
    let cancelled = false;

    const playNative = () => {
      // iOS AVFoundation cannot read `hg://`; connectNativeMedia swaps in the capability loopback origin there.
      stopNative = connectNativeMedia(video, { engine: "native", url: src, route }, {
        isCurrent: () => !cancelled,
        onReady: () => { void video.play().catch(() => {}); },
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
          void video.play().catch(() => {});
        });
      } else {
        playNative();
      }
    };

    void start();
    return () => {
      cancelled = true;
      hls?.destroy();
      stopNative?.();
      video.removeAttribute("src");
      video.load();
    };
  }, [src, route, isHls, hasRecord]);

  return (
    <div className="ios-page absolute inset-0 bg-black flex flex-col">
      <div className="shrink-0 flex items-center gap-2 px-3 pt-[max(12px,env(safe-area-inset-top))] pb-2 bg-gradient-to-b from-black/70 to-transparent absolute inset-x-0 top-0 z-10">
        <Button onClick={onBack} aria-label={tr("返回")} className="ios-icon-button text-white">
          <IBack size={18} />
        </Button>
        <div className="min-w-0">
          <div className="text-[14px] font-semibold text-white truncate">{title}</div>
          <div className="text-[12px] text-white/70">{tr("第 {0} 集 · 本地", ep)}</div>
        </div>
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
