#!/usr/bin/env node
/**
 * 官方客户端抓包会话（Windows 一键版）：把「临时改 ~/.workbuddy/failover.json 关闭地址钉选 →
 * 起 MITM 代理 → 设系统代理 → 等你用官方客户端发消息 → 退出时全部还原」串成一条命令。
 *
 * 背景（2027-01-02 抓包结论）：
 *   - 官方 `/v2/chat/completions` 由 CLI（agent-cli）发出，默认开启 `chatPreselect` 地址钉选，
 *     请求会 `proxy=false` 直连钉死的 IP —— 不关它抓不到对话流；
 *   - 关掉后对话流走系统代理，经 `proxy.mjs`（已支持 gzip 请求体解压）落盘为 captures.jsonl；
 *   - 客户端重启后才能重新读取系统根证书与代理，若设置后没生效，请重启 WorkBuddy。
 *
 * 用法：
 *   node scripts/request-diff-proxy/capture-session.mjs
 *   node scripts/request-diff-proxy/capture-session.mjs --minutes 15 --port 8898
 *   node scripts/request-diff-proxy/capture-session.mjs --trust-ca     # 首次在新机器上自动信任本地 CA
 *   node scripts/request-diff-proxy/capture-session.mjs --no-proxy     # 自己用 --proxy-server 启动客户端时用
 *
 * 退出（Ctrl+C）时自动：还原 failover.json、还原系统代理、结束代理进程。
 */
import fs from "node:fs";
import path from "node:path";
import os from "node:os";
import { spawn, spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, "..", "..");

function parseArgs(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (!arg.startsWith("--")) continue;
    const key = arg.slice(2);
    const next = argv[i + 1];
    if (next && !next.startsWith("--")) {
      out[key] = next;
      i += 1;
    } else {
      out[key] = "true";
    }
  }
  return out;
}

const args = parseArgs(process.argv.slice(2));
const PORT = Number(args.port || 8898);
const MINUTES = Number(args.minutes || 10);
const TRUST_CA = args["trust-ca"] === "true";
const NO_PROXY = args["no-proxy"] === "true";
const OUT_DIR = path.resolve(args.out || path.join(REPO_ROOT, ".proxy-captures", "wb-official"));
const CERTS_DIR = path.join(__dirname, "certs");
const CA_CRT = path.join(CERTS_DIR, "ca.crt");
const PROXY_SCRIPT = path.join(__dirname, "proxy.mjs");
const HOME = os.homedir();
const WORKBUDDY_DIR = process.env.WORKBUDDY_CONFIG_DIR || path.join(HOME, ".workbuddy");
const FAILOVER_FILE = path.join(WORKBUDDY_DIR, "failover.json");
const REG_KEY = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings";

let proxyChild = null;
let failoverTimer = null;
let failoverOriginal = null; // Buffer | null（原文件不存在时为 null）
let registryBackup = null;
const cleanupFns = [];
let cleanedUp = false;

function log(msg) {
  console.log(`[capture-session] ${msg}`);
}

// ---------------------------------------------------------------------------
// openssl 定位（proxy.mjs 首次生成证书需要）
// ---------------------------------------------------------------------------
function locateOpenssl() {
  if (process.env.OPENSSL_BIN && fs.existsSync(process.env.OPENSSL_BIN)) return process.env.OPENSSL_BIN;
  const probe = spawnSync("openssl", ["version"], { stdio: "ignore", shell: false });
  if (probe.status === 0) return "openssl";
  const candidates = [];
  const localAppData = process.env.LOCALAPPDATA || path.join(HOME, "AppData", "Local");
  const wbPrograms = path.join(localAppData, "Programs", "WorkBuddy", "versions");
  if (fs.existsSync(wbPrograms)) {
    for (const ver of fs.readdirSync(wbPrograms)) {
      candidates.push(path.join(wbPrograms, ver, "resources", "vendor", "PortableGit", "usr", "bin", "openssl.exe"));
    }
  }
  candidates.push(
    "C:\\Program Files\\Git\\usr\\bin\\openssl.exe",
    "C:\\Program Files\\Git\\mingw64\\bin\\openssl.exe",
  );
  return candidates.find((file) => fs.existsSync(file)) || null;
}

// ---------------------------------------------------------------------------
// failover.json：临时关闭 chatPreselect（钉选），退出还原
// ---------------------------------------------------------------------------
function readFailover() {
  try {
    return JSON.parse(fs.readFileSync(FAILOVER_FILE, "utf8"));
  } catch {
    return null;
  }
}

function writeChatPreselectFalse() {
  const data = readFailover();
  if (!data || !data.capabilities) return false;
  if (data.capabilities.chatPreselect === false) return true;
  try {
    fs.chmodSync(FAILOVER_FILE, 0o666);
  } catch {
    /* Windows 下 chmod 有限；只读文件写失败会在下面提示 */
  }
  try {
    data.capabilities.chatPreselect = false;
    fs.writeFileSync(FAILOVER_FILE, JSON.stringify(data, null, 2), "utf8");
    log("已临时关闭 failover.json 的 capabilities.chatPreselect（退出时还原）");
    return true;
  } catch (error) {
    log(`写 failover.json 失败（可能被只读锁住）：${error.message}`);
    return false;
  }
}

function startFailoverWatcher() {
  if (!fs.existsSync(FAILOVER_FILE)) {
    log(`未找到 ${FAILOVER_FILE}（该客户端版本可能不用 failover.json，继续）`);
    return;
  }
  try {
    failoverOriginal = fs.readFileSync(FAILOVER_FILE);
  } catch {
    failoverOriginal = null;
  }
  writeChatPreselectFalse();
  failoverTimer = setInterval(() => {
    const data = readFailover();
    if (data && data.capabilities && data.capabilities.chatPreselect !== false) {
      writeChatPreselectFalse();
    }
  }, 300);
  cleanupFns.push(() => {
    if (failoverTimer) clearInterval(failoverTimer);
    try {
      fs.chmodSync(FAILOVER_FILE, 0o666);
    } catch {
      /* ignore */
    }
    if (failoverOriginal) {
      fs.writeFileSync(FAILOVER_FILE, failoverOriginal);
      log("已还原 failover.json");
    }
  });
}

// ---------------------------------------------------------------------------
// Windows 系统代理（reg query / reg add + WinINet 通知）
// ---------------------------------------------------------------------------
function queryRegistryValue(name) {
  const res = spawnSync("reg", ["query", REG_KEY, "/v", name], { encoding: "utf8" });
  if (res.status !== 0) return undefined;
  const line = res.stdout.split(/\r?\n/).find((row) => row.trim().startsWith(name));
  if (!line) return undefined;
  const parts = line.trim().split(/\s{2,}/);
  return parts[parts.length - 1];
}

function setRegistryValue(name, type, value) {
  spawnSync("reg", ["add", REG_KEY, "/v", name, "/t", type, "/d", String(value), "/f"], { stdio: "ignore" });
}

function deleteRegistryValue(name) {
  spawnSync("reg", ["delete", REG_KEY, "/v", name, "/f"], { stdio: "ignore" });
}

function notifyWinInet() {
  const ps1 = path.join(os.tmpdir(), `bs-proxy-notify-${process.pid}.ps1`);
  const script = [
    "$ErrorActionPreference = 'SilentlyContinue'",
    "Add-Type -TypeDefinition @'",
    "using System;",
    "using System.Runtime.InteropServices;",
    "public class WinInetProxyNotify {",
    '  [DllImport("wininet.dll", SetLastError = true)]',
    "  public static extern bool InternetSetOption(IntPtr hInternet, int dwOption, IntPtr lpBuffer, int dwBufferLength);",
    "}",
    "'@",
    "[WinInetProxyNotify]::InternetSetOption([IntPtr]::Zero, 39, [IntPtr]::Zero, 0) | Out-Null",
    "[WinInetProxyNotify]::InternetSetOption([IntPtr]::Zero, 37, [IntPtr]::Zero, 0) | Out-Null",
    "",
  ].join("\r\n");
  try {
    fs.writeFileSync(ps1, script, "ascii");
    spawnSync("powershell", ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", ps1], { stdio: "ignore" });
  } catch {
    /* 通知失败不致命：重启客户端也能读到新代理 */
  } finally {
    try {
      fs.unlinkSync(ps1);
    } catch {
      /* ignore */
    }
  }
}

function enableSystemProxy() {
  if (NO_PROXY) {
    log("--no-proxy：跳过系统代理设置（请自行用 --proxy-server=http://127.0.0.1:" + PORT + " 启动客户端）");
    return;
  }
  if (process.platform !== "win32") {
    log("非 Windows：请手动把系统代理指向 127.0.0.1:" + PORT);
    return;
  }
  registryBackup = {
    enable: queryRegistryValue("ProxyEnable"),
    server: queryRegistryValue("ProxyServer"),
    override: queryRegistryValue("ProxyOverride"),
  };
  setRegistryValue("ProxyEnable", "REG_DWORD", "1");
  setRegistryValue("ProxyServer", "REG_SZ", `127.0.0.1:${PORT}`);
  setRegistryValue("ProxyOverride", "REG_SZ", "<local>");
  notifyWinInet();
  log(`系统代理已指向 127.0.0.1:${PORT}`);
  cleanupFns.push(() => {
    if (!registryBackup) return;
    if (registryBackup.enable === undefined) {
      setRegistryValue("ProxyEnable", "REG_DWORD", "0");
    } else {
      setRegistryValue("ProxyEnable", "REG_DWORD", String(parseInt(String(registryBackup.enable), 16) || 0));
    }
    if (registryBackup.server !== undefined) setRegistryValue("ProxyServer", "REG_SZ", registryBackup.server);
    if (registryBackup.override !== undefined) {
      setRegistryValue("ProxyOverride", "REG_SZ", registryBackup.override);
    } else {
      deleteRegistryValue("ProxyOverride");
    }
    notifyWinInet();
    log("已还原系统代理设置");
  });
}

// ---------------------------------------------------------------------------
// CA 信任检查 / 可选自动安装
// ---------------------------------------------------------------------------
function stripPem(pem) {
  return pem
    .replace(/-----[^-]+-----/g, "")
    .split(/\s+/)
    .join("");
}

function ensureCaTrusted() {
  if (!fs.existsSync(CA_CRT)) {
    log("尚未生成本地 CA（启动代理时会自动生成）；首次运行请带上 --trust-ca 或在生成后手动信任");
    return;
  }
  const caPem = fs.readFileSync(CA_CRT, "utf8");
  const bundleFile = path.join(WORKBUDDY_DIR, "system-ca-bundle.pem");
  let bundled = false;
  try {
    bundled = fs.existsSync(bundleFile) && stripPem(fs.readFileSync(bundleFile, "utf8")).includes(stripPem(caPem));
  } catch {
    bundled = false;
  }
  if (bundled) {
    log("客户端 CA 包已包含本地代理 CA ✓");
    return;
  }
  if (TRUST_CA && process.platform === "win32") {
    spawnSync("certutil", ["-user", "-addstore", "Root", CA_CRT], { stdio: "inherit" });
    log("已把本地代理 CA 加入当前用户根证书库；请重启 WorkBuddy 客户端后重试（客户端需重新生成 CA 包）");
    return;
  }
  log("提示：客户端 CA 包尚不含本地代理 CA（daemon 的 TLS 校验会失败——`unable to verify the first certificate`）。");
  log("      处理：在此机器上选中「信任证书 → 当前用户 → 受信任的根证书颁发机构」导入下面的文件：");
  log(`      ${CA_CRT}`);
  log("      或者加 --trust-ca 参数重跑（自动执行 certutil -user -addstore Root），然后重启 WorkBuddy 客户端。");
}

// ---------------------------------------------------------------------------
// 代理子进程
// ---------------------------------------------------------------------------
function startProxy(opensslBin) {
  fs.mkdirSync(OUT_DIR, { recursive: true });
  const env = { ...process.env };
  if (opensslBin) env.OPENSSL_BIN = opensslBin;
  const child = spawn(
    process.execPath,
    [PROXY_SCRIPT, "--port", String(PORT), "--source", "official", "--out", OUT_DIR, "--max-body", "6291456", "--max-response", "262144"],
    { cwd: __dirname, env, stdio: ["ignore", "inherit", "inherit"] },
  );
  proxyChild = child;
  child.on("exit", (code) => {
    if (!cleanedUp) log(`代理进程退出（code=${code ?? "?"}），将按剩余时间继续等待或按 Ctrl+C 结束`);
  });
  cleanupFns.push(() => {
    try {
      child.kill();
    } catch {
      /* ignore */
    }
  });
}

function countChatCaptures() {
  const file = path.join(OUT_DIR, "captures.jsonl");
  if (!fs.existsSync(file)) return { total: 0, withBody: 0 };
  let total = 0;
  let withBody = 0;
  for (const line of fs.readFileSync(file, "utf8").split(/\r?\n/)) {
    if (!line.trim()) continue;
    try {
      const row = JSON.parse(line);
      if (String(row.path || "").includes("/v2/chat/completions")) {
        total += 1;
        if (row.body && row.body.json) withBody += 1;
      }
    } catch {
      /* ignore */
    }
  }
  return { total, withBody };
}

function cleanup() {
  if (cleanedUp) return;
  cleanedUp = true;
  for (const fn of cleanupFns.reverse()) {
    try {
      fn();
    } catch (error) {
      log(`清理时出错（可忽略）：${error.message}`);
    }
  }
}

process.on("SIGINT", () => {
  log("收到 Ctrl+C，正在还原现场…");
  cleanup();
  process.exit(0);
});
process.on("SIGTERM", () => {
  cleanup();
  process.exit(0);
});
process.on("exit", cleanup);

// ---------------------------------------------------------------------------
// 主流程
// ---------------------------------------------------------------------------
(async () => {
  log(`输出目录：${OUT_DIR}`);
  startFailoverWatcher();
  enableSystemProxy();
  const opensslBin = locateOpenssl();
  startProxy(opensslBin);

  // 等代理就绪（首次运行会在此时生成 certs/ca.crt）
  await new Promise((resolve) => setTimeout(resolve, 1500));
  ensureCaTrusted();

  log("");
  log("代理已启动。请现在用官方 WorkBuddy 客户端发一条消息（建议新建对话发「ping」）。");
  log("如官方客户端没有立即走代理：完全退出并重新打开 WorkBuddy 客户端（系统代理与 CA 在启动时读取）。");
  log(`抓包期间会自动保持 failover.json 的 chatPreselect=false；${MINUTES} 分钟后自动结束，或按 Ctrl+C 提前结束。`);
  log("");

  let announced = false;
  const startedAt = Date.now();
  const deadline = startedAt + Math.max(1, MINUTES) * 60 * 1000;
  const timer = setInterval(() => {
    const { total, withBody } = countChatCaptures();
    if (!announced && total > 0) {
      announced = true;
      log(`已捕获官方对话流请求（/v2/chat/completions）：${total} 条（其中 ${withBody} 条带可解析请求体）`);
      log("抓到了！可以继续多发几条，也可以按 Ctrl+C 结束（会自动还原所有设置）。");
      log("结束后运行分析：");
      log(`  node scripts/request-diff-proxy/analyze.mjs --official "${path.join(OUT_DIR, "captures.jsonl")}"`);
    }
    if (Date.now() >= deadline) {
      clearInterval(timer);
      log(`已到设定时长（${MINUTES} 分钟），收尾…`);
      cleanup();
      process.exit(0);
    }
  }, 1000);
})();
