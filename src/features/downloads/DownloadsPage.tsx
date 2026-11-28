import { Button } from "../../shared/ui/ios/controls";
import { IBack } from "../../shared/ui/icons";
import { tr } from "../../shared/i18n";
import { DownloadsPanel } from "./DownloadsPanel";
import { useDownloads } from "./DownloadProvider";

export default function DownloadsPage({ onBack }: { onBack: () => void }) {
  const { activeCount } = useDownloads();
  return (
    <div className="ios-page absolute inset-0 bg-bg flex flex-col">
      <div className="ios-page-heading shrink-0 flex items-center gap-2">
        <Button onClick={onBack} aria-label={tr("返回")} className="ios-icon-button">
          <IBack size={18} />
        </Button>
        <h1 className="ios-page-title text-on">{tr("下载")}</h1>
        {activeCount > 0 && (
          <span className="ml-auto text-[12px] text-mut tabular-nums shrink-0">{tr("下载中 {0}", activeCount)}</span>
        )}
      </div>
      <div className="ios-page-body flex-1 scroll-y pt-2 pb-24">
        <DownloadsPanel />
      </div>
    </div>
  );
}
