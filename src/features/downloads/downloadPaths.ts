import { LOCAL } from "../../shared/api/api";

/** Local VOD route for a completed episode (`/vod?k=`), relative to the platform media origin. */
export function localVodRoute(vodKey: string): string {
  return `/vod?k=${encodeURIComponent(vodKey)}`;
}

/** Local VOD URL for webview-side loaders (hls.js / fetch). iOS native playback uses the loopback origin instead. */
export function localVodUrl(vodKey: string): string {
  return `${LOCAL}${localVodRoute(vodKey)}`;
}

export function episodeStatusKey(sourceId: string, videoId: number, ep: number): string {
  return `${sourceId}:${videoId}:${ep}`;
}
