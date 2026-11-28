import { LOCAL } from "../../shared/api/api";

/** Local VOD URL for a completed episode (`/vod?k=`). */
export function localVodUrl(vodKey: string): string {
  return `${LOCAL}/vod?k=${encodeURIComponent(vodKey)}`;
}

export function episodeStatusKey(sourceId: string, videoId: number, ep: number): string {
  return `${sourceId}:${videoId}:${ep}`;
}
