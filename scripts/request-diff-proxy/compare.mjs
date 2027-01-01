#!/usr/bin/env node
/**
 * 对比两个来源（官方客户端 vs 本工具）经 request-diff-proxy 抓到的请求差异。
 *
 * 用法：
 *   node compare.mjs                           # 默认对比 official vs switch
 *   node compare.mjs --host www.workbuddy.cn
 *   node compare.mjs --path /v2/chat/completions --json
 */
import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";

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
const dir = path.resolve(args.dir || path.join(process.cwd(), ".proxy-captures"));
const file = path.join(dir, "captures.jsonl");
const sourceA = args["source-a"] || "official";
const sourceB = args["source-b"] || "switch";
const hostFilter = (args.host || "").toLowerCase();
const pathFilter = args.path || "";
const methodFilter = (args.method || "").toUpperCase();
const asJson = args.json === "true";

if (!fs.existsSync(file)) {
  console.error(`找不到抓包文件：${file}\n请先启动 proxy.mjs 并让客户端发出请求。`);
  process.exit(1);
}

const rows = fs
  .readFileSync(file, "utf8")
  .split(/\r?\n/)
  .filter(Boolean)
  .map((line) => {
    try {
      return JSON.parse(line);
    } catch {
      return null;
    }
  })
  .filter(Boolean);

function matches(row) {
  if (hostFilter && !String(row.host || "").toLowerCase().includes(hostFilter)) return false;
  if (pathFilter && !String(row.path || "").includes(pathFilter)) return false;
  if (methodFilter && String(row.method || "").toUpperCase() !== methodFilter) return false;
  return true;
}

const filtered = rows.filter(matches);
const latestA = [...filtered].reverse().find((row) => row.source === sourceA);
const latestB = [...filtered].reverse().find((row) => row.source === sourceB);

if (!latestA || !latestB) {
  console.error(
    `缺少可对比样本：${sourceA}=${latestA ? "有" : "无"}，${sourceB}=${latestB ? "有" : "无"}（共 ${filtered.length} 条匹配记录）`,
  );
  process.exit(1);
}

const VOLATILE = new Set([
  "request_id",
  "requestId",
  "trace_id",
  "traceId",
  "nonce",
  "timestamp",
  "ts",
  "X-Request-Id",
  "x-request-id",
  "x-request-pin",
  "x-requested-at",
  "x-requested-at-ms",
  "x-custom-trace-id",
  "traceparent",
  "x-flow-traceparent",
  "b3",
  "x-b3-traceid",
  "x-b3-spanid",
  "x-b3-parentspanid",
  "x-b3-sampled",
  "x-trace-id",
  "x-conversation-id",
  "x-conversation-request-id",
  "x-conversation-message-id",
  "x-root-request-id",
  "acp-connection-id",
  "x-trae-request-id",
]);

function headerMap(row) {
  const map = new Map();
  for (const [key, value] of Object.entries(row.headers || {})) {
    map.set(key.toLowerCase(), String(value));
  }
  return map;
}

function diffHeaders(a, b) {
  const ha = headerMap(a);
  const hb = headerMap(b);
  const keys = new Set([...ha.keys(), ...hb.keys()]);
  const onlyA = [];
  const onlyB = [];
  const different = [];
  const same = [];
  for (const key of [...keys].sort()) {
    if (VOLATILE.has(key)) continue;
    if (!hb.has(key)) onlyA.push([key, ha.get(key)]);
    else if (!ha.has(key)) onlyB.push([key, hb.get(key)]);
    else if (ha.get(key) !== hb.get(key)) different.push([key, ha.get(key), hb.get(key)]);
    else same.push([key, ha.get(key)]);
  }
  return { onlyA, onlyB, different, same };
}

function shortValue(value, max = 160) {
  const text = typeof value === "string" ? value : JSON.stringify(value);
  return text.length > max ? text.slice(0, max) + `…(${text.length})` : text;
}

function diffJson(a, b, prefix = "", depth = 0, out = []) {
  if (depth > 3) return out;
  if (a === b) return out;
  const bothObjects =
    a && b && typeof a === "object" && typeof b === "object" && !Array.isArray(a) && !Array.isArray(b);
  if (!bothObjects) {
    if (Array.isArray(a) || Array.isArray(b)) {
      const la = Array.isArray(a) ? a.length : "-";
      const lb = Array.isArray(b) ? b.length : "-";
      if (la !== lb) out.push(`${prefix || "(root)"}: array length ${la} vs ${lb}`);
      else if (JSON.stringify(a) !== JSON.stringify(b)) out.push(`${prefix || "(root)"}: array content differs`);
    } else {
      out.push(`${prefix || "(root)"}: ${shortValue(a)}  ≠  ${shortValue(b)}`);
    }
    return out;
  }
  const keys = new Set([...Object.keys(a), ...Object.keys(b)]);
  for (const key of [...keys].sort()) {
    if (VOLATILE.has(key)) continue;
    const next = prefix ? `${prefix}.${key}` : key;
    if (!(key in a)) out.push(`${next}: 仅 B 有 = ${shortValue(b[key])}`);
    else if (!(key in b)) out.push(`${next}: 仅 A 有 = ${shortValue(a[key])}`);
    else diffJson(a[key], b[key], next, depth + 1, out);
  }
  return out;
}

const headerDiff = diffHeaders(latestA, latestB);
const bodyA = latestA.body?.json ?? latestA.body?.text ?? null;
const bodyB = latestB.body?.json ?? latestB.body?.text ?? null;
let bodyDiff = [];
if (latestA.body?.json || latestB.body?.json) {
  bodyDiff = diffJson(latestA.body?.json ?? null, latestB.body?.json ?? null);
} else if (typeof bodyA === "string" || typeof bodyB === "string") {
  if (bodyA !== bodyB) {
    bodyDiff.push(
      `文本体不同：A len=${String(bodyA ?? "").length} sha=${crypto.createHash("sha256").update(String(bodyA ?? "")).digest("hex").slice(0, 8)}，B len=${String(bodyB ?? "").length} sha=${crypto.createHash("sha256").update(String(bodyB ?? "")).digest("hex").slice(0, 8)}`,
    );
  }
}

const report = {
  sourceA: { source: sourceA, id: latestA.id, ts: latestA.ts, method: latestA.method, host: latestA.host, path: latestA.path, status: latestA.status, error: latestA.error },
  sourceB: { source: sourceB, id: latestB.id, ts: latestB.ts, method: latestB.method, host: latestB.host, path: latestB.path, status: latestB.status, error: latestB.error },
  headers: headerDiff,
  body: bodyDiff,
};

if (asJson) {
  console.log(JSON.stringify(report, null, 2));
  process.exit(0);
}

const line = (title) => console.log(`\n=== ${title} ===`);
console.log(`A = ${sourceA} (${latestA.ts}) ${latestA.method} ${latestA.host}${latestA.path} -> ${latestA.status ?? latestA.error}`);
console.log(`B = ${sourceB} (${latestB.ts}) ${latestB.method} ${latestB.host}${latestB.path} -> ${latestB.status ?? latestB.error}`);
console.log(`说明：认证 / Cookie / token 头已被哈希脱敏；易变追踪头（request id / pin / trace 等）不计入差异。`);

line("只有 A（官方）发送的请求头");
if (!headerDiff.onlyA.length) console.log("  （无）");
for (const [key, value] of headerDiff.onlyA) console.log(`  + ${key}: ${shortValue(value, 200)}`);

line("只有 B（本工具）发送的请求头");
if (!headerDiff.onlyB.length) console.log("  （无）");
for (const [key, value] of headerDiff.onlyB) console.log(`  + ${key}: ${shortValue(value, 200)}`);

line("两边都有但取值不同的请求头");
if (!headerDiff.different.length) console.log("  （无）");
for (const [key, a, b] of headerDiff.different) {
  console.log(`  ~ ${key}\n      A: ${shortValue(a, 240)}\n      B: ${shortValue(b, 240)}`);
}

line("完全一致的请求头（供确认）");
if (!headerDiff.same.length) console.log("  （无）");
for (const [key, value] of headerDiff.same) console.log(`  = ${key}: ${shortValue(value, 160)}`);

line("请求体差异（JSON 字段级；易变字段已忽略）");
if (!bodyDiff.length) console.log("  （无，或请求体为空/非 JSON 且相同）");
for (const item of bodyDiff.slice(0, 120)) console.log(`  - ${item}`);
if (bodyDiff.length > 120) console.log(`  … 其余 ${bodyDiff.length - 120} 条省略`);

line("样本 ID（排查时可回查 captures.jsonl）");
console.log(`  A id=${latestA.id}`);
console.log(`  B id=${latestB.id}`);
