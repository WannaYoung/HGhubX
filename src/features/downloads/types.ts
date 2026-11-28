export type DownloadJobStatus = "queued" | "fetching" | "remuxing" | "done" | "error" | "canceled";

export type DownloadJob = {
  id: string;
  sourceId: string;
  videoId: number;
  ep: number;
  title: string;
  coverUrl?: string | null;
  preferHevc: boolean;
  status: DownloadJobStatus;
  doneParts: number;
  totalParts: number;
  bytes: number;
  error?: string | null;
};

export type DownloadEpisodeRecord = {
  sourceId: string;
  videoId: number;
  ep: number;
  title: string;
  folder: string;
  fileName: string;
  preferHevc: boolean;
  bytes: number;
  completedAt: number;
  vodKey: string;
};

export type DownloadSeriesRecord = {
  sourceId: string;
  videoId: number;
  title: string;
  folder: string;
  coverUrl?: string | null;
  hasPoster: boolean;
};

export type DownloadRootInfo = {
  path: string;
  custom: boolean;
  canPick: boolean;
  writable: boolean;
};

export type DownloadRootPreset = {
  id: string;
  label: string;
  path: string;
};

export type DownloadLibrary = {
  series: DownloadSeriesRecord[];
  episodes: DownloadEpisodeRecord[];
  jobs: DownloadJob[];
  root: DownloadRootInfo;
  presets: DownloadRootPreset[];
};
