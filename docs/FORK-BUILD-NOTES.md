# 二次修改版构建踩坑记录（Windows / CI）

本文记录把本仓库做成可运行成品时实际踩过的坑与对应解法，方便后续在本机或 GitHub Actions 复现构建。
所有命令均针对 **Windows x64 + Rust MSVC 工具链**；Linux / macOS 打包流程沿用上游 `build.yml`，不在此重复。

## 1. 构建产物的两个二进制分别是什么

| 产物 | Cargo 包 | 说明 |
| --- | --- | --- |
| `buddy-switch-rust.exe` | `buddy-switch-rust`（`src-tauri`） | Tauri 桌面应用，前端 `dist/` 在编译期嵌入 |
| `buddy-switch-win32-x64.exe` | `buddy-switch-server`（bin 名 `buddy-switch`） | CLI / 本地 WebUI 服务端，同样内嵌前端 |

- **server 的二进制名不是包名**：`crates/buddy-switch-server/Cargo.toml` 里 `[[bin]] name = "buddy-switch"`，所以 `cargo build -p buddy-switch-server` 产出的是 `target/release/buddy-switch.exe`，不是 `buddy-switch-server.exe`。CI 里复制错名字会直接「找不到文件」。
- **server 必须先于桌面端构建**：`buddy-switch-server` 用 `rust-embed` 在编译期把 `../../dist/` 嵌进去，前端没先 `npm run build` 会嵌入旧产物或空目录。

## 2. 本地 MSVC / MinGW 构建：OpenSSL（vendored）是最大坑

`buddy-switch-core` 的 dev 依赖 `buddy-switch-vault` 依赖 SQLCipher / OpenSSL（vendored，需要 Perl 驱动 `Configure` 现场编译）。

踩过的坑：

1. **Git Bash 自带 Perl 缺 DLL / 模块**
   - `perl` 能跑但 `Configure` 报缺 `Locale::Maketext::Simple`、`Params::Check` 等模块，或直接因缺 msys DLL 退出。
   - 解决：使用 MSYS2 的 perl 包（`tools/msysperl`），并把 `msys-2.0.dll` 等约 73 个 DLL 一并放到 perl 同目录；同时需要 `sh.exe`。
2. **Strawberry Perl（MSWin32 原生）不兼容 OpenSSL Configure**
   - 原生 Windows Perl 会把 `/` 路径处理成 `C:/...` 之外的形态，`Configure` 里的 shell 片段跑不通。
   - 结论：本地优先用 MSYS2 Perl；GitHub Actions 的 `windows-latest` 上则相反，用镜像预装的 Strawberry Perl 即可，但**必须用绝对路径指定**（见 §3）。
3. **MSYS 路径被自动转换成 `/C/...`**
   - `make` / `ar` / `ranlib` 收到 `/c/...` 形式路径会报 `No such file`。
   - 解决：在 `PATH` 最前放一层包装脚本（`tools/bin/{make,ar,ranlib}`），把参数里的 POSIX 路径转回 Windows 路径再调用真实工具。
4. **编译慢**
   - OpenSSL 有 400+ 个 `.o`，单线程编译要十几分钟。
   - 解决：`MAKEFLAGS=-j16` 并行后本地约 2.5 分钟；但整体仍不如直接用 GitHub Actions 的 MSVC 缓存快。
5. **本地测试不想编 SQLCipher**
   - 只跑 `buddy-switch-core --lib` 单测时，可临时把 `Cargo.toml` 里的 `buddy-switch-vault = { path = "../buddy-switch-vault" }` 注释掉（测完务必还原，并 `git checkout -- Cargo.lock`）。

本地工具链参考位置：`C:\bwtools\{cargo,rustup,mingw64}`；运行 cargo 前设置：

```bash
CARGO_HOME=C:\bwtools\cargo
RUSTUP_HOME=C:\bwtools\rustup
PATH=C:\bwtools\cargo\bin;C:\bwtools\mingw64\bin;%PATH%
```

## 3. GitHub Actions（fork-build.yml）踩坑

本仓库用精简的 `.github/workflows/fork-build.yml`：`windows-latest` + MSVC + `Swatinem/rust-cache`，不签名、不打 NSIS，只产出两个裸 exe。

1. **workflow 必须先在默认分支 `main` 上存在**
   - 只推到特性分支时，`POST /actions/workflows/<file>/dispatches` 会 404（workflow 未注册）。
   - 解决：先把 workflow 文件合入/推到 `main`，再对目标分支 dispatch。
2. **`GITHUB_PATH` 不能用 POSIX 路径**
   - 在 `shell: bash` 里 `echo /c/foo >> $GITHUB_PATH` 不生效，后续步骤找不到工具。
   - 解决：写 Windows 路径（`cygpath -w` 转换后再写入）。
3. **新版 `windows-latest` 不保证 Strawberry Perl 在 PATH 里**
   - 镜像里有（choco 安装），但 `command -v perl` 可能命中 Git 自带 Perl，随后 `Configure` 因缺模块失败。
   - 解决：在 workflow 里显式探测 `C:\Strawberry\perl\bin\perl.exe`（或 choco 目录），把**绝对路径**写入环境变量 `OPENSSL_SRC_PERL`，不要赌 PATH。
4. **server 产物名写错**
   - 见 §1：要 `cp target/release/buddy-switch.exe dist-bin/buddy-switch-win32-x64.exe`。
5. **`npm run build` 的门禁链很长**
   - 包含 `tsc` + 12 个 `check:*` 脚本 + `test:unit` + `vite build`；CI 上任意一条红都会挡住构建。
   - 改完界面/文案后本地先单独跑 `node scripts/check-scope-registry.cjs` 与 `node node_modules/typescript/bin/tsc --noEmit`，比等 CI 快得多。
6. **版本号与内置版本说明的顺序**
   - `fork-build.yml` 先 `node scripts/stamp-version.mjs` 更新版本号，再 `node scripts/gen-release-notes.mjs --json src/data/release-notes.json`，然后才 `npm run build`。
   - 顺序反了会触发门禁「内置说明版本必须等于当前应用版本」。
7. **版本号格式**
   - 打包版本号形如 `<YYYY>.<M>.<DHHMM>`（2027 起 `<YYYY>.<M><DD>.<HHMM>`），必须严格单调递增，否则客户端会把新版本判成「已是最新」。
8. **轮询 CI 时别抓错 run**
   - 列表接口默认按时间倒序，但 `workflow_dispatch` 后要等几秒才出现新 run；应先记录 dispatch 前最大 run id，只认更大的那个，并固定 run id 轮询。

## 4. 前端构建与门禁相关

1. **沙箱环境里 `npm run build` 可能被「批量删除护栏」拦截**
   - `vite build` 会清空 `dist/assets` 下上百个旧文件，本地受控环境可能直接失败。
   - 验证打包可用全新输出目录：`node node_modules/vite/bin/vite.js build --outDir dist-verify`。
2. **`npx tsc` 可能因 npm 自身损坏失败**
   - 本机曾出现 `npx` 报 `Cannot find module './cache/policy.js'`。
   - 直接绕过 npm：`node node_modules/typescript/bin/tsc --noEmit`、`node scripts/run-vitest.mjs run`。
3. **不要随意删 `check-scope-registry.cjs` 里的规则**
   - 这些规则钉的是真实回归（例如「下载只能由 `startInstall` 触发」「回收站删除要报错」）。改功能时应同步改断言语义，而不是删规则。
   - 例：二次修改版移除原作者赞赏后，把「支持卡必须摆收款码」的规则替换为「无赞赏/收款码残留 + 更新源指向 `cadmin1` + 无签名包走发布页下载」。

## 5. 测试相关（很重要，曾导致真实登录态失效）

1. **`cargo test` 会写真实 `~/.workbuddy` 凭据（已修）**
   - 宿主环境注入了 `WORKBUDDY_CONFIG_DIR=C:\Users\Admin\.workbuddy`，优先级高于测试用的 `BUDDY_SWITCH_HOME` 覆盖，导致 `auth_file` 单元测试把测试数据写进真实登录态目录，客户端检测到凭据变化后登出。
   - 修复：`auth_file::config_root_for` 在 `#[cfg(test)]` 下，若 `home_override_dir()` 存在且 `WORKBUDDY_CONFIG_DIR` 指向覆盖 home 之外则忽略宿主变量；并补了回归测试。
   - 纪律：**跑任何测试前确认测试使用隔离 home**，不要在有真实登录态的机器上裸跑会触碰 `~/.workbuddy` 的测试。
2. **测试环境里同名进程干扰**
   - `process.rs` 的进程快照测试会受本机真实运行的同名 exe 影响（如 `HookDemo_x64.exe` 有活跃实例），测试里已跳过同名活跃 sibling 场景。
3. **两份真实凭据的机器上不要并行跑会写 auth 的测试**
   - 单测默认并行；涉及环境变量 / 文件覆盖的用例统一走 `HomeOverrideGuard`（内部持锁），不要自己再手动取锁，否则自死锁。

## 6. 其它小坑

- **Git 推送被系统代理拦截**：抓包代理开启时系统代理指向本地 MITM，git 的 OpenSSL 后端不信任自签 CA。可 `git -c http.sslCAInfo=/mingw64/etc/ssl/certs/ca-bundle.crt push`，用完恢复系统代理并删除根证书库里的测试 CA。
- **bash heredoc 写 Python 脚本易被引号/反引号截断**：在 Windows Git Bash 下多行脚本建议用写文件工具生成再 `python tools/xxx.py` 执行。
- **`git push` 后同步默认分支**：fork 的开发分支是 `fix/cn-login-403-fallback-delete`，GitHub 默认分支是 `main`；发版后需 `git push fork HEAD:main`，并更新 Release 资产与说明。
