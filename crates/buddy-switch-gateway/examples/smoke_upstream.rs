//! 真实上游冒烟测试（只读使用本机已存 access_token，不触发刷新、不写账号库）。
//! 运行：cargo run -p buddy-switch-gateway --example smoke_upstream

use std::collections::HashMap;
use std::time::Duration;

use buddy_switch_core::modules::account::build_chat_headers;
use buddy_switch_core::modules::identity::resolve_chat_identity;
use buddy_switch_core::modules::region::Region;
use buddy_switch_core::modules::trae::device;
use buddy_switch_core::modules::trae::jwt;
use buddy_switch_core::modules::trae::platform::{client_device_brand, client_os_version};
use buddy_switch_core::modules::trae::variant::TraeVariant;
use buddy_switch_core::modules::upstream::{UpstreamChatResult, UpstreamClient};
use buddy_switch_core::modules::turing;
use buddy_switch_gateway::trae::{agent_v3, payload, TRAE_AGENT_HOST, TRAE_LLM_CHAT_PATH};
use serde_json::{json, Value};

fn take_chars(s: &str, n: usize) -> String { s.chars().take(n).collect() }

fn read_json(path: std::path::PathBuf) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

async fn drain_sse(mut response: reqwest::Response) -> (bool, String) {
    let mut out = String::new();
    for _ in 0..16 {
        match tokio::time::timeout(Duration::from_secs(30), response.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                out.push_str(&String::from_utf8_lossy(&chunk));
                if out.len() > 1500 {
                    break;
                }
            }
            Ok(Ok(None)) => break,
            Ok(Err(e)) => return (false, format!("stream read err: {e}; partial={out}")),
            Err(_) => return (false, format!("stream read timeout; partial={out}")),
        }
    }
    (true, out)
}

#[tokio::main]
async fn main() {
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    let store = std::path::PathBuf::from(&home).join(".buddy-switch");
    let mut failures: Vec<String> = Vec::new();

    // 0. 身份解析
    let id_cn = resolve_chat_identity(Region::Cn);
    println!("[identity] CN client_version={} cli_version={:?}", id_cn.client_version, id_cn.cli_version);
    if id_cn.client_version != "5.14.2" {
        failures.push(format!("CN identity unexpected: {}", id_cn.client_version));
    }

    // 1. 图灵 X-Device-Token 真实拉取（子进程桥）
    println!("[turing] prewarm Cn ...");
    let t0 = std::time::Instant::now();
    let ok_turing = turing::prewarm(Region::Cn);
    let tok = turing::cached_device_token(Region::Cn);
    println!(
        "[turing] prewarm={} elapsed={:?} token_len={} prefix={:?}",
        ok_turing,
        t0.elapsed(),
        tok.as_ref().map(|t| t.len()).unwrap_or(0),
        tok.as_ref().map(|t| &t[..t.len().min(14)])
    );
    if !ok_turing || tok.is_none() {
        failures.push("turing prewarm failed to produce token".to_string());
    }

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(45))
        .connect_timeout(Duration::from_secs(10))
        .build()
        .expect("http client");
    let upstream = UpstreamClient::new(http.clone());

    // 2. WorkBuddy CN 健康账号 chat（带 X-Device-Token + 统一 UA）
    if let Some(Value::Array(cn_accs)) = read_json(store.join("accounts.json")) {
        if let Some(acc) = cn_accs.iter().find(|a| a.get("needs_relogin").and_then(|v| v.as_bool()) != Some(true)) {
            let nickname = acc.get("nickname").and_then(|v| v.as_str()).unwrap_or("");
            let headers = build_chat_headers(Region::Cn, acc);
            println!("[wb-cn] account={} UA={:?} X-Client-Version={:?}", nickname, headers.get("User-Agent"), headers.get("X-Client-Version"));
            for model in ["auto", "glm-5.3-flash"] {
                let body = json!({
                    "model": model,
                    "messages": [{"role": "user", "content": "只回复 OK 两个字母"}],
                    "stream": true,
                    "max_tokens": 16
                })
                .to_string();
                let mut extra = HashMap::new();
                if let Some(t) = &tok {
                    extra.insert("X-Device-Token".to_string(), t.clone());
                }
                match upstream.chat_stream_with(Region::Cn, acc, &body, None, Some(&extra)).await {
                    UpstreamChatResult::Ok(ok) => {
                        let status = ok.response.status().as_u16();
                        let (stream_ok, sample) = drain_sse(ok.response).await;
                        let has_data = sample.contains("data:");
                        println!("[wb-cn] model={model} HTTP {status} stream_ok={stream_ok} has_sse_data={has_data} sample={}", &take_chars(&sample, 260));
                        if status == 200 && stream_ok && has_data {
                            break;
                        }
                        if status == 429 && model != "auto" {
                            println!("[wb-cn] model {model} rate-limited (expected quota behavior), skipping as non-fatal");
                        } else {
                            failures.push(format!("wb-cn model {model} failed: status={status} sample={sample}"));
                        }
                    }
                    UpstreamChatResult::Err { status, message, .. } => {
                        println!("[wb-cn] model={model} ERR status={status} msg={}", &take_chars(&message, 260));
                        if !(status == 429 && model != "auto") {
                            failures.push(format!("wb-cn model {model} HTTP {status}: {message}"));
                        }
                    }
                }
            }
        }
    }

    // 3. WorkBuddy Global 账号 chat（验证 Global UA 与 chat 头）
    if let Some(Value::Array(gl_accs)) = read_json(store.join("accounts.global.json")) {
        if let Some(acc) = gl_accs.iter().find(|a| a.get("needs_relogin").and_then(|v| v.as_bool()) != Some(true)) {
            let nickname = acc.get("nickname").and_then(|v| v.as_str()).unwrap_or("");
            let headers = build_chat_headers(Region::Global, acc);
            println!("[wb-gl] account={} UA={:?} X-Client-Version={:?}", nickname, headers.get("User-Agent"), headers.get("X-Client-Version"));
            for model in ["hy4.1-flash", "glm-5.3-flash", "auto"] {
                let body = json!({
                    "model": model,
                    "messages": [{"role": "user", "content": "Reply with OK only"}],
                    "stream": true,
                    "max_tokens": 16
                })
                .to_string();
                match upstream.chat_stream(Region::Global, acc, &body, None).await {
                    UpstreamChatResult::Ok(ok) => {
                        let status = ok.response.status().as_u16();
                        let (stream_ok, sample) = drain_sse(ok.response).await;
                        let has_data = sample.contains("data:");
                        println!("[wb-gl] model={model} HTTP {status} stream_ok={stream_ok} has_sse_data={has_data} sample={}", &take_chars(&sample, 260));
                        if status == 200 && stream_ok && has_data {
                            break;
                        }
                        failures.push(format!("wb-gl model {model} failed: status={status} sample={sample}"));
                    }
                    UpstreamChatResult::Err { status, message, .. } => {
                        println!("[wb-gl] model={model} ERR status={status} msg={}", &take_chars(&message, 200));
                        if status == 429 && model != "auto" {
                            println!("[wb-gl] model {model} quota rate-limited (passed channel check), trying next model");
                            continue;
                        }
                        failures.push(format!("wb-gl model {model} HTTP {status}: {message}"));
                    }
                }
            }
        }
    }

    // 4. Trae CN：统一 host + 统一设备画像下的 llm_utils_chat 与 agent v3
    println!("[trae] TRAE_AGENT_HOST = {TRAE_AGENT_HOST}");
    if TRAE_AGENT_HOST != "https://api5-normal.mchost.guru" {
        failures.push(format!("TRAE_AGENT_HOST mismatch: {TRAE_AGENT_HOST}"));
    }
    if let Some(doc) = read_json(store.join("trae").join("checkin_accounts.json")) {
        if let Some(acc) = doc.get("accounts").and_then(|v| v.as_array()).and_then(|a| a.first()) {
            let uid = acc.get("UserID").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let raw_jwt = acc.get("jwt").and_then(|v| v.as_str()).unwrap_or("");
            let jwt_token = raw_jwt.trim().strip_prefix("Cloud-IDE-JWT ").unwrap_or(raw_jwt.trim()).to_string();
            let dev = device::derive(&uid);
            let device_id = dev.device_id.clone();
            let machine_id = device::rand_hex_salted(64, "mach", Some(&uid));
            let model = "Doubao-Seed-2.1-Turbo";
            println!("[trae] account={} uid={} os={} brand={}", acc.get("name").and_then(|v| v.as_str()).unwrap_or(""), uid, client_os_version(), client_device_brand());

            let raw = json!({
                "model": model,
                "messages": [{"role": "user", "content": "只回复 OK 两个字母"}],
                "stream": true,
                "max_tokens": 64
            });
            let prepared_bytes = payload::prepare_llm_chat_body(
                raw.to_string().as_bytes(),
                TraeVariant::Trae,
                model,
                &uid,
                &device_id,
                &machine_id,
                false,
            );
            let prepared: Value = serde_json::from_slice(&prepared_bytes).unwrap_or_else(|_| raw.clone());

            // 4a. llm_utils_chat（body 为转换后的 prepared，与 send_llm_chat 一致）
            let now_ms = chrono::Utc::now().timestamp_millis();
            let ver = "3.4.46";
            let code = "20261224";
            let trace_hex = uuid::Uuid::new_v4().simple().to_string();
            let resp_llm = http
                .post(format!("{TRAE_AGENT_HOST}{TRAE_LLM_CHAT_PATH}"))
                .header("Content-Type", "application/json")
                .header("Accept", "text/event-stream")
                .header("Accept-Encoding", "identity")
                .header("User-Agent", "TraeClient/TTNet")
                .header("authorization", jwt::authorization_header(&jwt_token))
                .header("x-ide-token", &jwt_token)
                .header("x-cloudide-token", &jwt_token)
                .header("x-uid", &uid)
                .header("x-plugin-channel", "icube-ai")
                .header("x-app-id", "787976")
                .header("x-app-version", ver)
                .header("x-app-version-code", code)
                .header("x-ide-version", ver)
                .header("x-ide-version-code", code)
                .header("x-ide-version-type", "stable")
                .header("x-device-type", "windows")
                .header("x-device-brand", client_device_brand())
                .header("x-device-cpu", "Intel")
                .header("x-device-id", &device_id)
                .header("x-machine-id", &machine_id)
                .header("x-os-version", client_os_version())
                .header("x-requested-at", (now_ms / 1000).to_string())
                .header("x-requested-at-ms", now_ms.to_string())
                .header("request-traffic-type", "prod")
                .header("package-type", "stable_cn")
                .header("x-lgw-req-sdk-type", "3")
                .header("x-lscbd-aid", "787976")
                .header("x-lscbd-platform", "windows")
                .header("x-ss-dp", "787976")
                .header("app-version", ver)
                .header("x-custom-trace-id", uuid::Uuid::new_v4().simple().to_string())
                .header("x-request-id", format!("req_{}", uuid::Uuid::new_v4()))
                .header("x-trae-request-id", format!("req_{}", &trace_hex[..24]))
                .body(serde_json::to_vec(&prepared).unwrap_or_default())
                .send()
                .await;
            match resp_llm {
                Ok(r) => {
                    let status = r.status().as_u16();
                    let (stream_ok, sample) = drain_sse(r).await;
                    println!("[trae-llm_chat] HTTP {status} stream_ok={stream_ok} sample={}", &take_chars(&sample, 360));
                    if status != 200 {
                        println!("[trae-llm_chat] non-200 (fallback to v3 expected)");
                    }
                }
                Err(e) => println!("[trae-llm_chat] transport err: {e}"),
            }

            // 4a-ii. llm_utils_chat with sealed body + x-request-pin
            if let Some(sealed_llm) = agent_v3::seal(&serde_json::to_string(&prepared).unwrap_or_default(), (now_ms / 1000) as u64) {
                let r2 = http
                    .post(format!("{TRAE_AGENT_HOST}{TRAE_LLM_CHAT_PATH}"))
                    .header("Content-Type", "application/json")
                    .header("Accept", "text/event-stream")
                    .header("Accept-Encoding", "identity")
                    .header("User-Agent", "TraeClient/TTNet")
                    .header("Authorization", format!("Cloud-IDE-JWT {jwt_token}"))
                    .header("x-ide-token", &jwt_token)
                    .header("x-cloudide-token", &jwt_token)
                    .header("x-uid", &uid)
                    .header("x-app-id", "787976")
                    .header("x-ide-version", ver)
                    .header("x-ide-version-code", code)
                    .header("x-app-version", ver)
                    .header("x-app-version-code", code)
                    .header("x-plugin-channel", "icube-ai")
                    .header("package-type", "stable_cn")
                    .header("x-device-id", &device_id)
                    .header("x-machine-id", &machine_id)
                    .header("x-device-type", "windows")
                    .header("x-device-brand", client_device_brand())
                    .header("x-os-version", client_os_version())
                    .header("x-request-pin", &sealed_llm.pin)
                    .header("x-requested-at", &sealed_llm.at)
                    .header("x-requested-at-ms", now_ms.to_string())
                    .body(sealed_llm.body.clone())
                    .send()
                    .await;
                match r2 {
                    Ok(r) => {
                        let status = r.status().as_u16();
                        let (_, sample) = drain_sse(r).await;
                        println!("[trae-llm_chat-sealed] HTTP {status} sample={}", take_chars(&sample, 300));
                    }
                    Err(e) => println!("[trae-llm_chat-sealed] transport err: {e}"),
                }
            }

            // 4b. create_agent_task (agent v3) via patched agent_v3 module
            if let Some(body_v3) = agent_v3::build_v3_body(&raw, &prepared, &uid, &jwt_token, &device_id, now_ms) {
                let plain = serde_json::to_string(&body_v3).unwrap();
                let at = (now_ms / 1000) as u64;
                if let Some(sealed) = agent_v3::seal(&plain, at) {
                    let mut req = http.post(format!("{TRAE_AGENT_HOST}{}", agent_v3::V3_PATH));
                    for (k, v) in agent_v3::v3_headers(&jwt_token, &uid, &device_id, &machine_id, &sealed, now_ms) {
                        req = req.header(k, v);
                    }
                    match req.body(sealed.body).send().await {
                        Ok(r) => {
                            let status = r.status().as_u16();
                            let (stream_ok, sample) = drain_sse(r).await;
                            println!("[trae-agent-v3] HTTP {status} stream_ok={stream_ok} sample={}", &take_chars(&sample, 420));
                            if status != 200 {
                                failures.push(format!("trae agent_v3 HTTP {status}: {sample}"));
                            }
                        }
                        Err(e) => failures.push(format!("trae agent_v3 transport err: {e}")),
                    }
                } else {
                    failures.push("trae agent_v3 seal returned None".to_string());
                }
            } else {
                failures.push("trae build_v3_body returned None".to_string());
            }
        }
    }

    println!("================ SUMMARY ================");
    if failures.is_empty() {
        println!("ALL SMOKE CHECKS PASSED");
    } else {
        println!("SMOKE FAILURES ({}):", failures.len());
        for f in &failures {
            println!(" - {f}");
        }
        std::process::exit(2);
    }
}
