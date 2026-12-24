//! A blocked collection's reason reaches the public job record; other
//! blocked codes stay masked.

use super::*;
use crate::contracts::{AttemptId, ContentHash, FailureRecord, JobId, JobProgress, UtcTimestamp};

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

/// Source files outside tests that may spell the `BLOCKED_INPUT` code, and
/// why each is allowed. The sanitizer publishes that code's message verbatim,
/// so every writer must build it from fixed text or public request and
/// dataset facts. A new writer fails this test until it is reviewed here.
const BLOCKED_INPUT_SITES: &[(&str, &str)] = &[
    (
        "backcraft-interface/src/mcp/public_job.rs",
        "the sanitizer itself",
    ),
    (
        "backcraft-runtime/src/jobs/collection_reason.rs",
        "collection reason: the caller's request and its dataset's public quality issues",
    ),
    (
        "backcraft-runtime/src/jobs/run_execution.rs",
        "terminal_state: fixed text",
    ),
];

fn rust_sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read source dir") {
        let path = entry.expect("dir entry").path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if path.is_dir() {
            if name != "tests" && name != "target" {
                rust_sources(&path, out);
            }
        } else if path.extension().is_some_and(|extension| extension == "rs")
            && name != "tests.rs"
            && !name.ends_with("_tests.rs")
        {
            out.push(path);
        }
    }
}

#[test]
fn every_published_blocked_input_writer_is_reviewed() {
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir");
    let mut files = Vec::new();
    rust_sources(crates, &mut files);
    let mut writers = files
        .iter()
        .filter(|path| {
            std::fs::read_to_string(path)
                .expect("read source")
                .contains("\"BLOCKED_INPUT\"")
        })
        .map(|path| {
            path.strip_prefix(crates)
                .expect("under crates")
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect::<Vec<_>>();
    writers.sort();
    let reviewed = BLOCKED_INPUT_SITES
        .iter()
        .map(|(path, _)| (*path).to_owned())
        .collect::<Vec<_>>();
    assert_eq!(writers, reviewed);
}
