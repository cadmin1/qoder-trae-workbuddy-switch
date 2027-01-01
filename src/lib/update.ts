export const GITHUB_OWNER = "cadmin1";
export const GITHUB_REPO = "qoder-trae-workbuddy-switch";
export const GITHUB_REPOSITORY_URL = `https://github.com/${GITHUB_OWNER}/${GITHUB_REPO}`;
export const GITHUB_RELEASE_URL = `${GITHUB_REPOSITORY_URL}/releases/latest`;
/** 原版（上游）仓库，仅用于二次修改版署名与来源说明。 */
export const UPSTREAM_REPOSITORY_URL = "https://github.com/NextAgentX/qoder-trae-workbuddy-switch";

/** 在桌面端通过 Tauri opener 打开，在 webui 端打开新标签页。 */
export async function openReleaseUrl(url = GITHUB_RELEASE_URL): Promise<void> {
  const isWebui = typeof window !== "undefined" && !("__TAURI_INTERNALS__" in window);
  if (isWebui) {
    window.open(url, "_blank", "noopener,noreferrer");
    return;
  }
  const { openUrl } = await import("@tauri-apps/plugin-opener");
  await openUrl(url);
}
