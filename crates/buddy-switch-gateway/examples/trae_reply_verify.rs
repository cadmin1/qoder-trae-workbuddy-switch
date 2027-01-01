//! 验证 Trae 真实模型回复（生产全链路：agent_v3 -> v3_stream_to_solo -> sse::aggregate）。

use std::time::{Duration, Instant};

use axum::http::header;
use buddy_switch_core::modules::trae::device;
use buddy_switch_core::modules::trae::variant::TraeVariant;
use buddy_switch_gateway::trae::{agent_v3, payload, sse, TRAE_AGENT_HOST};
use serde_json::{json, Value};

#[tokio::main]
async fn main() {
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    let p = std::path::PathBuf::from(&home)
        .join(".buddy-switch/trae/checkin_accounts.json");
    let doc: Value = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
    let acc = doc["accounts"][0].clone();
    let uid = acc["UserID"].as_str().unwrap_or("").to_string();
    let raw_jwt = acc["jwt"].as_str().unwrap_or("");
    let jwt_token = raw_jwt
        .trim()
        .strip_prefix("Cloud-IDE-JWT ")
        .unwrap_or(raw_jwt.trim())
        .to_string();
    let device_id = device::derive(&uid).device_id;
    let machine_id = device::rand_hex_salted(64, "mach", Some(&uid));

    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(150))
        .build()
        .unwrap();

    let cases = [
        (TraeVariant::Trae, "deepseek-v4.1-flash"),
        (TraeVariant::TraeWork, "deepseek-v4.1-flash"),
        (TraeVariant::Trae, "deepseek-v4.1-flash-1214"),
        (TraeVariant::TraeWork, "deepseek-v4.1-flash-1214"),
        (TraeVariant::Trae, "Doubao-Seed-2.1-Turbo"),
    ];

    let mut pass = 0usize;
    let mut fail = 0usize;
    for (variant, model) in cases {
        let raw = json!({
            "model": model,
            "messages": [{"role": "user", "content": "请直接回答：2+3等于几？只给数字。"}],
            "stream": true,
            "max_tokens": 128
        });
        let prepared_bytes = payload::prepare_llm_chat_body(
            raw.to_string().as_bytes(),
            variant,
            model,
            &uid,
            &device_id,
            &machine_id,
            false,
        );
        let prepared: Value = serde_json::from_slice(&prepared_bytes).unwrap();
        let now_ms = chrono::Utc::now().timestamp_millis();
        let Some(body_v3) = agent_v3::build_v3_body(&raw, &prepared, &uid, &jwt_token, &device_id, now_ms) else {
            println!("[{:?} | {}] build_v3_body None", variant, model);
            fail += 1;
            continue;
        };
        let plain = serde_json::to_string(&body_v3).unwrap();
        let sealed = agent_v3::seal(&plain, (now_ms / 1000) as u64).unwrap();
        let mut req = http.post(format!("{TRAE_AGENT_HOST}{}", agent_v3::V3_PATH));
        for (k, v) in agent_v3::v3_headers(&jwt_token, &uid, &device_id, &machine_id, &sealed, now_ms) {
            req = req.header(k, v);
        }
        let t0 = Instant::now();
        let resp = match req.body(sealed.body).send().await {
            Ok(r) => r,
            Err(e) => {
                println!("[{:?} | {}] transport err: {e}", variant, model);
                fail += 1;
                continue;
            }
        };
        let status = resp.status().as_u16();
        if status != 200 {
            let txt = resp.text().await.unwrap_or_default();
            println!("[{:?} | {}] HTTP {} body={}", variant, model, status, &txt[..txt.len().min(240)]);
            fail += 1;
            continue;
        }
        let declared = agent_v3::declared_tool_names(&raw);
        let stream = agent_v3::v3_stream_to_solo(resp, declared);
        let synthetic = axum::http::Response::builder()
            .status(200)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(reqwest::Body::wrap_stream(stream))
            .unwrap();
        let syn_resp = reqwest::Response::from(synthetic);
        let chat_id = uuid::Uuid::new_v4().to_string();
        let agg_fut = sse::aggregate(syn_resp, &chat_id, model, None, false);
        match tokio::time::timeout(Duration::from_secs(120), agg_fut).await {
            Ok((Some(payload), None, usage)) => {
                let content = payload
                    .get("choices")
                    .and_then(|c| c.get(0))
                    .and_then(|c| c.get("message"))
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let reasoning = payload
                    .get("choices")
                    .and_then(|c| c.get(0))
                    .and_then(|c| c.get("message"))
                    .and_then(|m| m.get("reasoning_content"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let fn_used = body_v3.get("function").and_then(Value::as_str).unwrap_or("?");
                println!(
                    "[PASS] {:?} | {} (fn_in_body={fn_used}) HTTP 200 in {:?}: content={:?} reasoning_len={} usage_in={} out={}",
                    variant,
                    model,
                    t0.elapsed(),
                    &content[..content.len().min(80)],
                    reasoning.len(),
                    usage.prompt,
                    usage.completion
                );
                if content.trim().is_empty() && reasoning.trim().is_empty() {
                    println!("   ^ EMPTY CONTENT -> counted as failure");
                    fail += 1;
                } else {
                    pass += 1;
                }
            }
            Ok((payload, err, usage)) => {
                println!(
                    "[FAIL] {:?} | {} stream failure: err={:?} payload_some={} usage_in={}",
                    variant, model, err, payload.is_some(), usage.prompt
                );
                fail += 1;
            }
            Err(_) => {
                println!("[FAIL] {:?} | {} aggregate timed out after 120s", variant, model);
                fail += 1;
            }
        }
    }
    println!("TRAe REPLY VERIFY: pass={} fail={}", pass, fail);
    if fail > 0 {
        std::process::exit(2);
    }
}
