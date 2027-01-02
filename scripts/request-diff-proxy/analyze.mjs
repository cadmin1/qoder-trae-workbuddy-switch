#!/usr/bin/env node
/**
 * 抓包差异分析：把「官方客户端」与「本工具网关」的 `/v2/chat/completions` 请求放到同一把
 * 尺子上逐项对比，输出可读报告（可同时写 Markdown 文件），供自行定位请求差异。
 *
 * 数据来源（二选一均可自动发现）：
 *   1. 官方客户端：`scripts/request-diff-proxy/capture-session.mjs`（或 proxy.mjs）抓到的
 *      `.proxy-captures/<dir>/captures.jsonl`（`body.json` 已是 gzip 解压后的 JSON）；
 *   2. 本工具网关：`~/.buddy-switch/net_dumps/当日/*.jsonl`（设置环境变量
 *      `BUDDY_SWITCH_NET_DUMP=1` 后启动应用即可开启；请求体为明文 JSON）。
 *
 * 用法：
 *   node scripts/request-diff-proxy/analyze.mjs
 *   node scripts/request-diff-proxy/analyze.mjs --official .proxy-captures/wb-official/captures.jsonl
 *   node scripts/request-diff-proxy/analyze.mjs --gateway ~/.buddy-switch/net_dumps/2027-01-02
 *   node scripts/request-diff-proxy/analyze.mjs --out report.md
 *   node scripts/request-diff-proxy/analyze.mjs --json
 *
 * 约定：只读本地抓包文件，不发任何网络请求；认证类头只比较「有无」不比较取值（抓包侧本来
 * 也只存指纹）。
 */
import fs from "node:fs";
import path from "node:path";
import os from "node:os";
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
const CHAT_PATH_SUFFIX = "/v2/chat/completions";

/** 只比较「有无」、不比较取值的动态头（每次请求都变 / 凭据类 / 传输层）。 */
const VOLATILE_HEADERS = new Set([
  "authorization",
  "cookie",
  "content-length",
  "host",
  "connection",
  "x-request-id",
  "x-conversation-id",
  "x-conversation-message-id",
  "x-conversation-request-id",
  "x-root-request-id",
  "x-trace-id",
  "x-b3-traceid",
  "x-b3-spanid",
  "x-b3-parentspanid",
  "traceparent",
  "b3",
  "baggage",
  "x-device-token",
  "x-user-id",
  "x-userinfo",
  "x-request-pin",
  "x-requested-at",
  "x-requested-at-ms",
]);

/** 传输层头：由 HTTP 客户端自动补齐，net_dump 的 headers 快照天然不含，不算缺失。 */
const TRANSPORT_ONLY_HEADERS = new Set(["connection", "content-length", "host"]);

/** 官方消息级扩展字段（agent 上下文本；网关转发的第三方客户端消息里不会出现）。 */
const OFFICIAL_MESSAGE_EXT_KEYS = new Set([
  "agent",
  "stepSeq",
  "model",
  "requestModelId",
  "requestModelName",
  "traceId",
  "messageId",
  "conversationRequestId",
  "contextStatusApplied",
  "rawUsage",
  "usage",
  "reasoning",
  "entryId",
  "argumentsDisplayText",
  "codebuddy.ai/toolMode",
  "startsNewUserRequest",
  "acpPromptSubmissionDigest",
  "skipRun",
  "isCompactInternal",
]);

function short(value, max = 160) {
  const text = typeof value === "string" ? value : JSON.stringify(value);
  if (text === undefined) return "undefined";
  return text.length > max ? `${text.slice(0, max)}…(${text.length})` : text;
}

function readJsonl(file) {
  const rows = [];
  const text = fs.readFileSync(file, "utf8");
  for (const line of text.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    try {
      rows.push(JSON.parse(trimmed));
    } catch {
      /* 跳过坏行 */
    }
  }
  return rows;
}

// ---------------------------------------------------------------------------
// 自动发现抓包文件
// ---------------------------------------------------------------------------

function findOfficialCapture(explicit) {
  if (explicit) return path.resolve(explicit);
  const roots = [path.join(process.cwd(), ".proxy-captures"), path.join(REPO_ROOT, ".proxy-captures")];
  const candidates = [];
  for (const root of roots) {
    if (!fs.existsSync(root)) continue;
    const direct = path.join(root, "captures.jsonl");
    if (fs.existsSync(direct)) candidates.push(direct);
    for (const entry of fs.readdirSync(root, { withFileTypes: true })) {
      if (!entry.isDirectory()) continue;
      const file = path.join(root, entry.name, "captures.jsonl");
      if (fs.existsSync(file)) candidates.push(file);
    }
  }
  candidates.sort((a, b) => fs.statSync(b).mtimeMs - fs.statSync(a).mtimeMs);
  return candidates[0] || null;
}

function gatewayHome() {
  return process.env.BUDDY_SWITCH_HOME || path.join(os.homedir(), ".buddy-switch");
}

function findGatewayDump(explicit) {
  if (explicit) {
    const resolved = path.resolve(explicit);
    if (fs.statSync(resolved).isFile()) return resolved;
    return newestGatewayFile(resolved);
  }
  const root = path.join(gatewayHome(), "net_dumps");
  if (!fs.existsSync(root)) return null;
  const dayDirs = fs
    .readdirSync(root, { withFileTypes: true })
    .filter((entry) => entry.isDirectory())
    .map((entry) => path.join(root, entry.name))
    .sort()
    .reverse();
  for (const dir of dayDirs) {
    const found = newestGatewayFile(dir);
    if (found) return found;
  }
  return null;
}

function newestGatewayFile(dir) {
  const files = fs
    .readdirSync(dir)
    .filter((name) => name.endsWith(".jsonl"))
    .map((name) => path.join(dir, name))
    .sort((a, b) => fs.statSync(b).mtimeMs - fs.statSync(a).mtimeMs);
  for (const file of files) {
    try {
      const rows = readJsonl(file);
      const req = rows.find((row) => row.event === "request");
      if (req && String(req.url || "").includes(CHAT_PATH_SUFFIX)) return file;
    } catch {
      /* 忽略不可读文件 */
    }
  }
  return null;
}

// ---------------------------------------------------------------------------
// 样本装载
// ---------------------------------------------------------------------------

function headersToMap(headers) {
  const map = new Map();
  for (const [key, value] of Object.entries(headers || {})) {
    map.set(key.toLowerCase(), Array.isArray(value) ? value.join(", ") : String(value));
  }
  return map;
}

function parseBodyObject(value) {
  if (value && typeof value === "object" && !Array.isArray(value) && !("preview" in value)) {
    return value;
  }
  if (value && typeof value === "object" && typeof value.preview === "string") {
    try {
      return JSON.parse(value.preview);
    } catch {
      return null;
    }
  }
  if (typeof value === "string") {
    try {
      return JSON.parse(value);
    } catch {
      return null;
    }
  }
  return null;
}

function loadOfficialSample(file) {
  const rows = readJsonl(file);
  const matches = rows.filter((row) => String(row.path || "").includes(CHAT_PATH_SUFFIX));
  if (!matches.length) return null;
  // 优先取最新的、请求体已解析（gzip 解压成功）的那条
  const withJson = matches.filter((row) => row.body && row.body.json);
  const row = withJson.length ? withJson[withJson.length - 1] : matches[matches.length - 1];
  return {
    kind: "official",
    file,
    ts: row.ts || "",
    method: row.method || "",
    host: row.host || "",
    path: row.path || "",
    status: row.status,
    headers: headersToMap(row.headers),
    body: row.body && row.body.json ? row.body.json : parseBodyObject(row.body && row.body.text),
    bodyBytes: row.body && row.body.bytes,
    bodyDecodedBytes: row.body && row.body.decodedBytes,
  };
}

function loadGatewaySample(file) {
  const rows = readJsonl(file);
  const meta = rows.find((row) => row.event === "meta") || {};
  const request = rows.find((row) => row.event === "request");
  const response = rows.find((row) => row.event === "response") || {};
  if (!request) return null;
  let url;
  try {
    url = new URL(request.url);
  } catch {
    return null;
  }
  return {
    kind: "gateway",
    file,
    ts: meta.ts ? new Date(meta.ts).toISOString() : "",
    method: request.method || "",
    host: url.host,
    path: url.pathname + (url.search || ""),
    status: response.status,
    headers: headersToMap(request.headers),
    body: parseBodyObject(request.body),
    bodyBytes: typeof request.body === "string" ? Buffer.byteLength(request.body) : undefined,
    source: meta.source || "",
  };
}

// ---------------------------------------------------------------------------
// 对比
// ---------------------------------------------------------------------------

function diffHeaders(official, gateway) {
  const onlyOfficial = [];
  const onlyGateway = [];
  const different = [];
  const same = [];
  const volatile = [];
  const keys = new Set([...official.keys(), ...gateway.keys()]);
  for (const key of [...keys].sort()) {
    const inOfficial = official.has(key);
    const inGateway = gateway.has(key);
    if (VOLATILE_HEADERS.has(key)) {
      volatile.push({ key, inOfficial, inGateway, transport: TRANSPORT_ONLY_HEADERS.has(key) });
      continue;
    }
    if (inOfficial && !inGateway) onlyOfficial.push([key, official.get(key)]);
    else if (!inOfficial && inGateway) onlyGateway.push([key, gateway.get(key)]);
    else if (official.get(key) !== gateway.get(key)) {
      different.push([key, official.get(key), gateway.get(key)]);
    } else same.push([key, official.get(key)]);
  }
  return { onlyOfficial, onlyGateway, different, same, volatile };
}

function diffBody(official, gateway) {
  const result = {
    officialAvailable: Boolean(official),
    gatewayAvailable: Boolean(gateway),
    officialOnlyKeys: [],
    gatewayOnlyKeys: [],
    scalarDiffs: [],
    messages: null,
    tools: null,
    officialMessageExtKeys: [],
    gatewayMessageExtKeys: [],
  };
  if (!official || !gateway) return result;
  const officialKeys = new Set(Object.keys(official));
  const gatewayKeys = new Set(Object.keys(gateway));
  for (const key of [...officialKeys].sort()) {
    if (!gatewayKeys.has(key)) result.officialOnlyKeys.push(key);
  }
  for (const key of [...gatewayKeys].sort()) {
    if (!officialKeys.has(key)) result.gatewayOnlyKeys.push(key);
  }
  const SKIP_SCALAR = new Set(["messages", "tools"]);
  for (const key of [...officialKeys].sort()) {
    if (SKIP_SCALAR.has(key) || !gatewayKeys.has(key)) continue;
    const a = official[key];
    const b = gateway[key];
    const aIsObj = a && typeof a === "object";
    const bIsObj = b && typeof b === "object";
    if (aIsObj || bIsObj) {
      if (JSON.stringify(a) !== JSON.stringify(b)) {
        result.scalarDiffs.push([key, short(a, 120), short(b, 120)]);
      }
    } else if (a !== b) {
      result.scalarDiffs.push([key, short(a, 120), short(b, 120)]);
    }
  }

  // messages
  const oMsgs = Array.isArray(official.messages) ? official.messages : [];
  const gMsgs = Array.isArray(gateway.messages) ? gateway.messages : [];
  const rolesOf = (list) => {
    const counts = {};
    for (const m of list) counts[m && m.role] = (counts[m && m.role] || 0) + 1;
    return counts;
  };
  const extKeysOf = (list) => {
    const keys = new Set();
    for (const m of list) {
      if (!m || typeof m !== "object") continue;
      for (const k of Object.keys(m)) {
        if (OFFICIAL_MESSAGE_EXT_KEYS.has(k)) keys.add(k);
      }
    }
    return [...keys].sort();
  };
  result.messages = {
    officialCount: oMsgs.length,
    gatewayCount: gMsgs.length,
    officialRoles: rolesOf(oMsgs),
    gatewayRoles: rolesOf(gMsgs),
  };
  result.officialMessageExtKeys = extKeysOf(oMsgs);
  result.gatewayMessageExtKeys = extKeysOf(gMsgs);

  // tools
  const namesOf = (list) =>
    (Array.isArray(list) ? list : [])
      .map((tool) => (tool && tool.function ? tool.function.name : tool && tool.name) || "")
      .filter(Boolean);
  const oTools = namesOf(official.tools);
  const gTools = namesOf(gateway.tools);
  const gSet = new Set(gTools);
  result.tools = {
    officialCount: oTools.length,
    gatewayCount: gTools.length,
    missingInGateway: oTools.filter((name) => !gSet.has(name)),
    extraInGateway: gTools.filter((name) => !new Set(oTools).has(name)),
  };
  return result;
}

// ---------------------------------------------------------------------------
// 渲染
// ---------------------------------------------------------------------------

function renderMarkdown(ctx) {
  const L = [];
  const { officialFile, gatewayFile, official, gateway, headerDiff, bodyDiff } = ctx;
  L.push("# 官方客户端 vs 网关 请求差异报告");
  L.push("");
  L.push(`- 官方样本：\`${officialFile}\`（${official.ts}，${official.method} https://${official.host}${official.path} → ${official.status ?? "?"}）`);
  L.push(`- 网关样本：\`${gatewayFile}\`（${gateway.ts}，${gateway.method} https://${gateway.host}${gateway.path} → ${gateway.status ?? "?"}）`);
  L.push(`- 说明：认证类 / 每次变化的追踪头只比较「有无」；其余头比较取值。`);
  L.push("");

  L.push("## 一、请求头差异");
  L.push("");
  L.push(`### 1. 官方有、网关缺（${headerDiff.onlyOfficial.length}）`);
  L.push("");
  if (!headerDiff.onlyOfficial.length) L.push("（无）");
  for (const [key, value] of headerDiff.onlyOfficial) L.push(`- ${key}: ${short(value, 200)}`);
  L.push("");
  L.push(`### 2. 网关有、官方没有（${headerDiff.onlyGateway.length}）`);
  L.push("");
  if (!headerDiff.onlyGateway.length) L.push("（无）");
  for (const [key, value] of headerDiff.onlyGateway) L.push(`- ${key}: ${short(value, 200)}`);
  L.push("");
  L.push(`### 3. 两边都有但取值不同（${headerDiff.different.length}）`);
  L.push("");
  if (!headerDiff.different.length) L.push("（无）");
  for (const [key, a, b] of headerDiff.different) {
    L.push(`- ${key}`);
    L.push(`    - 官方：${short(a, 240)}`);
    L.push(`    - 网关：${short(b, 240)}`);
  }
  L.push("");
  L.push(`### 4. 动态头（只比有无，不比取值）`);
  L.push("");
  L.push("| 头 | 官方 | 网关 |");
  L.push("| --- | --- | --- |");
  for (const item of headerDiff.volatile) {
    L.push(`| ${item.key}${item.transport ? "（传输层，忽略）" : ""} | ${item.inOfficial ? "有" : "缺"} | ${item.inGateway ? "有" : "缺"} |`);
  }
  L.push("");
  L.push(`### 5. 取值一致的头（${headerDiff.same.length}）`);
  L.push("");
  for (const [key, value] of headerDiff.same) L.push(`- ${key}: ${short(value, 160)}`);
  L.push("");

  L.push("## 二、请求体差异");
  L.push("");
  if (!bodyDiff.officialAvailable || !bodyDiff.gatewayAvailable) {
    L.push(`样本缺失请求体（官方=${bodyDiff.officialAvailable}，网关=${bodyDiff.gatewayAvailable}）。`);
  } else {
    L.push(`### 1. 顶层字段`);
    L.push("");
    L.push(`- 官方有、网关缺：${bodyDiff.officialOnlyKeys.length ? bodyDiff.officialOnlyKeys.map((k) => `\`${k}\``).join("、") : "（无）"}`);
    L.push(`- 网关有、官方没有：${bodyDiff.gatewayOnlyKeys.length ? bodyDiff.gatewayOnlyKeys.map((k) => `\`${k}\``).join("、") : "（无）"}`);
    L.push("");
    L.push(`### 2. 同名字段取值不同`);
    L.push("");
    if (!bodyDiff.scalarDiffs.length) L.push("（无）");
    for (const [key, a, b] of bodyDiff.scalarDiffs) {
      L.push(`- ${key}：官方 ${a} ／ 网关 ${b}`);
    }
    L.push("");
    L.push(`### 3. 消息结构`);
    L.push("");
    L.push(`- 消息条数：官方 ${bodyDiff.messages.officialCount} ／ 网关 ${bodyDiff.messages.gatewayCount}`);
    L.push(`- 角色分布：官方 ${short(bodyDiff.messages.officialRoles)} ／ 网关 ${short(bodyDiff.messages.gatewayRoles)}`);
    L.push(
      `- 官方消息级扩展字段（agent/stepSeq/traceId 等）：${
        bodyDiff.officialMessageExtKeys.length ? bodyDiff.officialMessageExtKeys.join(", ") : "（无）"
      }`,
    );
    L.push(
      `- 网关消息级扩展字段：${bodyDiff.gatewayMessageExtKeys.length ? bodyDiff.gatewayMessageExtKeys.join(", ") : "（无）"}`,
    );
    L.push("");
    L.push(`### 4. 工具定义`);
    L.push("");
    L.push(`- tools 数量：官方 ${bodyDiff.tools.officialCount} ／ 网关 ${bodyDiff.tools.gatewayCount}`);
    if (bodyDiff.tools.missingInGateway.length) {
      L.push(`- 官方有、网关缺：${bodyDiff.tools.missingInGateway.join(", ")}`);
    }
    if (bodyDiff.tools.extraInGateway.length) {
      L.push(`- 网关有、官方没有：${bodyDiff.tools.extraInGateway.join(", ")}`);
    }
  }
  L.push("");
  L.push("## 三、结论摘要");
  L.push("");
  const issues = headerDiff.onlyOfficial.length + headerDiff.onlyGateway.length + headerDiff.different.length;
  const missingVolatile = headerDiff.volatile
    .filter((item) => item.inOfficial && !item.inGateway && !item.transport)
    .map((item) => item.key);
  L.push(`- 头差异共 ${issues} 项（缺失 ${headerDiff.onlyOfficial.length}、多余 ${headerDiff.onlyGateway.length}、取值不同 ${headerDiff.different.length}）。`);
  if (missingVolatile.length) {
    L.push(`- 官方有而网关缺的动态头：${missingVolatile.join(", ")}（这些通常是身份 / 风控信号，优先补齐）。`);
  }
  if (bodyDiff.officialAvailable && bodyDiff.gatewayAvailable) {
    if (bodyDiff.officialOnlyKeys.length) {
      L.push(`- 网关未发送的请求体字段：${bodyDiff.officialOnlyKeys.map((k) => `\`${k}\``).join("、")}。`);
    }
  }
  L.push("- 注意：抓包只反映「这一次请求」；像消息条数 / 上下文长度这类随对话变化的量不代表异常。");
  L.push("");
  return L.join("\n");
}

// ---------------------------------------------------------------------------
// 主流程
// ---------------------------------------------------------------------------

function main() {
  const officialFile = findOfficialCapture(args.official);
  if (!officialFile) {
    console.error(
      "找不到官方抓包文件。\n请先运行：node scripts/request-diff-proxy/capture-session.mjs（或 proxy.mjs）并用官方客户端发一条消息；\n也可用 --official <captures.jsonl> 显式指定。",
    );
    process.exit(2);
  }
  const official = loadOfficialSample(officialFile);
  if (!official) {
    console.error(`官方抓包文件里没有 ${CHAT_PATH_SUFFIX} 记录：${officialFile}`);
    process.exit(2);
  }

  const gatewayFile = findGatewayDump(args.gateway);
  if (!gatewayFile) {
    console.error(
      "找不到网关转储文件。\n请这样开启：先设置环境变量 BUDDY_SWITCH_NET_DUMP=1 再启动应用，让网关转发一次请求，\n转储会落到 ~/.buddy-switch/net_dumps/当日/；也可用 --gateway <文件或目录> 显式指定。",
    );
    console.error(`\n（已加载官方样本：${officialFile}，ts=${official.ts}）`);
    process.exit(2);
  }
  const gateway = loadGatewaySample(gatewayFile);
  if (!gateway) {
    console.error(`网关转储文件无法解析出 ${CHAT_PATH_SUFFIX} 请求：${gatewayFile}`);
    process.exit(2);
  }

  const headerDiff = diffHeaders(official.headers, gateway.headers);
  const bodyDiff = diffBody(official.body, gateway.body);
  const report = {
    officialFile,
    gatewayFile,
    official: { ts: official.ts, method: official.method, host: official.host, path: official.path, status: official.status },
    gateway: { ts: gateway.ts, method: gateway.method, host: gateway.host, path: gateway.path, status: gateway.status },
    headerDiff: {
      onlyOfficial: headerDiff.onlyOfficial,
      onlyGateway: headerDiff.onlyGateway,
      different: headerDiff.different,
      same: headerDiff.same,
      volatile: headerDiff.volatile,
    },
    bodyDiff,
  };

  if (args.json === "true") {
    console.log(JSON.stringify(report, null, 2));
    return;
  }

  const markdown = renderMarkdown({ officialFile, gatewayFile, official, gateway, headerDiff, bodyDiff });
  console.log(markdown);
  if (args.out) {
    const outPath = path.resolve(args.out);
    fs.writeFileSync(outPath, markdown, "utf8");
    console.error(`\n[analyze] 报告已写入：${outPath}`);
  }
}

main();
