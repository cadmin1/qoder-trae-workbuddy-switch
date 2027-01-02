#!/usr/bin/env node
/**
 * 本地请求对比代理（HTTP/HTTPS MITM，零 npm 依赖）。
 *
 * 用途：让官方客户端（WorkBuddy / Trae CN）经由本代理出站，把真实请求的
 * method / URL / headers / body 落到本地 JSONL；再让本工具走另一个端口（或
 * 同一端口并加 --source switch），用 compare.mjs 对比两者差异。
 *
 * 安全约定：
 * - 只在 127.0.0.1 监听；
 * - 认证 / Cookie / token 类请求头只记录 sha256 指纹与长度，不写原文；
 * - 抓包文件仅保存在本地 --out 目录，排查完请删除。
 *
 * 用法：
 *   node proxy.mjs --port 8898 --source official
 *   node proxy.mjs --port 8899 --source switch
 *   node compare.mjs --host www.workbuddy.cn
 */
import fs from "node:fs";
import path from "node:path";
import http from "node:http";
import https from "node:https";
import net from "node:net";
import tls from "node:tls";
import crypto from "node:crypto";
import zlib from "node:zlib";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));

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
const HOST = args.host || "127.0.0.1";
const PORT = Number(args.port || 8898);
const SOURCE = args.source || "official";
const OUT_DIR = path.resolve(args.out || path.join(process.cwd(), ".proxy-captures"));
const CERTS_DIR = path.resolve(args.certs || path.join(__dirname, "certs"));
const MAX_BODY = Number(args["max-body"] || 512 * 1024);
const MAX_RESPONSE_PREVIEW = Number(args["max-response"] || 4096);
const INTERCEPT_ALL = args["intercept-all"] === "true";

const DEFAULT_INTERCEPT_SUFFIXES = [
  "workbuddy.cn",
  "workbuddy.ai",
  "codebuddy.cn",
  "codebuddy.ai",
  "trae.com.cn",
  "trae.cn",
  "mchost.guru",
  "trae.ai",
  "traeapi.us",
  "zijieapi.com",
  "byteintl.net",
  "bytedance.net",
  "volces.com",
  "volcengine.com",
];

const SENSITIVE_HEADER = /^(authorization|proxy-authorization|cookie|set-cookie|x-refresh-token|x-ide-token|x-cloudide-token|x-api-key|x-tt-token|x-tt-token|.*token.*|.*secret.*|.*password.*)$/i;
const SENSITIVE_FIELD = /^(authorization|access[_-]?token|refresh[_-]?token|id[_-]?token|session[_-]?token|cookie|token|secret|password|api[_-]?key|jwt|jwtToken|code_verifier|device[_-]?proof|signature)$/i;

function shouldIntercept(hostname) {
  if (INTERCEPT_ALL) return true;
  const host = hostname.toLowerCase();
  return DEFAULT_INTERCEPT_SUFFIXES.some((suffix) => host === suffix || host.endsWith("." + suffix));
}

function fingerprint(value) {
  const text = String(value ?? "");
  const hash = crypto.createHash("sha256").update(text).digest("hex").slice(0, 12);
  return `sha256:${hash} len=${text.length}`;
}

function redactHeaders(headers) {
  const out = {};
  for (const [key, value] of Object.entries(headers || {})) {
    if (value === undefined) continue;
    if (SENSITIVE_HEADER.test(key)) {
      out[key] = fingerprint(Array.isArray(value) ? value.join(", ") : value);
    } else {
      out[key] = Array.isArray(value) ? value.map(String) : String(value);
    }
  }
  return out;
}

function redactJson(value, depth = 0) {
  if (depth > 8) return value;
  if (Array.isArray(value)) return value.map((item) => redactJson(item, depth + 1));
  if (value && typeof value === "object") {
    const out = {};
    for (const [key, item] of Object.entries(value)) {
      if (SENSITIVE_FIELD.test(key) && typeof item !== "object") {
        out[key] = typeof item === "string" ? fingerprint(item) : "<redacted>";
      } else {
        out[key] = redactJson(item, depth + 1);
      }
    }
    return out;
  }
  if (typeof value === "string" && value.length > 8192) {
    return value.slice(0, 8192) + `…<truncated ${value.length - 8192} chars>`;
  }
  return value;
}

function normalizeBody(buffer, contentType, contentEncoding) {
  if (!buffer || buffer.length === 0) return null;
  let raw = buffer;
  const encoding = String(contentEncoding || "").toLowerCase();
  if (/\bgzip\b/.test(encoding)) {
    try {
      raw = zlib.gunzipSync(buffer);
    } catch {
      raw = buffer;
    }
  } else if (/\bdeflate\b/.test(encoding)) {
    try {
      raw = zlib.inflateSync(buffer);
    } catch {
      raw = buffer;
    }
  } else if (/\bbr\b/.test(encoding)) {
    try {
      raw = zlib.brotliDecompressSync(buffer);
    } catch {
      raw = buffer;
    }
  }
  const clipped = raw.length > MAX_BODY;
  const slice = clipped ? raw.subarray(0, MAX_BODY) : raw;
  const text = slice.toString("utf8");
  const isJson = /json/i.test(contentType || "");
  let parsed = null;
  if (isJson) {
    try {
      parsed = redactJson(JSON.parse(text));
    } catch {
      parsed = null;
    }
  }
  return {
    bytes: buffer.length,
    decodedBytes: raw.length,
    ...(encoding ? { contentEncoding: encoding } : {}),
    truncated: clipped,
    contentType: contentType || null,
    ...(parsed !== null ? { json: parsed } : { text: text.slice(0, 8192) }),
  };
}

// ---------------------------------------------------------------------------
// 本地 CA / 证书：首次运行用 openssl 生成，之后复用
// ---------------------------------------------------------------------------
function openssl(args, input) {
  return execFileSync(process.env.OPENSSL_BIN || "openssl", args, {
    input,
    stdio: ["pipe", "pipe", "pipe"],
  });
}

function ensureCertificates() {
  fs.mkdirSync(CERTS_DIR, { recursive: true });
  const caKey = path.join(CERTS_DIR, "ca.key");
  const caCrt = path.join(CERTS_DIR, "ca.crt");
  const leafKey = path.join(CERTS_DIR, "leaf.key");
  const leafCrt = path.join(CERTS_DIR, "leaf.crt");
  if (fs.existsSync(caKey) && fs.existsSync(caCrt) && fs.existsSync(leafKey) && fs.existsSync(leafCrt)) {
    return { caCrt, leafKey, leafCrt };
  }
  const san = [
    "DNS:localhost",
    "IP:127.0.0.1",
    ...DEFAULT_INTERCEPT_SUFFIXES.flatMap((suffix) => [`DNS:*.${suffix}`, `DNS:${suffix}`]),
  ].join(",");
  const extFile = path.join(CERTS_DIR, "leaf.ext.cnf");
  fs.writeFileSync(
    extFile,
    [
      "basicConstraints=CA:FALSE",
      "keyUsage=digitalSignature,keyEncipherment",
      "extendedKeyUsage=serverAuth",
      `subjectAltName=${san}`,
      "subjectKeyIdentifier=hash",
      "authorityKeyIdentifier=keyid,issuer",
      "",
    ].join("\n"),
  );
  try {
    if (!fs.existsSync(caKey) || !fs.existsSync(caCrt)) {
      openssl([
        "req", "-x509", "-newkey", "rsa:2048", "-nodes",
        "-keyout", caKey, "-out", caCrt, "-days", "3650",
        "-subj", "/CN=BuddySwitch Request Diff Proxy CA",
        "-addext", "basicConstraints=critical,CA:TRUE",
        "-addext", "keyUsage=critical,keyCertSign,cRLSign",
      ]);
    }
    const csr = path.join(CERTS_DIR, "leaf.csr");
    openssl([
      "req", "-newkey", "rsa:2048", "-nodes",
      "-keyout", leafKey, "-out", csr,
      "-subj", "/CN=buddy-switch-request-diff-proxy",
    ]);
    openssl([
      "x509", "-req", "-in", csr, "-CA", caCrt, "-CAkey", caKey,
      "-CAcreateserial", "-out", leafCrt, "-days", "825", "-extfile", extFile,
    ]);
    fs.rmSync(csr, { force: true });
  } catch (error) {
    console.error("[proxy] 生成证书失败：请确认 PATH 中有 openssl（或设置 OPENSSL_BIN）。", error.message);
    process.exit(1);
  }
  return { caCrt, leafKey, leafCrt };
}

const certs = ensureCertificates();
const CA_CERT = fs.readFileSync(certs.caCrt);
const LEAF_KEY = fs.readFileSync(certs.leafKey);
const LEAF_CERT = fs.readFileSync(certs.leafCrt);
fs.mkdirSync(OUT_DIR, { recursive: true });
const CAPTURE_FILE = path.join(OUT_DIR, "captures.jsonl");

let seq = 0;
function record(entry) {
  seq += 1;
  const row = { id: `${Date.now()}-${seq}`, ts: new Date().toISOString(), source: SOURCE, ...entry };
  fs.appendFileSync(CAPTURE_FILE, JSON.stringify(row) + "\n", "utf8");
  const marker = `${row.method} ${row.host}${row.path}`;
  console.log(`[${SOURCE}] ${marker} -> ${row.status ?? "ERR"}${row.responseBody?.json ? " json" : ""}`);
}

function handleCaptureAndProxy({ req, res, body, targetHost, targetPort, scheme }) {
  const started = Date.now();
  let recorded = false;
  const finish = (extra) => {
    if (recorded) return;
    recorded = true;
    record({
      method: req.method,
      scheme,
      host: targetHost,
      port: targetPort,
      path: req.url,
      durationMs: Date.now() - started,
      headers: redactHeaders(req.headers),
      body: normalizeBody(body, req.headers["content-type"], req.headers["content-encoding"]),
      ...extra,
    });
  };
  const headers = { ...req.headers };
  delete headers["proxy-connection"];
  const transport = scheme === "https" ? https : http;
  const upper = transport.request(
    {
      host: targetHost,
      port: targetPort,
      method: req.method,
      path: req.url,
      headers,
      servername: net.isIP(targetHost) ? undefined : targetHost,
    },
    (upstreamRes) => {
      const previewChunks = [];
      let previewBytes = 0;
      let totalBytes = 0;
      upstreamRes.on("data", (chunk) => {
        if (previewBytes < MAX_RESPONSE_PREVIEW) {
          previewChunks.push(chunk.subarray(0, MAX_RESPONSE_PREVIEW - previewBytes));
          previewBytes += chunk.length;
        }
        totalBytes += chunk.length;
      });
      const upstreamHeaders = {};
      for (const [key, value] of Object.entries(upstreamRes.headers)) {
        upstreamHeaders[key] = SENSITIVE_HEADER.test(key)
          ? fingerprint(Array.isArray(value) ? value.join(", ") : value)
          : value;
      }
      res.writeHead(upstreamRes.statusCode || 502, upstreamRes.headers);
      upstreamRes.pipe(res);
      upstreamRes.on("end", () => {
        const responseBody = normalizeBody(
          Buffer.concat(previewChunks),
          upstreamRes.headers["content-type"],
        );
        finish({
          status: upstreamRes.statusCode,
          responseHeaders: upstreamHeaders,
          responseBytes: totalBytes,
          responseBody:
            responseBody && totalBytes > MAX_RESPONSE_PREVIEW
              ? { ...responseBody, truncated: true, previewBytes: Math.min(totalBytes, MAX_RESPONSE_PREVIEW) }
              : responseBody,
        });
      });
      upstreamRes.on("error", (error) => finish({ status: upstreamRes.statusCode, error: String(error.message || error) }));
    },
  );
  upper.on("error", (error) => {
    finish({ error: String(error.message || error) });
    if (!res.headersSent) res.writeHead(502, { "content-type": "text/plain; charset=utf-8" });
    res.end(`[request-diff-proxy] upstream error: ${error.message}\n`);
  });
  if (body && body.length) upper.write(body);
  upper.end();
}

function readRequestBody(req, callback) {
  const chunks = [];
  let total = 0;
  req.on("data", (chunk) => {
    total += chunk.length;
    if (total <= MAX_BODY * 2) chunks.push(chunk);
  });
  req.on("end", () => callback(Buffer.concat(chunks)));
  req.on("error", () => callback(Buffer.concat(chunks)));
}

function parseTargetFromAbsoluteUrl(url) {
  const parsed = new URL(url);
  return {
    scheme: parsed.protocol.replace(":", ""),
    host: parsed.hostname,
    port: Number(parsed.port || (parsed.protocol === "https:" ? 443 : 80)),
    path: parsed.pathname + parsed.search,
  };
}

// ---------------------------------------------------------------------------
// 代理入口
// ---------------------------------------------------------------------------
const plainServer = http.createServer((req, res) => {
  if (!/^https?:\/\//i.test(req.url || "")) {
    res.writeHead(400, { "content-type": "text/plain; charset=utf-8" });
    res.end("[request-diff-proxy] 这是 HTTP 代理端口，请把它设为客户端代理，而不是直接当网站打开。\n");
    return;
  }
  const target = parseTargetFromAbsoluteUrl(req.url);
  readRequestBody(req, (body) => {
    // 改写 req.url 为相对路径，转发时保留 query。
    const originalUrl = req.url;
    req.url = target.path;
    try {
      handleCaptureAndProxy({
        req,
        res,
        body,
        targetHost: target.host,
        targetPort: target.port,
        scheme: target.scheme,
      });
    } finally {
      req.url = originalUrl;
    }
  });
});

plainServer.on("connect", (req, clientSocket, head) => {
  const [hostname, portRaw] = String(req.url || "").split(":");
  const targetPort = Number(portRaw || 443);
  const targetHost = hostname;
  if (!shouldIntercept(targetHost)) {
    // 不在抓包范围：纯隧道透传（不解密、不记录）。
    console.log(`[${SOURCE}] TUNNEL ${targetHost}:${targetPort}`);
    const upstream = net.connect(targetPort, targetHost, () => {
      clientSocket.write("HTTP/1.1 200 Connection Established\r\n\r\n");
      if (head && head.length) upstream.write(head);
      upstream.pipe(clientSocket);
      clientSocket.pipe(upstream);
    });
    upstream.on("error", () => clientSocket.destroy());
    clientSocket.on("error", () => upstream.destroy());
    return;
  }

  clientSocket.write("HTTP/1.1 200 Connection Established\r\n\r\n");
  // 每个 CONNECT 建一个短命 TLS server 包装这条 socket，回调里带上 host/source。
  const tlsProxy = tls.createServer({ key: LEAF_KEY, cert: LEAF_CERT });
  tlsProxy.on("secureConnection", (tlsSocket) => {
    const httpOnTls = http.createServer((innerReq, innerRes) => {
      readRequestBody(innerReq, (body) => {
        handleCaptureAndProxy({
          req: innerReq,
          res: innerRes,
          body,
          targetHost,
          targetPort,
          scheme: "https",
        });
      });
    });
    httpOnTls.on("clientError", () => tlsSocket.destroy());
    httpOnTls.emit("connection", tlsSocket);
    tlsSocket.on("close", () => {
      httpOnTls.close();
      tlsProxy.close();
    });
  });
  tlsProxy.on("tlsClientError", (error) => {
    console.error(`[proxy] TLS handshake failed for ${targetHost}: ${error.message}`);
    clientSocket.destroy();
    tlsProxy.close();
  });
  tlsProxy.emit("connection", clientSocket);
});

plainServer.on("clientError", (_error, socket) => {
  if (socket.writable) socket.end("HTTP/1.1 400 Bad Request\r\n\r\n");
});

plainServer.listen(PORT, HOST, () => {
  console.log(`[request-diff-proxy] listening on http://${HOST}:${PORT} source=${SOURCE}`);
  console.log(`[request-diff-proxy] capture file: ${CAPTURE_FILE}`);
  console.log(`[request-diff-proxy] CA cert: ${certs.caCrt}`);
  console.log("[request-diff-proxy] 官方客户端可加启动参数：--proxy-server=http://" + HOST + ":" + PORT + " --ignore-certificate-errors");
});
