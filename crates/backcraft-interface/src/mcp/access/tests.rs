use super::*;
use crate::mcp::{tool_minimal_invocation_example, tool_side_effect_profile};

#[test]
fn private_realtime_restart_is_only_exposed_to_native_desktop() {
    for exposure in [
        McpExposure::Desktop,
        McpExposure::Local,
        McpExposure::PublicNoAuth,
        McpExposure::Bearer,
        McpExposure::OAuth,
    ] {
        let mut router = LabMcpService::tool_router();
        apply_tool_exposure_policy(exposure, &mut router);
        assert_eq!(
            router.map.contains_key("realtime_private_restart"),
            matches!(exposure, McpExposure::Desktop),
            "unexpected private restart exposure for {exposure:?}"
        );
    }

    assert_eq!(
        tool_minimal_invocation_example("realtime_private_restart"),
        Some(serde_json::json!({}))
    );
    let profile = tool_side_effect_profile("realtime_private_restart")
        .expect("restart tool should declare its runtime side effect");
    assert!(!profile.read_only_hint);
    assert!(!profile.destructive_hint);
    assert!(!profile.idempotent_hint);
    assert!(profile.open_world_hint);
    assert!(profile.mutates_state);
}
