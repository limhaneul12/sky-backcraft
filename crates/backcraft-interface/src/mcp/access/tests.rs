use crate::mcp::{tool_minimal_invocation_example, tool_side_effect_profile};

#[test]
fn private_realtime_restart_declares_its_example_and_side_effects() {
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
