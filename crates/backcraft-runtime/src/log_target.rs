//! Log targets of the runtime's events: jobs, the coordinator, automation,
//! the realtime feed and collection.
//!
//! Every event names its target explicitly, so the `target` field of the JSON
//! log lines stays the same whichever crate the code lives in. The values are
//! `backcraft::` and the module path; `self_naming_tests` pins them.

pub(crate) const JOBS: &str = "backcraft::jobs";
pub(crate) const AUTOMATION_SERVICE: &str = "backcraft::jobs::automation_service";
pub(crate) const COORDINATOR: &str = "backcraft::jobs::coordinator";
pub(crate) const SCHEDULE_RECOVERY: &str = "backcraft::jobs::coordinator::schedule_recovery";
pub(crate) const REALTIME_RUNTIME: &str = "backcraft::jobs::realtime_runtime";
pub(crate) const RESEARCH_CONTROL: &str = "backcraft::jobs::research_control";
pub(crate) const REALTIME: &str = "backcraft::realtime";
pub(crate) const REALTIME_SOCKET: &str = "backcraft::realtime::runtime";
pub(crate) const INGEST_COLLECTION: &str = "backcraft::ingest::collection";
