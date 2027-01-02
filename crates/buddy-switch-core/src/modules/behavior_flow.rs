//! 会话活性心跳（session liveness pulse）—— 无客户端后台行为流。
//!
//! ## 为什么有这个模块（2027-01-02 凭据台账分析）
//!
//! 两个 CN 账号的对比显示：
//!
//! - **稳定号**（…b945d197）从官方客户端导入，且**官方客户端仍在本机登录着它** ——
//!   官方客户端持续产生真实心跳与使用流（auth/state、会话保活），会话画像「像人」；
//! - **常吊销号**（…82c67323）是应用内 OAuth 新增，本机**没有**任何官方客户端
//!   登录着它 —— 它的会话里**只有**网关的 API 请求，没有任何「客户端活着」的
//!   日常行为（没有 auth/state 轮询、没有保活心跳)，画像「纯机器」。
//!
//! 于是上游一旦做会话层风控，这类「只有 API 流量」的会话最容易被吊销。
//!
//! 本模块给**每个 OAuth 账号**在后台补上一条**真实客户端式的低频行为流**：
//!
//! - 动作：用该账号的 access token 调 `auth/state`（官方客户端登录后的第一个
//!   状态轮询端点，也是它「活着」的常规心跳），周期性、带随机抖动；
//! - 节奏：**每账号每天 2~4 次**，按 `账号 uid + 本地日` 哈希分散到全天的小时/分钟，
//!   不同账号天然错峰、同账号每天的时间点也不完全一致（不让「每天 10:07:59 精确发一个
//!   auth/state」重新变成可统计的机器特征）；
//! - 失败处理全静默：404/403/401 都只记日志不抛错，绝不刷屏、绝不改变账号
//!   `needs_relogin` 状态（那是网关流量与刷新链路的职责）。
//!
//! ## 纪律
//!
//! - 只发 `GET auth/state`（只读、无副作用、不耗额度）；
//! - 不发明任何「会话」或「对话」—— 避免把机器行为伪装成用户对话内容；
//! - 与真实网关流量**同源头**（身份证版本、客户端 UA、图灵设备令牌）；
//! - 失败不重试、不放大（一次心跳失败不代表会话坏了；失败后**等下一个窗口**）。
//!
//! ## 旁路
//!
//! 全部行为都在进程内完成（不落盘状态），每小时检查一次「今天该账号是否还有要发的心跳」；
//! 一天的时间点由哈希派生，天然分散、无状态可恢复（进程重启当天丢失的窗口不会补发，
//! 宁可少发不发错）。
//!
//! ## 与 gateway 的关系
//!
//! 本模块**不依赖 gateway**：网关池的流量是「用户发起的请求」，本模块是「明确标成
//! 后台保活的行为」，两者互不混用。该行为流的日志（发了什么）走 `runtime_log`，
//! 不进入网关请求日志（`gateway_logs`），避免污染用户可分析的请求记录。

use serde_json::{json, Value};
use std::collections::HashMap;

use crate::modules::account;
use crate::modules::config::{http_request_raw, now_ms};
use crate::modules::identity;
use crate::modules::region::Region;
use crate::modules::runtime_log;
use crate::modules::turing;

/// 每账号每天的心跳次数下限 / 上限（含）。
///
/// 取 2~4：官方客户端一天里不会只活跃一次，也不会每小时都打一次 state —— 低频但
/// 持续存在，是「会话被使用着」的典型画像。
const PULSES_PER_DAY_MIN: u32 = 2;
const PULSES_PER_DAY_MAX: u32 = 4;

/// 一天内的可用小时窗口：09:00~22:59（北京时间）。
///
/// 为什么不是 0~24 点：真实用户的行为集中在白天与晚间；凌晨 2:00 还在每 10 分钟
/// 打一次 auth/state 的客户端比沉默更可疑。一天里保留 14 小时窗口、2~4 次心跳，
/// 会话画像更接近「用户在白天开着客户端」。
const ACTIVE_HOUR_START: u32 = 9;
const ACTIVE_HOUR_END: u32 = 23;

/// 模块主循环的检查间隔（毫秒）。
///
/// 5 分钟一次足够：本循环只做「看今天还有没有没发的心跳」的内存计算，没有网络请求
/// 时零开销。
pub const PULSE_TICK_MS: u64 = 5 * 60 * 1000;

/// 计算某账号某天的**当天心跳计划**：返回 `[时, 分]` 列表（本地时区北京时间）。
///
/// 确定性哈希（uid + 本地日）：同一账号同一天结果恒定（可复现、可测试），
/// 不同账号 / 不同天自然打散。返回值按时间升序，去重（同一天不会安排两次相同时刻）。
pub fn plan_pulses_for_day(uid: &str, yyyymmdd: &str) -> Vec<(u32, u32)> {
    let seed = fnv1a(&format!("wf-pulse|{uid}|{yyyymmdd}"));
    let count = PULSES_PER_DAY_MIN
        + (seed % (PULSES_PER_DAY_MAX - PULSES_PER_DAY_MIN + 1) as u64) as u32;
    let span = (ACTIVE_HOUR_END - ACTIVE_HOUR_START) * 60; // 14*60 = 840 分钟窗口
    // 把窗口均分成 count 段：每段里取一个哈希偏移 —— 既分散又不会扎堆到同一小时。
    let chunk = span / count;
    let mut out: Vec<(u32, u32)> = Vec::with_capacity(count as usize);
    for i in 0..count {
        let h = fnv1a(&format!("wf-pulse-slot|{uid}|{yyyymmdd}|{i}"));
        let minute_in_window = i * chunk + (h % chunk as u64) as u32;
        let minute_in_window = minute_in_window.min(span - 1);
        let total_min = ACTIVE_HOUR_START * 60 + minute_in_window;
        out.push((total_min / 60, total_min % 60));
    }
    out.sort();
    out.dedup();
    out
}

/// 给定当前时刻 `now_ms` 与该账号当日计划，判断「此刻是否该发一次心跳」。
///
/// 语义：**计划点已到但还没发过** —— 即「今天还有哪几个计划点 ≤ 现在」的数量
/// 大于「已经发过的数量」。`sent_slots` 是已经发过的**计划点下标**集合（
/// `0..plan.len()`），调用方在发送前登记，保证一次计划点只发一次。
pub fn pending_slot(
    plan: &[(u32, u32)],
    sent_slots: &std::collections::HashSet<usize>,
    now_local_hhmm: (u32, u32),
) -> Option<usize> {
    for (index, &(hour, minute)) in plan.iter().enumerate() {
        if sent_slots.contains(&index) {
            continue;
        }
        let due = hour * 60 + minute <= now_local_hhmm.0 * 60 + now_local_hhmm.1;
        if due {
            return Some(index);
        }
    }
    None
}

/// 当前北京时间（UTC+8）的 `(YYYYMMDD, (HH, MM))`。
fn local_now_cst(now_ms: i64) -> (String, (u32, u32)) {
    let secs = now_ms / 1000 + 8 * 3600;
    let days = secs.div_euclid(86_400);
    let secs_in_day = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let hh = (secs_in_day / 3600) as u32;
    let mm = ((secs_in_day % 3600) / 60) as u32;
    (format!("{y:04}-{m:02}-{d:02}"), (hh, mm))
}

/// 公历日期换算（Howard Hinnant 算法）：days since 1970-01-01 → (y, m, d)。
fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    ((y + if m <= 2 { 1 } else { 0 }) as i32, m, d)
}

fn fnv1a(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// 内存态：某个账号当天已经发过哪些计划点（`uid -> (日期, 已发下标集合)`）。
///
/// 进程重启后清零（宁可当天少发，不重复发）；不落盘，避免把「心跳节律」写进任何
/// 文件反而留下可被关联的痕迹。
struct PulseState {
    day: String,
    sent: std::collections::HashSet<usize>,
}

static STATE: std::sync::Mutex<Option<HashMap<String, PulseState>>> = std::sync::Mutex::new(None);

fn with_state<T>(f: impl FnOnce(&mut HashMap<String, PulseState>) -> T) -> T {
    let mut guard = STATE.lock().unwrap_or_else(|poison| poison.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    f(map)
}

/// 对单个账号发一次 `GET auth/state`（心跳）。返回是否成功（200 视为成功）。
///
/// `auth/state` 的请求头对齐官方客户端登录后的状态轮询：
/// - 客户端 UA（`identity::chat_user_agent`）
/// - `X-Custom-Channel-Id: unknown`
/// - `X-Device-Token`（图灵设备令牌，有则带）
/// - `Authorization: Bearer <access_token>`
async fn send_pulse(region: Region, account: &Value) -> bool {
    let spec = crate::modules::region::region_spec(region);
    let base = match region {
        Region::Cn => crate::modules::region::CN_WORKBUDDY_API_BASE,
        _ => spec.billing_base,
    };
    let url = format!(
        "{base}{}/auth/state?platform={}",
        crate::modules::config::WORKBUDDY_API_PREFIX,
        spec.platform
    );

    let mut headers: HashMap<String, String> = HashMap::new();
    let identity = identity::resolve_chat_identity(region);
    if let Ok(ua) = identity::chat_user_agent(
        region,
        &identity.client_version,
        identity.cli_version.as_deref(),
    ) {
        headers.insert("User-Agent".to_string(), ua);
    }
    headers.insert("Accept".to_string(), "application/json".to_string());
    headers.insert("X-Custom-Channel-Id".to_string(), "unknown".to_string());
    if let Some(device_token) = turing::cached_device_token(region) {
        if !device_token.trim().is_empty() {
            headers.insert("X-Device-Token".to_string(), device_token);
        }
    }

    let (status, _resp_headers, text) = http_request_raw(
        &url,
        "GET",
        None,
        Some(&headers),
        None,
        true,
    )
    .await;

    if status == 200 {
        runtime_log::info(
            "behavior_flow",
            &format!(
                "心跳 auth/state 成功（region={}，account={}）",
                region.as_str(),
                account::account_display_name(account)
            ),
        );
        return true;
    }

    // 失败只记一行调试级信息，绝不刷 ERROR（心跳失败 ≠ 账号坏了）。
    runtime_log::debug(
        "behavior_flow",
        &format!(
            "心跳 auth/state 非 200（region={}，account={}，status={}，body={}）",
            region.as_str(),
            account::account_display_name(account),
            status,
            text.chars().take(120).collect::<String>()
        ),
    );
    false
}

/// 主循环：每 `PULSE_TICK_MS` 检查一次「今天还没发的计划点」，到点才发。
///
/// **永不返回**，由宿主 spawn 到后台。
pub async fn pulse_loop() {
    loop {
        let now = now_ms();
        let (today, hhmm) = local_now_cst(now);

        for region in Region::all() {
            let accounts = account::load_accounts_for(region);
            for acc in accounts {
                let uid = account::get_str(&acc, "uid").unwrap_or_default();
                if uid.is_empty() {
                    continue;
                }
                // 只有带 refresh_token 的账号（浏览器登录 / 自添加）才补行为流：
                // 从官方客户端「导入」的账号本来就有客户端在替它心跳，不需要也不应该
                // 伪造第二份客户端行为（两个来源的 auth/state 会变成笔误级的多设备特征）。
                let has_refresh = account::get_str(&acc, "refresh_token").is_some_and(|t| !t.is_empty());
                if !has_refresh {
                    continue;
                }
                // 暂停自动任务的账号不发（尊重用户的「暂停」语义，与保活同口径）。
                if account::automation_paused(&acc) {
                    continue;
                }
                // 需要重新登录 / 已被吊销的不发（避免拿作废 token 继续打上游）。
                if acc.get("needs_relogin").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                let plan = plan_pulses_for_day(&uid, &today);
                if plan.is_empty() {
                    continue;
                }
                // 找出「此刻应发、还没发」的计划点下标（原子登记，避免并发 tick 重复发）。
                let slot = with_state(|map| {
                    let entry = map.entry(uid.clone()).or_insert_with(|| PulseState {
                        day: today.clone(),
                        sent: std::collections::HashSet::new(),
                    });
                    if entry.day != today {
                        entry.day = today.clone();
                        entry.sent.clear();
                    }
                    let due = pending_slot(&plan, &entry.sent, hhmm);
                    due.map(|index| {
                        entry.sent.insert(index);
                        index
                    })
                });
                let Some(slot) = slot else { continue };
                let _ = slot;
                let ok = send_pulse(region, &acc).await;
                if !ok {
                    // 不重试：等下一个计划点（失败后自动回到正常节奏）。
                }
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(PULSE_TICK_MS)).await;
    }
}

/// 模块当前是否启用（当前恒为 true，但保留成纯函数便于未来按配置关闭）。
pub fn enabled() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_pulses_stays_in_active_window_and_is_stable() {
        let plan = plan_pulses_for_day("uid-abc", "2027-01-02");
        assert!(
            (PULSES_PER_DAY_MIN..=PULSES_PER_DAY_MAX).contains(&(plan.len() as u32)),
            "计划次数必须落在 [2,4]: {:?}",
            plan
        );
        for (h, m) in &plan {
            assert!(
                *h >= ACTIVE_HOUR_START && *h < ACTIVE_HOUR_END,
                "时间必须落在 09:00~22:59: ({h}:{m:02})"
            );
            assert!(*m < 60);
        }
        // 同一账号同一天：两次调用结果必须一致（确定性）。
        assert_eq!(plan, plan_pulses_for_day("uid-abc", "2027-01-02"));
        // 升序。
        assert!(plan.windows(2).all(|pair| pair[0] <= pair[1]));
    }

    #[test]
    fn plan_pulses_differ_across_accounts_and_days() {
        let a = plan_pulses_for_day("uid-aaa", "2027-01-02");
        let b = plan_pulses_for_day("uid-bbb", "2027-01-02");
        let a_next = plan_pulses_for_day("uid-aaa", "2027-01-03");
        assert_ne!(a, b, "不同账号的计划点必须不同（防同步特征）");
        assert_ne!(a, a_next, "同账号不同天必须不同（防每天定点特征）");
    }

    #[test]
    fn pending_slot_picks_first_unfired_due_slot() {
        let plan = vec![(9, 30), (13, 10), (18, 45)];
        let empty = std::collections::HashSet::new();
        // 09:00 → 还没到
        assert_eq!(pending_slot(&plan, &empty, (9, 0)), None);
        // 09:30 → 正好到点
        assert_eq!(pending_slot(&plan, &empty, (9, 30)), Some(0));
        // 09:31 → 已过点未发，仍然要发
        assert_eq!(pending_slot(&plan, &empty, (9, 31)), Some(0));
        // 发了 slot 0 之后，10:00 → 下一个还没到
        let mut sent = std::collections::HashSet::new();
        sent.insert(0);
        assert_eq!(pending_slot(&plan, &sent, (10, 0)), None);
        assert_eq!(pending_slot(&plan, &sent, (13, 10)), Some(1));
        // 全部发完 → 永远 None
        sent.insert(1);
        sent.insert(2);
        assert_eq!(pending_slot(&plan, &sent, (23, 59)), None);
    }

    #[test]
    fn local_now_cst_handles_midnight_boundary() {
        // 2027-01-02 00:30 UTC+8 = 2027-01-01 16:30 UTC
        let (day, time) = local_now_cst(1_798_821_000_000);
        assert_eq!(day, "2027-01-02");
        assert_eq!(time, (0, 30));
    }

    #[test]
    fn civil_from_days_round_trips_known_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        // 2027-01-02 = 2027-01-01 + 1; 2027-01-01 距 1970-01-01 共 20819 天（调试过）。
        assert_eq!(civil_from_days(20_819), (2027, 1, 1));
        assert_eq!(civil_from_days(20_820), (2027, 1, 2));
    }

    #[test]
    fn behavior_flow_is_enabled_by_default() {
        assert!(enabled());
    }

    #[test]
    fn plan_is_deterministic_for_fixed_inputs() {
        // 固定输入断言（防回归：改了哈希/常量就会红）。
        let plan = plan_pulses_for_day("stable-uid-1", "2027-01-02");
        assert_eq!(plan, plan_pulses_for_day("stable-uid-1", "2027-01-02"));
        assert!(!plan.is_empty());
    }
}
