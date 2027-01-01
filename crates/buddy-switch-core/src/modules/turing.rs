//! 腾讯图灵设备风控 `X-Device-Token` 桥接（复用本机官方 WorkBuddy 自带的图灵原生模块）。
//!
//! ## 为什么做这个
//!
//! 对官方 WorkBuddy 5.14.2 客户端源码（`wb_src/main/device-token.js`）核对发现，官方把
//! `X-Device-Token`（图灵安全 SDK 设备令牌）挂在三个特定场景上：
//! - 签到（`/billing/meter/(daily-checkin|checkin-activity-status)`）
//! - Token 刷新（`/auth/token/refresh`）
//! - 发 Token（`/auth/token`）
//!
//! 网关此前完全不携带 `X-Device-Token` 去刷新和签到 —— 上游风控看到的是「无设备令牌、
//! 行为像脚本来源」的请求，与某号被反复判 stale / 吊销高度相关。
//!
//! ## 复用方式（子进程桥接，不逆向算法）
//!
//! 用官方客户端自带的 `WorkBuddy-app.exe`（`ELECTRON_RUN_AS_NODE=1`）加载官方
//! `app.asar.unpacked/native/turing-sdk` N-API 模块，调 `configure` + `fetchDeviceToken`
//! 取真实令牌（与仓库既有 `at_rest` 用官方二进制解密 at-rest 信封同一范式）。
//!
//! ## 缓存与等待语义（对齐官方 `TuringSdkService`）
//!
//! 官方 `TuringSdkService` 缓存命中直接用（约 5 分钟刷新一次），强风控场景
//! （登录换票 / 刷新 / 签到）用 `composeDeviceRiskWithin(3~5s)` 有界等待令牌：
//! - 命中内存缓存（TTL 4 分钟）⇒ 立即返回 `Some(token)`（微秒级）；
//! - 普通场景 `cached_device_token_or_prefetch` 缓存未命中立即返回 `None` 并后台预热；
//! - 登录 / 刷新 / 签到走 `device_token_wait(_async)`：未命中时触发单飞预热并最多等待
//!   `timeout`（覆盖 Electron 子进程冷拉 4~7s），拿到即带 `X-Device-Token`；超时仍拿不到
//!   则返回 `None` 降级放行（与官方超时后省略该头一致）；
//! - 子进程超时 30s 强杀回收，绝不遗留僵尸进程；非 Windows / 找不到官方客户端 ⇒ 静默跳过。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::modules::region::Region;

/// 缓存有效期：官方每 5 分钟刷新一次，这里取 4 分钟留 1 分钟安全余量。
const CACHE_TTL_SECS: u64 = 4 * 60;
/// 子进程最长允许存活时间（实测冷拉约 6s，放宽到 15s 兜底）。
const CHILD_TIMEOUT_SECS: u64 = 30;

struct CachedToken {
    token: String,
    at: Instant,
}

fn cache() -> &'static Mutex<HashMap<Region, CachedToken>> {
    static C: OnceLock<Mutex<HashMap<Region, CachedToken>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn pending() -> &'static Mutex<HashSet<String>> {
    static P: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(HashSet::new()))
}

/// 与官方 `classifyDeviceTokenTimeoutScenario` 对齐：只有这三个场景才带 `X-Device-Token`。
pub fn needs_device_token_path(path: &str) -> bool {
    let p = path.trim_end_matches('/');
    p.ends_with("/auth/token/refresh")
        || p.ends_with("/auth/token")
        || p.ends_with("/auth/token/wxide")
        || p.ends_with("/billing/meter/daily-checkin")
        || p.ends_with("/billing/meter/checkin-activity-status")
}

/// 只读缓存（无副作用，供测试与直接读取用）。
pub fn cached_device_token(region: Region) -> Option<String> {
    cache()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&region)
        .filter(|c| c.at.elapsed() < Duration::from_secs(CACHE_TTL_SECS))
        .map(|c| c.token.clone())
        .filter(|t| !t.is_empty())
}

/// 非阻塞获取设备 token：有新鲜缓存立即返回；没有缓存立即返回 None 并触发一次后台拉取。
pub fn cached_device_token_or_prefetch(region: Region) -> Option<String> {
    if let Some(t) = cached_device_token(region) {
        return Some(t);
    }
    prewarm_async(region);
    None
}

/// 后台预热一次设备 token（单飞：已有预热在跑时不重复起子进程）。
///
/// 供应用启动 / 发起登录时调用：图灵原生模块由 Electron 子进程加载，冷拉约 4~5 秒；
/// 提前预热后，登录轮询 `/auth/token`、刷新、签到时缓存已就绪，可直接带上
/// `X-Device-Token`（对齐官方 `deviceTokenPresent=true`）。
pub fn prewarm_async(region: Region) {
    if cfg!(not(target_os = "windows")) {
        return;
    }
    if cached_device_token(region).is_some() {
        return;
    }
    let key = format!("{}", region.as_str());
    {
        let mut guard = pending().lock().unwrap_or_else(|p| p.into_inner());
        if !guard.insert(key.clone()) {
            return;
        }
    }
    let spawned = std::thread::Builder::new()
        .name(format!("turing-prefetch-{}", region.as_str()))
        .spawn(move || {
            let result = fetch_token_sync(region);
            {
                let mut guard = pending().lock().unwrap_or_else(|p| p.into_inner());
                guard.remove(&key);
            }
            if let Some(token) = result.filter(|t| !t.is_empty()) {
                cache().lock().unwrap_or_else(|p| p.into_inner()).insert(
                    region,
                    CachedToken {
                        token,
                        at: Instant::now(),
                    },
                );
            }
        });
    if spawned.is_err() {
        pending()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&format!("{}", region.as_str()));
    }
}

/// async 版本的有界等待：把阻塞等待放进 blocking 线程池，避免占用 tokio 工作线程
/// 影响同进程内其他并发请求（登录轮询 / 刷新 / 签到都在 async 上下文中调用）。
pub async fn device_token_wait_async(
    region: Region,
    timeout: std::time::Duration,
) -> Option<String> {
    if let Some(token) = cached_device_token(region) {
        return Some(token);
    }
    tokio::task::spawn_blocking(move || device_token_wait(region, timeout))
        .await
        .ok()
        .flatten()
}

/// 有界等待设备 token：缓存命中立即返回；未命中触发（或等待进行中的）后台拉取，
/// 最多等待 `timeout`。对齐官方 `composeDeviceRiskWithin(5e3)`：登录换票 / 刷新
/// 这类强风控场景官方会等几秒带上 `X-Device-Token`，而不是空手发请求。
pub fn device_token_wait(region: Region, timeout: std::time::Duration) -> Option<String> {
    if cfg!(not(target_os = "windows")) {
        return None;
    }
    if let Some(t) = cached_device_token(region) {
        return Some(t);
    }
    prewarm_async(region);
    let deadline = Instant::now() + timeout;
    loop {
        std::thread::sleep(std::time::Duration::from_millis(80));
        if let Some(t) = cached_device_token(region) {
            return Some(t);
        }
        if Instant::now() >= deadline {
            return None;
        }
    }
}

/// 主动预拉一次（供后台任务在首次刷新/签到前调用；返回是否拿到了可用缓存）。
pub fn prewarm(region: Region) -> bool {
    if cfg!(not(target_os = "windows")) {
        return false;
    }
    if let Some(token) = fetch_token_sync(region).filter(|t| !t.is_empty()) {
        cache().lock().unwrap_or_else(|p| p.into_inner()).insert(
            region,
            CachedToken {
                token,
                at: Instant::now(),
            },
        );
        return true;
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TuringProductConfig {
    channel_id: u32,
    product_name: String,
    product_version: String,
}

fn parse_product_config(text: &str) -> Option<TuringProductConfig> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let channel = v.get("config")?.get("turingSdk")?.get("channelId")?.as_u64()? as u32;
    if channel == 0 || channel > i32::MAX as u32 {
        return None;
    }
    let name = v
        .get("applicationName")
        .or_else(|| v.get("productName"))
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("WorkBuddy")
        .to_string();
    let ver = v
        .get("genieVersion")
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some(TuringProductConfig {
        channel_id: channel,
        product_name: name,
        product_version: ver.unwrap_or_default(),
    })
}

/// 独立运行时（可选，不依赖官方客户端）：
/// - 把官方 `native/turing-sdk`（`index.cjs` + `build/Release/turing_sdk.node` +
///   `TuringShieldSDK.dll`）复制到本程序目录的 `runtime/turing-sdk/`；
/// - 把任意 Node.js 运行时（`node.exe`）放到 `runtime/node.exe`（或 PATH 中）；
/// 程序会优先使用这套运行时生成 `X-Device-Token`，无需安装官方客户端。
/// 也可用环境变量 `BUDDY_SWITCH_TURING_ADDON_DIR` / `BUDDY_SWITCH_TURING_NODE_EXE`
/// 显式指定。
const ENV_TURING_ADDON_DIR: &str = "BUDDY_SWITCH_TURING_ADDON_DIR";
/// 独立运行时的 Node 可执行文件覆盖（默认查找 `runtime/node.exe` 与 PATH）。
const ENV_TURING_NODE_EXE: &str = "BUDDY_SWITCH_TURING_NODE_EXE";
/// 官方产品配置里的图灵渠道号（从已安装客户端的 `cli/product.json` 实测）。
const TURING_CHANNEL_CN: u32 = 109144;
/// 国际版渠道号（`D:\WorkBuddyAI\...\cli\product.json` 实测）。
const TURING_CHANNEL_GLOBAL: u32 = 400111;

fn default_turing_config(region: Region) -> TuringProductConfig {
    let (channel_id, product_name, product_version) = match region {
        Region::Cn => (
            TURING_CHANNEL_CN,
            "WorkBuddy",
            crate::modules::identity::CN_FALLBACK_CLIENT_VERSION,
        ),
        Region::Global => (
            TURING_CHANNEL_GLOBAL,
            "workbuddy-ai",
            crate::modules::identity::GLOBAL_FALLBACK_CLIENT_VERSION,
        ),
    };
    TuringProductConfig {
        channel_id,
        product_name: product_name.to_string(),
        product_version: product_version.to_string(),
    }
}

fn runtime_base_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if !dir.as_os_str().is_empty() {
                dirs.push(dir.to_path_buf());
            }
        }
    }
    let store = crate::modules::config::store_dir();
    if !dirs.iter().any(|d| d == &store) {
        dirs.push(store);
    }
    dirs
}

/// 查找独立的图灵运行时（官方客户端未安装时的备用通道）。
fn locate_standalone_runtime(region: Region) -> Option<(PathBuf, PathBuf, TuringProductConfig)> {
    let mut addon_candidates: Vec<PathBuf> = Vec::new();
    if let Ok(v) = std::env::var(ENV_TURING_ADDON_DIR) {
        let raw = v.trim();
        if !raw.is_empty() {
            addon_candidates.push(PathBuf::from(raw));
        }
    }
    for base in runtime_base_dirs() {
        addon_candidates.push(base.join("runtime").join("turing-sdk"));
        addon_candidates.push(base.join("turing-sdk"));
    }
    let addon_dir = addon_candidates
        .into_iter()
        .find(|d| d.join("index.cjs").is_file())?;

    let mut node_candidates: Vec<PathBuf> = Vec::new();
    if let Ok(v) = std::env::var(ENV_TURING_NODE_EXE) {
        let raw = v.trim();
        if !raw.is_empty() {
            node_candidates.push(PathBuf::from(raw));
        }
    }
    for base in runtime_base_dirs() {
        node_candidates.push(base.join("runtime").join("node.exe"));
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            node_candidates.push(dir.join("node.exe"));
        }
    }
    let runtime_exe = node_candidates.into_iter().find(|p| p.is_file())?;
    Some((runtime_exe, addon_dir, default_turing_config(region)))
}

fn preferred_app_exe_names(region: Region) -> &'static [&'static str] {
    match region {
        Region::Cn => &["WorkBuddy-app.exe", "CodeBuddy-app.exe"],
        Region::Global => &[
            "WorkBuddyAI-app.exe",
            "WorkBuddy-app.exe",
            "CodeBuddyAI-app.exe",
        ],
    }
}

fn version_tuple(version: &str) -> (u64, u64, u64) {
    let mut parts = version.trim().split('.');
    let major = parts.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    (major, minor, patch)
}

/// 汇总所有可能的 `cli/product.json` 路径：已解析 exe 的祖先目录 +
/// [`crate::modules::process::workbuddy_install_roots_for`]（环境变量覆盖、
/// 缓存、标准目录、盘符根扫描）。
fn product_json_candidates(region: Region) -> Vec<PathBuf> {
    const REL: &str = "resources/app.asar.unpacked/cli/product.json";
    let mut roots: Vec<PathBuf> = Vec::new();
    let exe = crate::modules::auth_file::workbuddy_app_path_for(region);
    if let Some(parent) = exe.parent() {
        if !parent.as_os_str().is_empty() {
            roots.push(parent.to_path_buf());
        }
        let version_like = parent
            .file_name()
            .map(|n| {
                n.to_string_lossy()
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_digit())
            })
            .unwrap_or(false);
        if version_like {
            if let Some(root) = parent.parent() {
                roots.push(root.to_path_buf());
            }
        }
    }
    for r in crate::modules::process::workbuddy_install_roots_for(region) {
        roots.push(r);
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    for root in roots {
        let direct = root.join(REL);
        if direct.is_file() && !candidates.iter().any(|x| x == &direct) {
            candidates.push(direct);
        }
        if let Ok(rd) = std::fs::read_dir(root.join("versions")) {
            for entry in rd.flatten() {
                let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
                if !is_dir {
                    continue;
                }
                let p = entry.path().join(REL);
                if p.is_file() && !candidates.iter().any(|x| x == &p) {
                    candidates.push(p);
                }
            }
        }
    }
    candidates
}

fn locate_client_materials(region: Region) -> Option<(PathBuf, PathBuf, TuringProductConfig)> {
    let candidates = product_json_candidates(region);
    let mut best: Option<((u64, u64, u64), PathBuf, TuringProductConfig)> = None;
    for path in candidates {
        let Some(text) = std::fs::read_to_string(&path).ok() else {
            continue;
        };
        // 国内版与国际版可同时安装：按 product.json 的 region 字段过滤，避免
        // Global 误选 CN 的配置（或反之）导致 channelId / 版本错配。
        if let Some(detected) = crate::modules::identity::detect_product_region(&text) {
            if detected != region {
                continue;
            }
        }
        let Some(mut cfg) = parse_product_config(&text) else {
            continue;
        };
        if cfg.product_version.is_empty() {
            if let Some(version_dir) = path.ancestors().nth(4) {
                cfg.product_version = version_dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
            }
        }
        let tuple = version_tuple(&cfg.product_version);
        if best
            .as_ref()
            .map(|(cur, _, _)| tuple > *cur)
            .unwrap_or(true)
        {
            best = Some((tuple, path, cfg));
        }
    }
    let (_, cfg_path, cfg) = best?;

    let unpacked_root = cfg_path.parent()?.parent()?.to_path_buf(); // app.asar.unpacked
    let addon_dir = unpacked_root.join("native").join("turing-sdk");
    if !addon_dir.join("index.cjs").is_file() {
        return None;
    }
    let version_dir = unpacked_root.parent()?.parent()?.to_path_buf();
    let app_exe = preferred_app_exe_names(region)
        .iter()
        .map(|name| version_dir.join(name))
        .find(|p| p.is_file())?;
    Some((app_exe, addon_dir, cfg))
}

fn helper_js_path() -> PathBuf {
    crate::modules::config::store_dir().join("turing-helper.js")
}

const HELPER_JS: &str = r#"'use strict';
const fs = require('node:fs');
const args = process.argv.slice(2);
const outFile = args[4];
async function main() {
    const b = require(args[0]);
    if (!b.isSupported()) {
        fs.writeFileSync(outFile, JSON.stringify({ err: String(b.getLoadError ? b.getLoadError() : 'unsupported') }));
        return;
    }
    b.configure(Number(args[1]), args[2], args[3]);
    const token = await b.fetchDeviceToken({
        usingCachedMessage: false,
        includesOutdatedMessage: false,
        includesDeviceInfo: true,
        timeoutMs: 20000,
    });
    fs.writeFileSync(outFile, JSON.stringify({ token: String(token || '').trim() }));
}
main().then(() => process.exit(0)).catch((e) => {
    try { fs.writeFileSync(outFile, JSON.stringify({ err: String((e && e.stack) || e) })); } catch (_) {}
    process.exit(1);
});
"#;

fn fetch_token_sync(region: Region) -> Option<String> {
    if cfg!(not(target_os = "windows")) {
        return None;
    }
    let Some((app_exe, addon_dir, cfg)) =
        locate_standalone_runtime(region).or_else(|| locate_client_materials(region))
    else {
        eprintln!(
            "[turing] 未找到可用运行时（{region:?}）：可安装官方客户端（支持非默认目录，或设置 BUDDY_SWITCH_WORKBUDDY_CN_DIR / BUDDY_SWITCH_WORKBUDDY_AI_DIR），\
             或将 turing-sdk 与 node.exe 放入程序目录的 runtime/ 下"
        );
        return None;
    };
    let helper = helper_js_path();
    let out_file = crate::modules::config::store_dir()
        .join(format!("turing-token-{}.json", if region == Region::Cn { "cn" } else { "global" }));
    if let Some(parent) = helper.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::remove_file(&out_file);
    if let Err(e) = std::fs::write(&helper, HELPER_JS) {
        eprintln!("[turing] write helper failed: {e}");
        return None;
    }

    let mut cmd = std::process::Command::new(&app_exe);
    cmd.env("ELECTRON_RUN_AS_NODE", "1")
        .arg(&helper)
        .arg(&addon_dir)
        .arg(cfg.channel_id.to_string())
        .arg(&cfg.product_name)
        .arg(&cfg.product_version)
        .arg(&out_file)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // 防止桌面进程带出的 console 窗口。
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[turing] spawn failed: {e}");
            return None;
        }
    };

    let deadline = Instant::now() + Duration::from_secs(CHILD_TIMEOUT_SECS);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    eprintln!("[turing] helper exited non-success: {status}");
                }
                break;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    eprintln!("[turing] helper timed out, killing child");
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = std::fs::remove_file(&out_file);
                    return None;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => {
                eprintln!("[turing] try_wait error: {e}");
                let _ = child.kill();
                return None;
            }
        }
    }
    let text = std::fs::read_to_string(&out_file).ok();
    let _ = std::fs::remove_file(&out_file);
    let text = text?;
    let value: serde_json::Value = serde_json::from_str(text.trim()).ok()?;
    if let Some(err) = value.get("err").and_then(|t| t.as_str()) {
        eprintln!("[turing] helper error: {err}");
    }
    value
        .get("token")
        .and_then(|t| t.as_str())
        .map(str::trim)
        .filter(|t| t.len() > 32)
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_token_url_scope_matches_official_three_scenarios() {
        assert!(needs_device_token_path("/v2/plugin/auth/token/refresh"));
        assert!(needs_device_token_path("https://www.workbuddy.cn/v2/plugin/auth/token"));
        assert!(needs_device_token_path("https://www.workbuddy.cn/billing/meter/daily-checkin"));
        assert!(needs_device_token_path("/billing/meter/checkin-activity-status"));
        assert!(!needs_device_token_path("/v2/chat/completions"));
        assert!(!needs_device_token_path("/billing/meter/get-credit"));
    }

    #[test]
    fn parse_product_config_reads_channel_and_version() {
        let text = r#"{"applicationName":"WorkBuddy","genieVersion":"5.14.2","config":{"turingSdk":{"channelId":109144}}}"#;
        let cfg = parse_product_config(text).expect("valid turing config");
        assert_eq!(cfg.channel_id, 109144);
        assert_eq!(cfg.product_name, "WorkBuddy");
        assert_eq!(cfg.product_version, "5.14.2");
        assert!(parse_product_config(r#"{"config":{}}"#).is_none());
        assert!(parse_product_config(r#"{"config":{"turingSdk":{"channelId":0}}}"#).is_none());
    }

    #[test]
    fn non_installed_cache_read_returns_none_without_side_effects() {
        assert!(cached_device_token(Region::Global).is_none());
    }

    #[test]
    fn standalone_defaults_match_official_product_configs() {
        let cn = default_turing_config(Region::Cn);
        assert_eq!(cn.channel_id, 109144);
        assert_eq!(cn.product_name, "WorkBuddy");
        assert_eq!(cn.product_version, "5.14.2");
        let global = default_turing_config(Region::Global);
        assert_eq!(global.channel_id, 400111);
        assert_eq!(global.product_name, "workbuddy-ai");
        assert_eq!(global.product_version, "5.13.4");
    }
}
