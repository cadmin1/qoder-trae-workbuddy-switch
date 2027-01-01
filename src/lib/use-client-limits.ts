import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { clientLimits } from "@/lib/api";
import { accountLimits, DEFAULT_LIMIT_DAYS } from "@/lib/client-limits";
import type { ClientLimitsResponse, Region } from "@/lib/types";
import { useGatewayStore } from "@/stores/gateway";

const WINDOW_DAYS = { "7": DEFAULT_LIMIT_DAYS, "30": 30, all: 0 } as const;
export type WindowKey = keyof typeof WINDOW_DAYS;

/** 账号卡片、表格和页尾台账共用一次读取。 */
export function useClientLimits(region: Region) {
  const [windowKey, setWindowKey] = useState<WindowKey>("7");
  const [snapshot, setSnapshot] = useState<{ windowKey: WindowKey; data: ClientLimitsResponse }>();
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const requestSeq = useRef(0);
  const loadProbePassive = useGatewayStore((s) => s.loadProbePassive);
  const data = snapshot?.data.region === region && snapshot.windowKey === windowKey
    ? snapshot.data : undefined;
  const { byUid, nextReset } = useMemo(() => accountLimits(data), [data]);

  const run = useCallback(async (background: boolean) => {
    const seq = ++requestSeq.current;
    if (!background) {
      setLoading(true);
      setError(null);
    }
    try {
      const next = await clientLimits(region, WINDOW_DAYS[windowKey]);
      if (seq !== requestSeq.current) return;
      setSnapshot({ windowKey, data: next });
      setError(null);
      void loadProbePassive(region, next);
    } catch (cause) {
      if (seq !== requestSeq.current) return;
      // 后台静默刷新失败时保留已有快照，不把已显示的数据抹成空白。
      if (!background) setSnapshot(undefined);
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      // loading 只由前台请求驱动；后台静默请求从不碰 loading，也不应把前台 loading 卡住。
      if (!background) setLoading(false);
    }
  }, [region, windowKey, loadProbePassive]);

  const load = useCallback(() => run(false), [run]);
  const refresh = useCallback(() => run(true), [run]);

  useEffect(() => {
    void load();
    return () => { requestSeq.current += 1; };
  }, [load]);

  // 实时性优化：可见期间每 30s 静默对齐一次，切回窗口立即刷新（新出现的限流/状态变化不再等重置时刻）。
  useEffect(() => {
    const tick = () => {
      if (document.visibilityState !== "visible") return;
      void refresh();
    };
    const timer = window.setInterval(tick, 30_000);
    const onActive = () => { if (document.visibilityState === "visible") tick(); };
    document.addEventListener("visibilitychange", onActive);
    window.addEventListener("focus", onActive);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", onActive);
      window.removeEventListener("focus", onActive);
    };
  }, [refresh]);

  // 仅在最近的重置时刻重读本地日志，状态仍由后端判定。
  useEffect(() => {
    if (nextReset === undefined || loading) return;
    const delay = Math.min(2_147_483_647, Math.max(1000, nextReset - Date.now() + 100));
    const timer = window.setTimeout(() => void load(), delay);
    return () => window.clearTimeout(timer);
  }, [nextReset, loading, load]);

  return { windowKey, setWindowKey, data, loading, error, load, refresh, byUid };
}
