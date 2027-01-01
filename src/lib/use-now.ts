import { useEffect, useState } from "react";

/**
 * 定时返回当前时间戳，用于倒计时 / 冷却徽标 / 相对时间刷新。
 * 仅页面可见时按 `intervalMs` 走秒；切回可见立即刷新一次。
 */
export function useNow(intervalMs = 15_000): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const tick = () => {
      if (document.visibilityState !== "visible") return;
      setNow(Date.now());
    };
    const timer = window.setInterval(tick, intervalMs);
    const onChange = () => {
      if (document.visibilityState === "visible") setNow(Date.now());
    };
    document.addEventListener("visibilitychange", onChange);
    window.addEventListener("focus", onChange);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", onChange);
      window.removeEventListener("focus", onChange);
    };
  }, [intervalMs]);
  return now;
}
