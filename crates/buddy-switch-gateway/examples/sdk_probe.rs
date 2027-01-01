//! 诊断探针：打印 CN / Global 的客户端可执行文件、身份版本与图灵设备令牌获取结果。
//! 运行：cargo run -p buddy-switch-gateway --example sdk_probe

use buddy_switch_core::modules::auth_file::workbuddy_app_path_for;
use buddy_switch_core::modules::identity::resolve_chat_identity;
use buddy_switch_core::modules::region::Region;
use buddy_switch_core::modules::turing;
use std::time::Duration;

fn main() {
    for region in [Region::Cn, Region::Global] {
        let exe = workbuddy_app_path_for(region);
        let ident = resolve_chat_identity(region);
        let roots = buddy_switch_core::modules::process::workbuddy_install_roots_for(region);
        println!(
            "[{region:?}] exe={} exists={} | identity={} cli={:?}",
            exe.display(),
            exe.is_file(),
            ident.client_version,
            ident.cli_version
        );
        println!(
            "[{region:?}] install_roots({})={:?}",
            roots.len(),
            roots
        );
        let t0 = std::time::Instant::now();
        let ok = turing::prewarm(region);
        let token = turing::cached_device_token(region);
        println!(
            "[{region:?}] turing prewarm={} elapsed={:?} token_len={} prefix={:?}",
            ok,
            t0.elapsed(),
            token.as_ref().map(|t| t.len()).unwrap_or(0),
            token.as_ref().map(|t| &t[..t.len().min(14)])
        );
        let waited = turing::device_token_wait(region, Duration::from_secs(3));
        println!(
            "[{region:?}] device_token_wait={}",
            waited.map(|t| t.len()).unwrap_or(0)
        );
    }
}
