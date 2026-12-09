//! A blocked collection's reason reaches the public job record; other
//! blocked codes stay masked.

use super::*;
use crate::contracts::{AttemptId, FailureRecord, JobProgress, UtcTimestamp};

fn blocked(code: &str, message: &str) -> JobAttempt {
    JobAttempt {
        id: AttemptId::new("attempt-blocked-reason").expect("attempt id"),
        job_id: JobId::new("job-blocked-reason").expect("job id"),
        number: 1,
        input_digest: ContentHash::of_bytes(b"blocked-reason"),
        state: AttemptState::Blocked {
            ended_at: UtcTimestamp::parse_rfc3339("2026-12-09T16:37:28Z").expect("time"),
            reason: FailureRecord {
                code: code.into(),
                message: message.into(),
            },
            output: None,
        },
        progress: JobProgress {
            stage: "done".into(),
            committed_records: None,
            count_unit: None,
            last_committed_event_seq: None,
        },
    }
}

fn public_message(mut attempt: JobAttempt) -> String {
    sanitize_attempt(&mut attempt);
    match attempt.state {
        AttemptState::Blocked { reason, .. } => reason.message,
        other => panic!("unexpected state {other:?}"),
    }
}

#[test]
fn blocked_input_reason_is_public_and_other_blocked_codes_stay_masked() {
    let reason = "SOURCE_STARTS_AFTER_COVERAGE: KRW-BTC d1: first available candle is \
                  2017-09-25T00:00:00Z";
    assert_eq!(public_message(blocked("BLOCKED_INPUT", reason)), reason);
    assert_eq!(
        public_message(blocked("BLOCKED_EVIDENCE", "internal detail")),
        "required input is unavailable"
    );
}
