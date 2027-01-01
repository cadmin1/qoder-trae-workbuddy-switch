# 本地请求对比代理（request-diff-proxy）

用来把**官方客户端**（WorkBuddy 国内版 / Trae CN）和**本工具网关**发出的上游请求放到同一把尺子上对比，辅助定位：

- WorkBuddy 国内版「请求后登录态失效 / 被下线」；
- Trae 国内版 `403 {"code":4011,"message":"access_rejected [U002]"}`。

零 npm 依赖，只监听 `127.0.0.1`；认证 / Cookie / token 类请求头只落 SHA-256 指纹与长度，不落原文。

## 1. 启动代理

开两个终端（推荐两个端口分别标记来源，抓包会写进同一份 `captures.jsonl`）：

```bash
# 官方客户端走 8898
node scripts/request-diff-proxy/proxy.mjs --port 8898 --source official

# 本工具网关走 8899（把系统代理 / 工具的上游代理指向它）
node scripts/request-diff-proxy/proxy.mjs --port 8899 --source switch
```

首次启动会用 `openssl` 在 `scripts/request-diff-proxy/certs/` 生成：

- `ca.crt`：本地 CA（给客户端信任用）；
- `leaf.key` / `leaf.crt`：覆盖 WorkBuddy / Trae / 腾讯相关域名的多 SAN 服务端证书。

> 需要 PATH 中有 `openssl`（Git for Windows 自带）。没有时设置 `OPENSSL_BIN` 指向 openssl 可执行文件。

抓包默认写到 `./.proxy-captures/captures.jsonl`（可用 `--out <dir>` 改）。

## 2. 让官方客户端走代理

### 方式 A：启动参数（最快，不改系统设置）

```powershell
# WorkBuddy 国内版（按本机实际路径）
& "$env:LOCALAPPDATA\Programs\WorkBuddy\versions\5.14.2\WorkBuddy-app.exe" `
  --proxy-server=http://127.0.0.1:8898 --ignore-certificate-errors

# Trae CN（按本机实际路径）
& "D:\Trae CN\Trae CN.exe" `
  --proxy-server=http://127.0.0.1:8898 --ignore-certificate-errors
```

Electron 系客户端（WorkBuddy）与 Chromium 内核的 Trae CN 都认这两个开关；`--ignore-certificate-errors` 让客户端接受本地 CA 签发的证书。

### 方式 B：信任 CA + 系统代理

如果某个版本 / 组件（例如 Trae 的 TTNet 通道）不认 `--proxy-server`：

1. 把 `scripts/request-diff-proxy/certs/ca.crt` 导入当前用户的「受信任的根证书颁发机构」：
   `certutil -user -addstore Root scripts\request-diff-proxy\certs\ca.crt`（或双击 `ca.crt` → 安装证书 → 当前用户 → 受信任的根证书颁发机构）。
2. 在 Windows 设置 → 网络和 Internet → 代理中，把 HTTP/HTTPS 代理设为 `127.0.0.1:8898`（或使用 Clash / Proxifier 把 `WorkBuddy-app.exe` / `Trae CN.exe` 强制指到 `127.0.0.1:8898`）。
3. 只让目标程序走代理更干净：Proxifier / Clash TUN 规则里仅勾选 `WorkBuddy-app.exe`、`WorkBuddy.exe`、`Trae CN.exe`。

### 让本工具网关也经过代理

本工具网关默认直连上游；在「设置 → 网关上游连接方式」切到**系统代理**，并把系统代理指向 `http://127.0.0.1:8899`（即 `--source switch` 那个实例），或者直接让网关与官方客户端共用同一个 8898 实例（抓包记录里用 `source` 区分；此时请分开发请求，方便 compare 取各自最新一条）。

## 3. 对比

让官方客户端发一次真实请求（例如发一句「ping」），再让本工具网关对同一模型发一次请求，然后：

```bash
# 看全部差异（默认取各来源最新一条）
node scripts/request-diff-proxy/compare.mjs

# 只对比某个域名 / 路径
node scripts/request-diff-proxy/compare.mjs --host workbuddy.cn --path /v2/chat/completions
node scripts/request-diff-proxy/compare.mjs --host mchost.guru --path /api/agent/v3/create_agent_task

# 机器可读
node scripts/request-diff-proxy/compare.mjs --json
```

输出分四块：

1. 只有官方客户端发送的请求头（缺失头一眼可见）；
2. 只有本工具发送的请求头（多余 / 自报身份头）；
3. 两边都有但取值不同（版本号、UA、Accept、IDE 类型等）；
4. 请求体 JSON 字段级差异（忽略 request id / trace / pin 等易变字段）。

> 对比完请删除 `.proxy-captures/`；抓包文件包含对话正文与脱敏后的凭据指纹，不要直接外发。
