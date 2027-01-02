# 二次修改版说明（Fork Notes）

本仓库是 [NextAgentX/qoder-trae-workbuddy-switch](https://github.com/NextAgentX/qoder-trae-workbuddy-switch) 的二次修改版（fork，维护仓库：`cadmin1/qoder-trae-workbuddy-switch`）。
原项目的功能、界面与文档归原作者所有；本仓库在原项目基础上做了下列修复与增强，仍沿用原许可（PolyForm Noncommercial 1.0.0，仅个人非商业使用）。

## 主要修改

### 1. WorkBuddy 登录态稳定（国内版 / 国际版）

- **OAuth 登录对齐官方客户端**：CN 登录域改为官方 `www.workbuddy.cn`；Global 登录 `platform=workbuddy-ai`；登录轮询 `/auth/state`、`/auth/token` 补齐官方 `X-Device-Token`、`X-Custom-Channel-Id`、`X-No-*` 头与客户端 UA。
- **图灵 `X-Device-Token` 桥接**：复用官方 `native/turing-sdk` N-API 模块生成设备令牌，覆盖登录、Token 刷新、签到三个官方风控场景；带缓存（4 分钟）与有界等待（登录/刷新 8s、签到 5s，异步不阻塞工作线程），应用启动即预热。
- **刷新渠道与 UA 统一**：两条刷新路径统一发送 `X-Auth-Refresh-Source: plugin`，CN / Global 均使用客户端统一 UA（`WorkBuddy/<ver> WorkBuddy/<ver> CLI/<cliVer>`）。
- **凭据代际判定**：凭据比较引入 JWT `iat`，避免误用旧 `refresh_token` 触发上游重用检测导致整族吊销。
- **会话头按账号隔离**：`X-Conversation-ID` 等会话头按 uid 派生，换号重试时不会跨账号共享同一会话标识。

### 2. 客户端排查与发现（含非默认安装位置）

程序不内嵌官方客户端的原生模块（图灵 SDK 依赖 Node/Electron 运行时，at-rest 解密依赖官方 Electron 绑定），而是通过子进程桥接复用本机客户端能力；同时加固了定位逻辑：

- 环境变量显式指定：`BUDDY_SWITCH_WORKBUDDY_CN_DIR`、`BUDDY_SWITCH_WORKBUDDY_AI_DIR`（兼容旧的 `BUDDY_SWITCH_WORKBUDDY_INSTALL_DIR`）。
- 运行进程路径、上次成功路径缓存、Windows 注册表 App Paths / Uninstall、标准安装目录。
- 各盘符根目录与两级常见子目录扫描（例如 `D:\WorkBuddyAI`、`D:\Apps\WorkBuddyAI`）。
- 版本化目录识别：CN `versions/<ver>/WorkBuddy-app.exe`、Global `versions/<ver>/WorkBuddyAI-app.exe`。
- 国内版 / 国际版同时安装时按 `product.json` 的区域字段严格过滤，避免互相误读版本与图灵配置。
- **无官方客户端时的备用运行时**：将官方 `turing-sdk` 目录（`index.cjs` + `build/Release/turing_sdk.node` + DLL）放到程序目录的 `runtime/turing-sdk/`，并把任意 Node.js 运行时放到 `runtime/node.exe`（或设置 `BUDDY_SWITCH_TURING_ADDON_DIR` / `BUDDY_SWITCH_TURING_NODE_EXE`），即可脱离官方客户端生成 `X-Device-Token`。已实测通过。

### 3. Trae 请求修复

- CN 聊天优先走 `agent/v3/create_agent_task`（`https://api5-normal.mchost.guru`，与官方 TNC 调度后的实际接入域一致），不再先请求已被端点级封禁的 `llm_utils_chat`。
- 出站头、版本号 / 版本码、设备画像（真实系统版本、CPU 虚拟化品牌、设备 ID 等）对齐官方 3.4.46 抓包；`x-ide-version-code=20261224`、`x-ide-version=3.4.46`。
- `4023 model config not found` 归为模型配置问题，不再误判为 429 限流而冷却账号。
- 旧 `llm_utils_chat` 仍保留兼容回退（用于 v3 不适用场景）。

### 4. 模型限流冷却对标上游解除时间

- CN `6023` 纳入模型级限流标记；解析结构化 `resetAt` 与文案 `reset at ... UTC+8`。
- 真实流量与探测回填统一：模型级冷却截止时间对齐上游声明的解除时刻（封顶 24h 防异常日期），界面冷却徽标按秒更新倒计时。

### 5. 模型探测仅显示真实模型编号

模型探测（限流探测）矩阵表头、模型选择列表、单元格提示、详情与 CSV 导出均只使用具体模型编号，不再混入友好名称。

### 6. 界面数据实时性

- 账号池状态：页面可见时 15s 轮询 + 窗口聚焦刷新；拉取失败保留上次快照。
- 限流台账：30s 静默轮询 + 聚焦刷新，失败保留旧数据。
- 模型探测卡：聚焦 / 可见性变化自动刷新。

### 7. 删除功能真正生效

- WorkBuddy / Trae / Qoder 回收站清空新增带错误返回的实现，写盘失败不再被吞掉；桌面命令与 WebUI 路由失败时向上报错。
- 网关请求日志清理失败如实返回错误；运行时日志清理先释放文件句柄，删除失败返回明细。
- 前端回收站增加删除条数二次核对，避免「提示已清空但实际上没删」。

### 8. 请求差异对比代理（排查工具）

`scripts/request-diff-proxy/` 提供本地 MITM 代理与逐字段 diff 脚本，可对比官方客户端与网关出站请求。仅用于本机排查，仓库中不包含任何真实凭据或抓包数据。

### 9. 程序内更新源与作者赞赏信息

- **更新源改为本仓库**：后端 `update.rs` 的 `GITHUB_OWNER`、前端 `lib/update.ts`、Tauri updater 端点与 `scripts/gen-update-json.sh` 默认坐标全部指向 `cadmin1/qoder-trae-workbuddy-switch`；设置页展示的项目地址与「检查更新」都查询本仓库 Releases。
- **无签名包的发布走手动下载**：本仓库只发布免签名可执行文件（无 `latest.json`），更新检查会返回 `manualDownload=true`，升级弹窗把「立即升级」改为「前往发布页下载」，避免走必然失败的签名自动安装。
- **移除原作者赞赏入口**：删除微信 / 支付宝收款码图片、爱发电主页链接、第三次启动自动弹出的打赏引导，以及升级弹窗里的「支持作者」收款码卡；改为侧栏 / 设置抽屉的「关于本程序」弹层，注明本程序为 `cadmin1` 基于 NextAgentX 原版的二次修改版，并提供本仓库与原版仓库链接（保留署名）。
- 构建门禁同步改为断言「程序内无赞赏/收款码残留 + 更新源指向 cadmin1 + 无签名包走发布页下载」。

### 10. 模型限流识别与跨区域降级修复（2027-01-02）

- **国际版「模型繁忙」（`14003`）不再误冷整号**：`14003` / `SWITCH_MODEL` 纳入模型级限流标记。此前 Global `{"code":14003,"msg":"too many requests","displayMsg":"模型繁忙，请换模型或稍后重试"}` 被判成**账号级** 429，把整个账号软冷却最长 15 分钟 —— 界面表现为「一个模型限流，账号池里整个账号都不可用、其余模型也被跳过」。
- **冷却对齐上游 `retry_after`**：`14003` 的响应体带 `"retry_policy":{"retry":true,"retry_after":30}`，现在解析为第三档冷却依据（结构化墙钟 > 文案声明 > `retry_after`），冷却 30 秒后按半开探针自动恢复，不再押 15 分钟。
- **跨区域降级支持全部三种入口**：此前 Anthropic（`/v1/messages`）与 Responses（`/v1/responses`，即 Codex）入口的跨作用域备选会被 `cross_scope_openai_only` 直接跳过 —— Codex 配了 `wb-cn` 备选却从不触发。现在 `RelayRequest` 携带回程协议（`RelayProtocol::Chat/Anthropic/Responses`），跨作用域降级成功后把目标的 OpenAI SSE **转回入口自己的协议**（复用入口同一份 `AnthropicSseStream` / `ResponsesSseStream` 转换器，custom 工具名单随请求透传），非流式入口在转换层聚合。
- **网关 401 先刷新再判死**：`AuthRejected`（含「Session has been revoked」）与 `SessionDead` 一样先尝试刷新凭证一次（内部先做本机持有者回捕）——「本机客户端刚轮换了令牌族」的场景可自动救回，不再直接把账号标成需重新登录；真被吊销的会话族仍会如实进入 `needs_relogin`。
- 说明：模型级冷却到期后由「半开 + 单探针」验证恢复是**设计行为**（防止整批请求同时撞同一堵墙）；全池都不可用时挑「最早解冻」的号强试一次也是兜底设计。本次修复消除的是「模型繁忙被误判成账号级限流」这个把好号整号冷却的根因。

### 11. 风控面补齐（2027-01-02，v8）

经账号对比（稳定号 = 官方客户端导入且有客户端在跑 / 常吊销号 = 应用内 OAuth 新增、无客户端），定位到四个可修复的风控点并落地：

- **防惊群间隔放大并加抖动**：`min_pick_gap_ms` 100ms → 2000ms；新增 `pick_gap_jitter_ms`（默认 2000）——每账号的间隔 = 2000 + hash(uid, used_seq) % 2001，「精确每 N 秒轮转」的固定节律被打散。
- **保活族刷新时间抖动**：`keepalive` / `trae_jwt_refresh` / `qoder_keepalive` 默认抖动 0 → 60 分钟（显式配置仍生效，不设强制地板）；此前所有账号每天 22:00±5 分钟精确刷新，「每天同一分钟」是典型的机器特征。
- **冷启动错峰**：本进程内每个账号首次出站请求前加 100~1500ms 随机延迟（`GatewayState::cold_start_delay_ms`），避免一个突发同时点亮所有账号。
- **无客户端后台行为流**（`behavior_flow` 模块 + 后台任务 `TaskKind::BehaviorFlow`）：为**带 refresh_token 且无客户端登录**的 OAuth 账号补充低频 `GET auth/state` 心跳（每账号每天 2~4 次，按 uid+日期哈希分散在 09:00~22:59），请求头对齐官方客户端（客户端 UA / `X-Custom-Channel-Id: unknown` / 图灵 `X-Device-Token`）。不触碰会话内容、不耗额度、失败静默；暂停/需重新登录的账号跳过；从官方客户端导入的账号跳过（不伪造第二客户端）。
- **请求日志页修复**（v7 bug）：日志在 store 里只在 `loadAll()` 时拉取，而 `RequestLog` 组件挂载时不读 —— 切页/重挂载时可能永远显示空。现在组件挂载即加载一次 + 30s 可见轮询 + `visibilitychange` 触发刷新。
- 说明：Trae 的 v5 端点 / TTNet 签名头（`x-helios` 等）/ TLS JA3 指纹仍未覆盖，无法在网关侧伪造；会话内容模式（单轮 vs 多轮对话）取决于调用方客户端。

### 12. WorkBuddy 聊天请求头对齐官方 CLI 抓包 + 自助抓包分析（2027-01-02，v9）

以 2027-01-02 对官方 5.14.3（CLI 2.191.1 / OpenAI SDK 7.39.0）`POST /v2/chat/completions` 的完整抓包为准（此前是按桌面端 axios 抓包推断，有多处不一致），网关出站改为与官方 CLI 逐项对齐：

- **身份头纠正**：`X-Client-Product: WorkBuddy`（原 `workbuddy-desktop`）、`X-Private-Data: false`（原 `true`）；恢复官方 CLI 必带的 `X-Agent-Core: agent-cli` / `X-Agent-Runtime: local-agent` / `X-Agent-Type: main` / `X-Feature-Module: task_local`；补 `X-Auth-Method: bearer` 与 `X-Userinfo`（base64(`{"uin":"<uid>","token_source":"bearer"}`)）；**移除**官方 chat 不发的 `X-Requested-With` / `X-CodeBuddy-Request` / `X-Product-Version`。
- **OpenAI SDK（stainless）特征头**：`X-Stainless-Arch/Lang/Os/Package-Version/Retry-Count/Runtime/Runtime-Version`（7.39.0 / Node v22.21.1 / 按平台映射）。
- **请求体 gzip**：chat 出站带 `Content-Encoding: gzip` 并实际压缩请求体（官方 1MB JSON → 约 250KB）；诊断转储仍存明文 body。core 新增 `flate2` 依赖。
- **聊天请求补图灵令牌**：官方 chat 抓包恒带 `x-device-token`；`chat_stream_with` 现在读缓存 + 后台预热注入（不阻塞请求，冷启动首条可能缺，fail-open）。
- **追踪头族补全**：`x-b3-spanid` 改为每次请求独立随机 16 hex（原为截断 message_id —— 官方 x-request-id 是 UUIDv7，前 16 位是时间戳，会露出机器痕迹）；新增 `x-b3-parentspanid`（同轮稳定）、`traceparent`、`b3`、`baggage`（`workbuddy.prompt_request_id` / `client_send_time` / `codebuddy.session_id` 等）；ID 形态对齐：会话 id = UUIDv4 带连字符，请求 / 轮 id = UUIDv7 形态 32 hex 无连字符。
- **自助抓包分析工具**（`scripts/request-diff-proxy/`）：
  - `capture-session.mjs`：一条命令完成官方客户端抓包 —— 自动备份并临时关闭 `~/.workbuddy/failover.json` 的 `capabilities.chatPreselect`（否则对话流无视系统代理直连钉死 IP）、起 MITM 代理、设系统代理并通知，退出（Ctrl+C / 到点）自动还原；`--trust-ca` 可在新机器自动信任本地 CA。
  - `proxy.mjs`：新增请求体 `gzip/deflate/br` 自动解压与 `--max-body` / `--max-response` 上限（此前 gzip 请求体只能按乱码截断）。
  - `analyze.mjs`：对比官方抓包与网关 `net_dump`（`BUDDY_SWITCH_NET_DUMP=1` 开启，`~/.buddy-switch/net_dumps/`），输出缺失 / 多余 / 取值不同的请求头、动态头有无、请求体缺失字段、消息与工具结构差异；支持 `--out report.md` / `--json`。
  - 文档：`scripts/request-diff-proxy/README.md` 重写为自助排查手册（含抓不到对话流 / ECONNREFUSED / 证书错误等常见问题）。

## 构建与产物

- 编译踩坑记录（Windows / MSVC / vendored OpenSSL / GitHub Actions / 测试隔离等）见 [docs/FORK-BUILD-NOTES.md](FORK-BUILD-NOTES.md)。
- 通过 GitHub Actions 的 `fork-build` 工作流在 Windows（MSVC）上构建 release 可执行文件。
- 发布资产（GitHub Releases）：
  - `buddy-switch-rust.exe` — 桌面应用本体（前端已嵌入）
  - `buddy-switch-win32-x64.exe` — CLI / server 二进制

## 测试与验证记录

- `cargo test -p buddy-switch-gateway --lib`：1144 通过 / 0 失败
- `cargo test -p buddy-switch-core --lib`（相关模块）：通过
- 前端：`tsc --noEmit` 0 错误；`test:unit` 通过；`check:*` 门禁通过；`vite build` 成功
- 真实上游冒烟（使用本机账号只读验证）：
  - WorkBuddy 国内版 / 国际版聊天均返回 HTTP 200 SSE
  - Trae `create_agent_task` 多模型验证返回真实文本回复
  - 图灵设备令牌：CN / Global 均可生成（官方客户端模式与独立 Node 运行时模式）

## 使用与合规

- 仅限个人非商业使用，不得商用、转售或共享额度。
- 使用前请阅读 [免责声明](policies/DISCLAIMER.md) 与 [许可说明](policies/LICENSING.md)。
- 本仓库不包含任何账号 Token、Cookie、抓包或本机日志等敏感信息。
