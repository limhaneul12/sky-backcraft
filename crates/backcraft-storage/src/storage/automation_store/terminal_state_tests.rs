//! The terminal session states the LIVE roster orders last are derived from
//! the one classification that also decides whether a session can stop.

use super::*;

#[test]
fn only_a_stopped_session_is_terminal_and_the_sql_list_follows() {
    let states = [
        AutomationSessionState::Running,
        AutomationSessionState::Paused,
        AutomationSessionState::Stopped,
        AutomationSessionState::NeedsReconciliation,
        AutomationSessionState::BlockedApproval,
        AutomationSessionState::Faulted,
    ];
    for state in states {
        assert_eq!(parse_state(state_name(state)).expect("stored name"), state);
        assert_eq!(
            is_terminal_session_state(state),
            state == AutomationSessionState::Stopped,
            "{state:?}"
        );
    }
    assert_eq!(terminal_state_names_json().expect("json"), r#"["STOPPED"]"#);
}
