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

fn locate_client_materials(region: Region) -> Option<(PathBuf, PathBuf, TuringProductConfig)> {
    let exe = crate::modules::auth_file::workbuddy_app_path_for(region);
    let exe_dir = exe.parent()?.to_path_buf();
    let rel_cfg = PathBuf::from("resources/app.asar.unpacked/cli/product.json");

    let mut candidates: Vec<PathBuf> = Vec::new();
    // 1) exe 本身就在版本目录（versions/<ver>/WorkBuddy-app.exe）
    let direct = exe_dir.join(&rel_cfg);
    if direct.is_file() {
        candidates.push(direct);
    }
    // 2) exe 在根启动器（.../WorkBuddy/WorkBuddy.exe）⇒ 扫 .../WorkBuddy/versions/*
    candidates.extend(scan_versions_for_product_json(&exe_dir));
    // 3) exe 在 versions/<ver>，但也顺带扫其父级（install root）versions/* 兜底
    if let Some(parent) = exe_dir.parent() {
        candidates.extend(scan_versions_for_product_json(parent));
    }
    // 4) 环境变量显式指定的安装目录
    if let Ok(dir) = std::env::var("BUDDY_SWITCH_WORKBUDDY_INSTALL_DIR") {
        let base = PathBuf::from(dir.trim());
        let direct_env = base.join(&rel_cfg);
        if direct_env.is_file() {
            candidates.insert(0, direct_env);
        }
        candidates.extend(scan_versions_for_product_json(&base));
    }

    let cfg_path = candidates.into_iter().next()?;
    let text = std::fs::read_to_string(&cfg_path).ok()?;
    let mut cfg = parse_product_config(&text)?;

    let unpacked_root = cfg_path.parent()?.parent()?.to_path_buf(); // app.asar.unpacked
    let version_dir = unpacked_root
        .parent() // resources
        .and_then(|p| p.parent()) // versions/<ver>
        .map(PathBuf::from)?;
    if cfg.product_version.is_empty() {
        cfg.product_version = version_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "5.14.2".to_string());
    }
    let addon_dir = unpacked_root.join("native").join("turing-sdk");
    let preferred_exe = if region == Region::Global {
        "WorkBuddyAI-app.exe"
    } else {
        "WorkBuddy-app.exe"
    };
    let version_exe = version_dir.join(preferred_exe);
    // 必须用版本目录内的真实 Electron 主程序（WorkBuddy-app.exe）；根目录启动器 WorkBuddy.exe
    // 是壳程序，ELECTRON_RUN_AS_NODE 模式下不会按 Node 脚本执行。
    let app_exe = if version_exe.is_file() {
        version_exe
    } else if exe.is_file() && exe.file_name().map(|n| n.to_string_lossy().contains("app")).unwrap_or(false) {
        exe
    } else {
        return None;
    };
    if !addon_dir.join("index.cjs").is_file() {
        return None;
    }
    Some((app_exe, addon_dir, cfg))
}

fn scan_versions_for_product_json(install_root: &std::path::Path) -> Vec<PathBuf> {
    let mut found: Vec<(u64, PathBuf)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(install_root.join("versions")) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name.to_ascii_lowercase().contains("stub") {
                continue;
            }
            let p = e.path().join("resources/app.asar.unpacked/cli/product.json");
            if !p.is_file() {
                continue;
            }
            let mut nums = name.split('.').filter_map(|x| x.parse::<u64>().ok());
            let score = (nums.next().unwrap_or(0) << 32) + (nums.next().unwrap_or(0) << 16) + nums.next().unwrap_or(0);
            found.push((score, p));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, p)| p).collect()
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
    let Some((app_exe, addon_dir, cfg)) = locate_client_materials(region) else {
        eprintln!("[turing] locate_client_materials failed for {region:?}");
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
}
