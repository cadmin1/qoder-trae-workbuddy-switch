import { ExternalLink, GitBranch, Star } from "lucide-react";

import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { GITHUB_REPOSITORY_URL, UPSTREAM_REPOSITORY_URL, openReleaseUrl } from "@/lib/update";

/**
 * 「关于本程序」弹层 —— 二次修改版的署名与项目主页。
 *
 * 原版的打赏入口（微信 / 支付宝收款码、爱发电主页、第三次启动自动弹打赏引导）已随
 * 二次修改版一并移除：本程序不再包含原作者的任何收款渠道。这里只保留非金钱的
 * 「项目主页 / Star / 原版署名」，避免把二次修改版的仓库与原作者收款码混在一起。
 *
 * 受控形态与原先的打赏弹层一致：`open` / `onOpenChange` 由调用方驱动
 *（顶栏 ⚙ 设置抽屉里的入口 / 侧栏底部入口），本组件不自带触发按钮。
 */
export function AboutDialog({
  open,
  onOpenChange,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const t = useT();

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-xl">
        <DialogHeader>
          <DialogTitle>{t("wbSettings.about.title")}</DialogTitle>
          <DialogDescription>{t("wbSettings.about.desc")}</DialogDescription>
        </DialogHeader>

        <div className="space-y-3 rounded-lg border border-border bg-muted/30 px-3.5 py-3 text-[12.5px] leading-relaxed text-muted-foreground">
          <p className="flex items-start gap-2">
            <GitBranch className="mt-0.5 size-3.5 shrink-0 text-primary" aria-hidden="true" />
            <span>{t("wbSettings.about.forkNote")}</span>
          </p>
          <div className="flex flex-wrap gap-2">
            <button
              type="button"
              onClick={() => void openReleaseUrl(GITHUB_REPOSITORY_URL)}
              className="flex items-center gap-1.5 rounded-md border border-border bg-background/60 px-2.5 py-1 text-[11.5px] font-medium text-muted-foreground transition-colors hover:border-primary-40 hover:text-foreground"
            >
              <ExternalLink className="size-3 shrink-0" aria-hidden="true" />
              {t("wbSettings.about.repoCta")}
            </button>
            <button
              type="button"
              onClick={() => void openReleaseUrl(UPSTREAM_REPOSITORY_URL)}
              className="flex items-center gap-1.5 rounded-md border border-border bg-background/60 px-2.5 py-1 text-[11.5px] font-medium text-muted-foreground transition-colors hover:border-primary-40 hover:text-foreground"
            >
              <ExternalLink className="size-3 shrink-0" aria-hidden="true" />
              {t("wbSettings.about.upstreamCta")}
            </button>
          </div>
        </div>

        <button
          type="button"
          onClick={() => void openReleaseUrl(GITHUB_REPOSITORY_URL)}
          className="flex flex-wrap items-center justify-center gap-x-2 gap-y-1 rounded-lg border border-border bg-muted/30 px-3 py-2 text-[12.5px] leading-relaxed text-muted-foreground transition-colors hover:border-primary-40 hover:text-foreground"
        >
          <Star className="size-3.5 shrink-0 text-amber-500" aria-hidden="true" />
          <span>{t("wbSettings.about.starLead")}</span>
          <span className="shrink-0 font-medium text-primary">
            {t("wbSettings.about.starCta")}
          </span>
        </button>

        <DialogFooter className="sm:justify-between">
          <Button
            type="button"
            variant="ghost"
            size="sm"
            onClick={() => void openReleaseUrl(GITHUB_REPOSITORY_URL)}
          >
            <ExternalLink className="size-4" aria-hidden="true" />
            {t("wbSettings.about.repoHome")}
          </Button>
          <DialogClose asChild>
            <Button type="button" variant="outline" size="sm">
              {t("wbSettings.common.close")}
            </Button>
          </DialogClose>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
