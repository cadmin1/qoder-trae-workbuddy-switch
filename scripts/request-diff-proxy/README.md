# 本地抓包与请求差异分析（request-diff-proxy）

用来抓**官方客户端**与**本工具网关**发出的上游请求，并自动对比差异、定位「为什么官方正常、我们被风控 / 被拒」。
全部脚本零 npm 依赖，只监听 `127.0.0.1`；认证类头只落 SHA-256 指纹与长度。

> 2027-01-02 抓包得出的核心事实（做排查前先读，省很多弯路）：
> - 官方 WorkBuddy 国内版的聊天请求是**独立 CLI（agent-cli）+ OpenAI SDK（stainless）**发的
>   `POST https://www.workbuddy.cn/v2/chat/completions`，**gzip 压缩请求体**，带 `x-device-token`、
>   `x-agent-*`、`x-auth-method`/`x-userinfo`、`x-stainless-*`、`traceparent`/`b3`/`baggage` 等头，
>   **不带** `x-requested-with` / `x-codebuddy-request` / `x-product-version`。
> - 官方客户端默认开了 `~/.workbuddy/failover.json` 的 `capabilities.chatPreselect = true`：
>   对话流会**忽略系统代理**、直接钉 IP 直连 → 不临时置 `false` 就抓不到 `/v2/chat/completions`。
> - 备用线路：`copilot.tencent.com`、`wb.tencentbuddy.com`（主域连不上时自动切）。
> - 官方 1MB / 100+ 消息 / 26 工具的请求是常态（不是异常特征）。

## 三种用法

### 方式一（推荐）：一键官方抓包 + 一键对比

**1）先让网关留下一条请求转储**（重要：不然没有网关侧样本）

给本工具设置环境变量 `BUDDY_SWITCH_NET_DUMP=1` 再启动（桌面版 `buddy-switch-rust.exe` / CLI 都可以；
开关是临时的，重启后失效），然后通过网关转发一次对话。转储落在
`~/.buddy-switch/net_dumps/YYYY-MM-DD/*.jsonl`（**不脱敏**，含活凭据，勿外发）。
不设环境变量就没转储；桌面端也可以在进程环境里加该变量再启动。

**2）开始官方客户端抓包会话**（Windows）

```bash
node scripts/request-diff-proxy/capture-session.mjs
```

脚本会自动：
- 备份并把 `~/.workbuddy/failover.json` 的 `capabilities.chatPreselect` 临时改 `false`（期间持续守住不被客户端改回）；
- 起 MITM 代理（默认 `127.0.0.1:8898`，`--max-body 6MB`，自动解压 gzip 请求体）；
- 把系统代理设到 `127.0.0.1:8898` 并广播生效；退出（Ctrl+C 或 `--minutes` 到点）时**自动还原**两者。

然后**用官方 WorkBuddy 客户端发一条消息**（建议新建对话发「ping」）。抓到 `/v2/chat/completions` 后
脚本会提示；按 Ctrl+C 结束即自动还原现场。

- 新机器第一次用：客户端 CA 包（`~/.workbuddy/system-ca-bundle.pem`）里还没有本地 CA 时，脚本会提示；
  可加 `--trust-ca` 重跑（自动 `certutil -user -addstore Root`），然后**重启 WorkBuddy 客户端**（重启后才会重建 CA 包与代理连接）。
- 脚本设置系统代理后如果客户端没有立刻走代理，**重启一次 WorkBuddy 客户端**即可。
- 不想改系统代理：加 `--no-proxy`，自己用代理启动客户端（但对 WorkBuddy daemon 常常不生效，见文末）。

**3）对比分析**

```bash
node scripts/request-diff-proxy/analyze.mjs
# 也可显式指定：
node scripts/request-diff-proxy/analyze.mjs --official .proxy-captures/wb-official/captures.jsonl --gateway ~/.buddy-switch/net_dumps/2027-01-02
node scripts/request-diff-proxy/analyze.mjs --out report.md      # 同时写 Markdown 报告
node scripts/request-diff-proxy/analyze.mjs --json               # 机器可读
```

默认自动取最新的官方抓包与最新一条网关 `/v2/chat/completions` 转储。报告分：
1. 官方有、网关缺的请求头；
2. 网关有、官方没有的请求头；
3. 两边都有但取值不同；
4. 动态头（认证 / 追踪 / 设备令牌，只比有无不比取值）；
5. 请求体顶层字段缺失、取值差异、消息结构（条数 / 角色 / 官方消息扩展字段）、工具定义差异。

> 自动发现路径：官方抓包默认找 `./.proxy-captures/*/captures.jsonl` 且路径含 `/v2/chat/completions`
> 的最新一条；网关默认找 `~/.buddy-switch/net_dumps/<最近日期>/` 下最新的匹配转储
> （`BUDDY_SWITCH_HOME` 可覆盖数据目录）。

### 方式二：手动跑 proxy.mjs（原流程，Trae / 手动对比仍可用）

```bash
# 官方客户端走 8898（--out 指定落盘目录，默认 ./.proxy-captures）
node scripts/request-diff-proxy/proxy.mjs --port 8898 --source official --out .proxy-captures/wb-official
# 本工具网关走 8899（--source switch 共用同一份 captures.jsonl 时用）
node scripts/request-diff-proxy/proxy.mjs --port 8899 --source switch --out .proxy-captures/wb-switch
```

- 首次启动会用 `openssl` 生成 `certs/ca.crt`（本地 CA）与多 SAN 的 `certs/leaf.crt`；
  PATH 没有 openssl 时用 `OPENSSL_BIN` 指定（Git for Windows / WorkBuddy 自带的 PortableGit 都有）。
- 两种 capturing 方式：
  - **系统代理 + 信任 CA**（WorkBuddy 对话流只能这样抓，见方式一）；
  - **启动参数**（Electron / Chromium 内核客户端，Trae CN 等）：
    `& "...\Trae CN.exe" --proxy-server=http://127.0.0.1:8898 --ignore-certificate-errors`
- 抓包文件：`captures.jsonl`，每条记录含 `headers`、`body.json`（JSON 请求体；**gzip 请求体会自动解压**）与
  `decodedBytes`。`--max-body <字节>` / `--max-response <字节>` 可调上限（默认 512KB / 4KB）。
- 对旧式「同一份 captures.jsonl 里 official vs switch」的对比仍可用 `compare.mjs --host/--path/--json`。

### 方式三：不抓官方，只查网关发出的原始请求

只需方式一第 1 步打开 `BUDDY_SWITCH_NET_DUMP=1`，转储文件里就有网关完整出站头 / 体：

```bash
# 例：看最近一条请求头（JSONL 第二行 event=request）
node -e "const fs=require('fs');const f=process.argv[1];const r=JSON.parse(fs.readFileSync(f,'utf8').split(/\r?\n/)[1]);console.log(r.headers)" <转储文件.jsonl>
```

## 常见问题

- **抓不到 `/v2/chat/completions`**：99% 是 `chatPreselect` 被 `/v3/config` 刷新回去了。
  用 `capture-session.mjs` 会自动盯住并改回；手动改的话要盯住 `~/.workbuddy/failover.json`。
- **变成 `ECONNREFUSED 127.0.0.1:8898`**：代理进程没在跑（例如被关掉）而系统代理还指着它。
  重新 `capture-session.mjs`，或把系统代理关掉。官方 CLI 遇到系统代理连不上会清掉代理改直连，下一次抓包要重启客户端。
- **daemon 日志 `unable to verify the first certificate`**：客户端进程启动早于 CA 入系统库、内存里的 CA 列表是旧的（Node 进程内缓存）；
  **完全退出并重启 WorkBuddy 客户端**即可。
- **抓包文件安全**：`.proxy-captures/` 含对话正文与凭据指纹，`net_dumps/` 含**未脱敏**的 Authorization 等活凭据；
  排查完请删除，不要直接发人 / 贴 issue。

## 退出 / 清理

`capture-session.mjs` 在 Ctrl+C / 到点 / SIGTERM 时都会：还原 `failover.json`、恢复系统代理注册表并通知、结束代理子进程。
如中途被强杀没还原，手动检查 `HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings` 的
`ProxyEnable`/`ProxyServer` 是否已恢复。
