//! 客户端身份：版本解析链 + 国际版 UA 构造。
//!
//! 对照参考实现 `app-version.ts` + `client-identity.ts`。
//!
//! - 版本解析链：已安装 App → 保存值 → 内置兜底（永不阻断请求）。
//! - 目录请求 UA：`WorkBuddyAI/<version>`（**绝对不能带空格**，带空格会被上游
//!   拒为 HTTP 400 / code 12403）。
//! - chat UA：`WorkBuddy/<v> WorkBuddy AI/<v>`（global）或
//!   `WorkBuddy/<v> WorkBuddy/<v>`（cn），可选追加 `CLI/<cli>`。
//!
//! 版本号必须通过 [`valid_app_version`] 校验后才可拼进 header（防 header 注入）。

use std::path::{Path, PathBuf};

use crate::modules::config::store_dir;
use crate::modules::region::{region_spec, Region};

/// 已安装 App 版本来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppVersionSource {
    /// 从已安装 App bundle 读出。
    Installed,
    /// 上次成功保存的值。
    Saved,
    /// 编译进程序的内置兜底。
    Fallback,
}

/// 解析出的版本及其来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppVersionInfo {
    /// 版本号。
    pub version: String,
    /// 来源。
    pub source: AppVersionSource,
    /// 已安装 App bundle 路径（仅 `Installed` 时存在）。
    pub bundle: Option<String>,
}

/// chat 请求呈现的客户端身份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatIdentity {
    /// 桌面 App 版本，驱动两个 `WorkBuddy/<v>` 产品 token。
    pub client_version: String,
    /// 内置 CLI 版本；缺失时省略 `CLI/…` token。
    pub cli_version: Option<String>,
}

/// 校验 App 版本是否可安全拼进 header。
///
/// 严格匹配 `^\d{1,6}(?:\.\d{1,6}){1,3}$`：任何空白、CR/LF 或多余 token 都不通过。
pub fn valid_app_version(value: &str) -> bool {
    let parts: Vec<&str> = value.split('.').collect();
    if parts.len() < 2 || parts.len() > 4 {
        return false;
    }
    parts
        .iter()
        .all(|part| !part.is_empty() && part.len() <= 6 && part.bytes().all(|b| b.is_ascii_digit()))
}

/// 校验 CLI 版本是否可安全拼进 header（允许 `-rc.1` 之类预发布后缀）。
///
/// 匹配 `^\d{1,6}(?:\.\d{1,6}){1,3}(?:-[0-9A-Za-z.]+)?$`。
pub fn valid_cli_version(value: &str) -> bool {
    let (base, suffix) = match value.split_once('-') {
        Some((base, suffix)) => (base, Some(suffix)),
        None => (value, None),
    };
    if !valid_app_version(base) {
        return false;
    }
    if let Some(suffix) = suffix {
        if suffix.is_empty()
            || !suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.')
        {
            return false;
        }
    }
    true
}

/// 构造 App 形态 UA（目录请求用）。版本非法即报错，不发送畸形 header。
pub fn app_user_agent(version: &str) -> Result<String, String> {
    if !valid_app_version(version) {
        return Err(format!(
            "invalid WorkBuddy AI version for User-Agent: {version:?}"
        ));
    }
    Ok(format!("WorkBuddyAI/{version}"))
}

/// 构造 chat 形态 UA。
///
/// `region` 决定产品 token：Global 用 `WorkBuddy AI`，CN 用 `WorkBuddy`。
/// `cli_version` 存在时追加 `CLI/<cli>`。版本非法即报错。
pub fn chat_user_agent(
    region: Region,
    client_version: &str,
    cli_version: Option<&str>,
) -> Result<String, String> {
    if !valid_app_version(client_version) {
        return Err(format!(
            "invalid client version for chat User-Agent: {client_version:?}"
        ));
    }
    // 官方 5.14.2 `buildVlmGatewayHeaders` 实证：UA 两段均为 `WorkBuddy/<appVersion>`，
    // 随后跟 `CLI/<cliVersion>`（CN / Global 一致，不写 `WorkBuddy AI`）。
    let _ = region;
    let product = "WorkBuddy";
    let mut parts = vec![
        format!("WorkBuddy/{client_version}"),
        format!("{product}/{client_version}"),
    ];
    if let Some(cli) = cli_version {
        if !valid_cli_version(cli) {
            return Err(format!("invalid CLI version for chat User-Agent: {cli:?}"));
        }
        parts.push(format!("CLI/{cli}"));
    }
    Ok(parts.join(" "))
}

/// 版本保存文件路径：`~/.buddy-switch/app_version.<region>.json`。
///
/// 两版各存一份：CN App 把版本写进国际版缓存会污染后者的 UA。
pub fn app_version_cache_file(region: Region) -> std::path::PathBuf {
    store_dir().join(format!("app_version.{}.json", region.as_str()))
}

/// 从 `Info.plist` 读 `<key>…</key>` 后面紧跟的 `<string>…</string>` 值（macOS）。
///
/// [`read_bundle_version`] 与 [`read_bundle_executable`] 共用这一份，避免两处 plist 读法漂移。
fn read_plist_string(plist_path: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(plist_path).ok()?;
    let needle = format!("<key>{key}</key>");
    let start = text.find(&needle)? + needle.len();
    let rest = &text[start..];
    let open = rest.find("<string>")? + "<string>".len();
    let close = rest[open..].find("</string>")? + open;
    Some(rest[open..close].trim().to_string())
}

/// 从 `Info.plist` 读 `CFBundleShortVersionString`（macOS）。
pub fn read_bundle_version(plist_path: &Path) -> Option<String> {
    let version = read_plist_string(plist_path, "CFBundleShortVersionString")?;
    valid_app_version(&version).then_some(version)
}

/// 从 `Info.plist` 读 `CFBundleExecutable` —— `.app` 内可执行体的名称（macOS）。
///
/// 该键与包名**不同**：Electron 的可执行体名由 plist 声明。实测两个 WorkBuddy
/// bundle 均为 `Electron`，按包名拼接得到的路径不存在，且该错误表现为
/// 「客户端未安装」而非「启动失败」。见 [`crate::modules::at_rest::client_executable_for`]。
pub fn read_bundle_executable(plist_path: &Path) -> Option<String> {
    let name = read_plist_string(plist_path, "CFBundleExecutable")?;
    (!name.is_empty()).then_some(name)
}

/// macOS App bundle 根目录（系统级优先，其次用户级）。
#[cfg(target_os = "macos")]
fn mac_app_roots() -> Vec<std::path::PathBuf> {
    let home = crate::modules::config::home_dir();
    vec![
        std::path::PathBuf::from("/Applications"),
        home.join("Applications"),
    ]
}

/// CN 客户端回落版本：本机未安装客户端 / 版本元数据不可读时使用。
///
/// 2026-12-31 实测本机 WorkBuddy 5.14.2（`resources/install-manifest.json`
/// `appVersion`）与随包 CLI 2.191.1（`resources/app.asar.unpacked/cli/package.json`）。
/// 旧版把 5.13.2 / 2.185.0 写死，导致 5.14.2 客户端登录态发出的请求仍自称旧版，
/// 与官方客户端身份不一致，容易触发上游风控吊销会话。
pub const CN_FALLBACK_CLIENT_VERSION: &str = "5.14.2";
/// CN 随包 CLI 回落版本（与 [`CN_FALLBACK_CLIENT_VERSION`] 同批实测）。
pub const CN_FALLBACK_CLI_VERSION: &str = "2.191.1";

/// Global（WorkBuddy AI）客户端回落版本：本机未安装国际版客户端 / 元数据不可读时使用。
/// 2027-01-01 实测国际版 5.13.4（`D:\WorkBuddyAI\versions\5.13.4\resources\install-manifest.json`
/// `appVersion`），随包 CLI 2.185.0（`...\cli\package.json`）。
pub const GLOBAL_FALLBACK_CLIENT_VERSION: &str = "5.13.4";
/// Global 随包 CLI 回落版本。
pub const GLOBAL_FALLBACK_CLI_VERSION: &str = "2.185.0";

/// 测试 / 排障用：显式指定 WorkBuddy 安装根目录（覆盖真实安装探测）。
pub const ENV_INSTALL_DIR: &str = "BUDDY_SWITCH_WORKBUDDY_INSTALL_DIR";

/// 从安装根（或 `versions/<ver>` 目录）读应用版本。
///
/// `resources/install-manifest.json` 的 `appVersion` 才是客户端版本；同文件的
/// `version` 是清单 schema 版本（固定 `"2"`），不能拿来当 App 版本。
fn read_install_manifest_version(dir: &Path) -> Option<String> {
    let candidates: [&[&str]; 2] = [
        &["resources", "install-manifest.json"],
        &["install-manifest.json"],
    ];
    for rel in candidates {
        let path = rel.iter().fold(dir.to_path_buf(), |acc, part| acc.join(part));
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        for key in ["appVersion", "versionName", "productVersion"] {
            if let Some(version) = value.get(key).and_then(|v| v.as_str()) {
                if valid_app_version(version.trim()) {
                    return Some(version.trim().to_string());
                }
            }
        }
    }
    None
}

/// 从安装根扫描 `versions/<ver>`，返回版本最高的 `(版本, 版本目录)`。
fn scan_versions_dir(install_root: &Path) -> Option<(String, PathBuf)> {
    let versions_dir = install_root.join("versions");
    let mut best: Option<((u64, u64, u64), String, PathBuf)> = None;
    let entries = std::fs::read_dir(&versions_dir).ok()?;
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        // `.5.14.2.stub` 之类的隐藏桩目录不是运行版本。
        if name.starts_with('.') || name.to_ascii_lowercase().contains("stub") {
            continue;
        }
        let version = read_install_manifest_version(&dir).or_else(|| {
            let trimmed = name.trim();
            valid_app_version(trimmed).then(|| trimmed.to_string())
        });
        let Some(version) = version else {
            continue;
        };
        let Some(tuple) = parse_version_tuple(&version) else {
            continue;
        };
        let replace = best
            .as_ref()
            .map(|(current, _, _)| tuple > *current)
            .unwrap_or(true);
        if replace {
            best = Some((tuple, version, dir));
        }
    }
    best.map(|(_, version, dir)| (version, dir))
}

fn parse_version_tuple(version: &str) -> Option<(u64, u64, u64)> {
    let mut parts = version.trim().split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch))
}

/// Windows：探测已安装 WorkBuddy 的版本与安装根目录。
///
/// 顺序：explicit env → 已探测 exe 所在目录（`versions/<ver>` 优先）→
/// `%LOCALAPPDATA%\Programs\WorkBuddy(AI)\versions\*`。
#[cfg(target_os = "windows")]
/// 从客户端 `product.json` 判定该安装属于国内版还是国际版。
///
/// 实锤字段：CN `applicationName=WorkBuddy` / `authentication.attributes.platform=workbuddy`；
/// Global `applicationName=workbuddy-ai` / `isOversea=true` / platform=`workbuddy-ai`。
pub(crate) fn detect_product_region(text: &str) -> Option<Region> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let auth_platform = v
        .pointer("/authentication/attributes/platform")
        .and_then(|x| x.as_str())
        .unwrap_or("");
    let app = v
        .get("applicationName")
        .or_else(|| v.get("productName"))
        .and_then(|x| x.as_str())
        .unwrap_or("");
    let oversea = v.get("isOversea").and_then(|x| x.as_bool()).unwrap_or(false);
    let is_global = oversea
        || auth_platform.eq_ignore_ascii_case("workbuddy-ai")
        || app.eq_ignore_ascii_case("workbuddy-ai")
        || app.eq_ignore_ascii_case("workbuddy ai");
    if is_global {
        return Some(Region::Global);
    }
    let is_cn = auth_platform.eq_ignore_ascii_case("workbuddy")
        || app.eq_ignore_ascii_case("workbuddy");
    if is_cn {
        return Some(Region::Cn);
    }
    None
}

/// 判断一个安装根 / 版本目录是否属于 `region`。
///
/// 找不到 `product.json`（测试临时目录 / 旧布局 / 仅清单文件）时返回 `true`，
/// 保持既有行为；找到时按 [`detect_product_region`] 严格过滤，避免国内版与
/// 国际版共存时把对方安装误当成自己的（如 Global 误读 CN 的 5.14.2 配置）。
pub(crate) fn dir_matches_region(dir: &Path, region: Region) -> bool {
    const REL: &str = "resources/app.asar.unpacked/cli/product.json";
    let mut cfg_paths: Vec<PathBuf> = Vec::new();
    let direct = dir.join(REL);
    if direct.is_file() {
        cfg_paths.push(direct);
    }
    if let Ok(rd) = std::fs::read_dir(dir.join("versions")) {
        for entry in rd.flatten() {
            let p = entry.path().join(REL);
            if p.is_file() {
                cfg_paths.push(p);
            }
        }
    }
    if cfg_paths.is_empty() {
        return true;
    }
    cfg_paths.iter().any(|p| {
        std::fs::read_to_string(p)
            .ok()
            .and_then(|t| detect_product_region(&t))
            .map(|r| r == region)
            .unwrap_or(true)
    })
}

fn installed_app_version_windows(region: Region) -> Option<(String, String)> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for var in crate::modules::process::env_install_dir_vars(region) {
        if let Ok(dir) = std::env::var(var) {
            let dir = dir.trim();
            if !dir.is_empty() && !roots.iter().any(|r| r.as_os_str() == dir) {
                roots.push(PathBuf::from(dir));
            }
        }
    }
    // 非默认安装位置（盘符扫描 / 环境覆盖 / 缓存）全部纳入版本探测。
    for r in crate::modules::process::workbuddy_install_roots_for(region) {
        if !roots.iter().any(|x| x == &r) {
            roots.push(r);
        }
    }
    // 已探测到的客户端可执行文件：`versions\<ver>\WorkBuddy-app.exe` 或根目录启动器。
    let exe = crate::modules::auth_file::workbuddy_app_path_for(region);
    if let Some(parent) = exe.parent() {
        // 始终把 exe 所在目录当作候选安装根（`scan_versions_dir` 会扫其 `versions/*`）：
        // 国际版实测装在 `D:\WorkBuddyAI\WorkBuddyAI.exe`，安装根目录下没有 `resources/`，
        // 只有 `versions/5.13.4/`——只按 `resources/` 判定会漏掉国际版版本探测。
        roots.push(parent.to_path_buf());
        if let Some(root) = parent.parent() {
            if parent.file_name().is_some_and(|name| {
                name.to_string_lossy()
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_digit())
            }) {
                roots.push(root.to_path_buf());
            }
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let folder = match region {
            Region::Cn => "WorkBuddy",
            Region::Global => "WorkBuddyAI",
        };
        roots.push(PathBuf::from(local).join("Programs").join(folder));
    }
    let mut best: Option<((u64, u64, u64), String, PathBuf)> = None;
    for root in roots {
        if !dir_matches_region(&root, region) {
            continue;
        }
        let mut candidates: Vec<(String, PathBuf)> = Vec::new();
        // 根本身若是版本目录（含 resources/install-manifest.json）或显式指定的版本目录。
        if let Some(version) = read_install_manifest_version(&root) {
            candidates.push((version, root.clone()));
        } else if root.join("resources").is_dir() {
            // 根是运行目录但清单缺失：尝试从目录名取版本（versions/<ver>）。
            if let Some(name) = root.file_name().and_then(|n| n.to_str()) {
                if valid_app_version(name) {
                    candidates.push((name.to_string(), root.clone()));
                }
            }
        }
        if let Some(found) = scan_versions_dir(&root) {
            candidates.push(found);
        }
        for (version, dir) in candidates {
            let Some(tuple) = parse_version_tuple(&version) else {
                continue;
            };
            let replace = best
                .as_ref()
                .map(|(current, _, _)| tuple > *current)
                .unwrap_or(true);
            if replace {
                best = Some((tuple, version, dir));
            }
        }
    }
    best.map(|(_, version, dir)| (version, dir.to_string_lossy().into_owned()))
}

/// 已安装 App 的版本。
///
/// macOS 读 `.app/Contents/Info.plist`；Windows 读安装目录
/// `resources/install-manifest.json` 的 `appVersion` 或 `versions/<ver>` 目录名。
/// 其余平台返回 None。
pub fn installed_app_version(region: Region) -> Option<(String, String)> {
    for var in crate::modules::process::env_install_dir_vars(region) {
        if let Ok(dir) = std::env::var(var) {
            let dir = dir.trim();
            if !dir.is_empty() && valid_app_version(dir) {
                // 允许直接把版本号写进环境变量（排障 / 测试）。
                return Some((dir.to_string(), String::new()));
            }
        }
    }
    #[cfg(test)]
    if crate::modules::config::home_override_dir().is_some() {
        // 隔离 home 的用例不读取宿主机真实安装，避免结果随开发机变化。
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        let bundle_name = match region {
            Region::Global => "WorkBuddy AI.app",
            Region::Cn => "WorkBuddy.app",
        };
        for root in mac_app_roots() {
            let bundle = root.join(bundle_name);
            let plist = bundle.join("Contents").join("Info.plist");
            if let Some(version) = read_bundle_version(&plist) {
                return Some((version, bundle.to_string_lossy().into_owned()));
            }
        }
        None
    }
    #[cfg(target_os = "windows")]
    {
        installed_app_version_windows(region)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = region;
        None
    }
}

/// 读取安装根内 `cli/package.json` 的真实 CLI 版本。
///
/// 兼容 macOS `.app` bundle 与 Windows 版本目录两种布局。
pub fn read_cli_version(bundle: &str) -> Option<String> {
    let base = Path::new(bundle);
    let candidates = [
        base.join("Contents")
            .join("Resources")
            .join("app.asar.unpacked")
            .join("cli")
            .join("package.json"),
        base.join("resources")
            .join("app.asar.unpacked")
            .join("cli")
            .join("package.json"),
        base.join("app.asar.unpacked").join("cli").join("package.json"),
    ];
    for path in candidates {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let declared = value.get("version").and_then(|v| v.as_str());
        if let Some(declared) = declared {
            if valid_cli_version(declared) && declared != "0.0.0" {
                return Some(declared.to_string());
            }
        }
        let custom = value
            .get("publishConfig")
            .and_then(|p| p.get("customPackage"))
            .and_then(|c| c.get("version"))
            .and_then(|v| v.as_str());
        if let Some(version) = custom.filter(|v| valid_cli_version(v)) {
            return Some(version.to_string());
        }
    }
    None
}

fn load_saved_version(region: Region) -> Option<String> {
    let path = app_version_cache_file(region);
    let text = std::fs::read_to_string(&path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let version = value.get("version").and_then(|v| v.as_str())?;
    valid_app_version(version).then(|| version.to_string())
}

fn save_version_cache(region: Region, version: &str) {
    let path = app_version_cache_file(region);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let content = serde_json::json!({
        "version": version,
        "observedAt": crate::modules::config::now_ms(),
    });
    let _ = crate::modules::config::atomic_write(
        &path,
        &serde_json::to_string_pretty(&content).unwrap_or_default(),
    );
}

/// 解析 App 版本：已安装 App → 保存值 → 内置兜底。永不失败。
pub fn resolve_app_version(region: Region) -> AppVersionInfo {
    if let Some((version, bundle)) = installed_app_version(region) {
        if valid_app_version(&version) {
            save_version_cache(region, &version);
            return AppVersionInfo {
                version,
                source: AppVersionSource::Installed,
                bundle: Some(bundle),
            };
        }
    }
    if let Some(version) = load_saved_version(region) {
        return AppVersionInfo {
            version,
            source: AppVersionSource::Saved,
            bundle: None,
        };
    }
    AppVersionInfo {
        version: region_spec(region).fallback_app_version.to_string(),
        source: AppVersionSource::Fallback,
        bundle: None,
    }
}

/// region 的内置兜底身份：桌面形态 + 内置版本 + 无 `CLI/…`。
pub fn fallback_chat_identity(region: Region) -> ChatIdentity {
    ChatIdentity {
        client_version: region_spec(region).fallback_app_version.to_string(),
        cli_version: None,
    }
}

/// 解析 chat 身份：已安装 App（版本 + 随包 CLI）→ 该 region 保存值 → 内置兜底。
///
/// 永不失败。CN 不再写死 5.13.2 / 2.185.0：两版统一走安装探测，只有探测不到时才
/// 回落 [`CN_FALLBACK_CLIENT_VERSION`] / [`CN_FALLBACK_CLI_VERSION`]。
pub fn resolve_chat_identity(region: Region) -> ChatIdentity {
    let info = resolve_app_version(region);
    let fallback_version = match region {
        Region::Cn => CN_FALLBACK_CLIENT_VERSION,
        Region::Global => GLOBAL_FALLBACK_CLIENT_VERSION,
    };
    let client_version =
        if info.source != AppVersionSource::Fallback && valid_app_version(&info.version) {
            info.version.clone()
        } else {
            fallback_version.to_string()
        };
    let cli_from_install = info
        .bundle
        .as_deref()
        .and_then(read_cli_version)
        .filter(|v| valid_cli_version(v));
    let fallback_cli = match region {
        Region::Cn => CN_FALLBACK_CLI_VERSION,
        Region::Global => GLOBAL_FALLBACK_CLI_VERSION,
    };
    let cli_version = cli_from_install.or_else(|| Some(fallback_cli.to_string()));
    ChatIdentity {
        client_version,
        cli_version,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_user_agent_has_no_space() {
        let ua = app_user_agent("5.5.2").expect("valid version");
        assert_eq!(ua, "WorkBuddyAI/5.5.2");
        assert!(!ua.contains(' '), "目录 UA 绝不能带空格: {ua}");
    }

    #[test]
    fn app_user_agent_rejects_invalid_versions() {
        assert!(app_user_agent("WorkBuddy AI/5.5.2").is_err());
        assert!(app_user_agent("5").is_err());
        assert!(app_user_agent("5.5.2.3.4").is_err());
        assert!(app_user_agent("5.5.2\r\nX: y").is_err());
        assert!(app_user_agent("").is_err());
        assert!(app_user_agent("5.5.2-x").is_err());
    }

    #[test]
    fn chat_user_agent_has_two_product_forms() {
        assert_eq!(
            chat_user_agent(Region::Global, "5.5.2", None).unwrap(),
            "WorkBuddy/5.5.2 WorkBuddy/5.5.2"
        );
        assert_eq!(
            chat_user_agent(Region::Cn, "5.5.6", None).unwrap(),
            "WorkBuddy/5.5.6 WorkBuddy/5.5.6"
        );
    }

    #[test]
    fn chat_user_agent_appends_cli_token_when_present() {
        assert_eq!(
            chat_user_agent(Region::Cn, "5.5.6", Some("2.63.2")).unwrap(),
            "WorkBuddy/5.5.6 WorkBuddy/5.5.6 CLI/2.63.2"
        );
        assert_eq!(
            chat_user_agent(Region::Global, "5.5.2", Some("2.137.1-rc.1")).unwrap(),
            "WorkBuddy/5.5.2 WorkBuddy/5.5.2 CLI/2.137.1-rc.1"
        );
    }

    #[test]
    fn version_validators_match_reference_contract() {
        assert!(valid_app_version("5.5.2"));
        assert!(valid_app_version("5.5.2.3"));
        // 参考实现 `validAppVersion('5.5') === true`（`^\d{1,6}(?:\.\d{1,6}){1,3}$`）。
        assert!(valid_app_version("5.5"));
        assert!(!valid_app_version("5"));
        assert!(!valid_app_version("v5.5.2"));
        assert!(!valid_app_version("5.5.2 "));

        assert!(valid_cli_version("2.63.2"));
        assert!(valid_cli_version("2.137.1-rc.1"));
        assert!(!valid_cli_version("2.63.2 rc"));
        assert!(!valid_cli_version("2"));
    }

    #[test]
    fn resolve_app_version_falls_back_when_absent() {
        // 无注入：真实文件系统上大概率无已安装 App，至少不会 panic 且版本合法。
        let info = resolve_app_version(Region::Global);
        assert!(valid_app_version(&info.version), "{info:?}");
    }

    /// CN chat 身份跟随本机安装版本（读不到时回落 5.14.2 / 2.191.1），不再写死旧版。
    #[test]
    fn cn_chat_identity_tracks_installed_client_versions() {
        let identity = resolve_chat_identity(Region::Cn);
        assert!(
            parse_version_tuple(&identity.client_version)
                .is_some_and(|v| v >= parse_version_tuple(CN_FALLBACK_CLIENT_VERSION).unwrap()),
            "CN 客户端版本不得低于回落版本: {identity:?}"
        );
        let cli = identity
            .cli_version
            .as_deref()
            .expect("CN 必须带随包 CLI 版本");
        assert!(valid_cli_version(cli), "CLI 版本必须合法: {cli}");
        let ua = chat_user_agent(Region::Cn, &identity.client_version, Some(cli)).unwrap();
        assert!(ua.starts_with(&format!("WorkBuddy/{}", identity.client_version)));
        assert!(ua.contains(&format!("CLI/{cli}")));
    }

    #[test]
    fn parse_install_manifest_uses_app_version_not_schema_version() {
        let root = std::env::temp_dir().join(format!(
            "buddy-switch-install-manifest-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let resources = root.join("resources");
        std::fs::create_dir_all(&resources).unwrap();
        std::fs::write(
            resources.join("install-manifest.json"),
            r#"{"version":"2","appVersion":"5.14.2","generatedAt":"2026-12-28T10:48:50.459Z"}"#,
        )
        .unwrap();
        assert_eq!(
            read_install_manifest_version(&root).as_deref(),
            Some("5.14.2")
        );
        let cli_dir = resources.join("app.asar.unpacked").join("cli");
        std::fs::create_dir_all(&cli_dir).unwrap();
        std::fs::write(
            cli_dir.join("package.json"),
            r#"{"name":"@genie/agent-cli","version":"2.191.1"}"#,
        )
        .unwrap();
        assert_eq!(
            read_cli_version(&root.to_string_lossy()).as_deref(),
            Some("2.191.1")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_chat_identity_never_panics_and_is_valid() {
        let identity = resolve_chat_identity(Region::Cn);
        assert!(valid_app_version(&identity.client_version));
        assert!(chat_user_agent(
            Region::Cn,
            &identity.client_version,
            identity.cli_version.as_deref()
        )
        .is_ok());
    }

    /// 构造仅含 plist 的临时 `.app`，返回 `(临时根目录, bundle 路径, plist 路径)`。
    fn fake_bundle(
        plist_body: &str,
    ) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "buddy-switch-plist-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let bundle = root.join("WorkBuddy AI.app");
        let plist = bundle.join("Contents").join("Info.plist");
        std::fs::create_dir_all(plist.parent().expect("parent")).expect("create bundle");
        std::fs::write(&plist, plist_body).expect("write plist");
        (root, bundle, plist)
    }

    /// 真实 `Info.plist` 的最小形态。Electron 客户端的可执行体名与包名不同。
    const REAL_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
	<key>CFBundleExecutable</key>
	<string>Electron</string>
	<key>CFBundleShortVersionString</key>
	<string>5.8.4</string>
	<key>CFBundleName</key>
	<string>WorkBuddy AI</string>
</dict>
</plist>
"#;

    #[test]
    fn read_plist_string_reads_the_value_right_after_its_key() {
        let (root, _bundle, plist) = fake_bundle(REAL_PLIST);
        assert_eq!(
            read_plist_string(&plist, "CFBundleExecutable").as_deref(),
            Some("Electron")
        );
        assert_eq!(
            read_plist_string(&plist, "CFBundleShortVersionString").as_deref(),
            Some("5.8.4")
        );
        // 键缺失与文件缺失均返回 None，不 panic。
        assert!(read_plist_string(&plist, "CFBundleIdentifier").is_none());
        assert!(
            read_plist_string(&plist.with_extension("missing"), "CFBundleExecutable").is_none()
        );
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    /// 回归：可执行体名取自 plist，不按包名推断。
    ///
    /// 可证伪：`read_bundle_executable` 改为返回包名时，第一条断言得到 `WorkBuddy AI`。
    #[test]
    fn read_bundle_executable_does_not_assume_the_bundle_name() {
        let (root, bundle, plist) = fake_bundle(REAL_PLIST);
        let name = read_bundle_executable(&plist).expect("应能读出可执行体名");
        assert_eq!(name, "Electron");
        assert_ne!(
            name,
            bundle.file_stem().expect("stem").to_string_lossy(),
            "可执行体名与包名不同，按包名拼会得到一个不存在的路径"
        );
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn read_bundle_executable_rejects_blank_and_missing_key() {
        let (root, _bundle, plist) = fake_bundle(
            "<plist><dict><key>CFBundleExecutable</key><string>  </string></dict></plist>",
        );
        assert!(
            read_bundle_executable(&plist).is_none(),
            "空白名不得当成有效值"
        );
        let (root2, _bundle2, plist2) = fake_bundle("<plist><dict></dict></plist>");
        assert!(read_bundle_executable(&plist2).is_none());
        std::fs::remove_dir_all(root).expect("cleanup");
        std::fs::remove_dir_all(root2).expect("cleanup");
    }

    /// `read_bundle_version` 改成走共用解析后，行为必须与改动前逐字一致。
    #[test]
    fn read_bundle_version_keeps_its_validation_after_sharing_the_parser() {
        let (root, _bundle, plist) = fake_bundle(REAL_PLIST);
        assert_eq!(read_bundle_version(&plist).as_deref(), Some("5.8.4"));
        std::fs::remove_dir_all(root).expect("cleanup");

        // 非法版本仍由 `valid_app_version` 拦截，共用解析不得放行。
        let (root2, _bundle2, plist2) = fake_bundle(
            "<plist><dict><key>CFBundleShortVersionString</key><string>not-a-version</string></dict></plist>",
        );
        assert!(read_bundle_version(&plist2).is_none());
        std::fs::remove_dir_all(root2).expect("cleanup");
    }
}
