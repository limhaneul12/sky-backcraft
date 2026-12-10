//! Log targets of the runtime's events: jobs, the coordinator, automation,
//! the realtime feed and collection.
//!
//! Every event names its target explicitly, so the `target` field of the JSON
//! log lines stays the same whichever crate the code lives in. The values are
//! the module paths the events had in `spot-lab`; `self_naming_tests` pins them.

pub(crate) const JOBS: &str = "spot_lab::jobs";
pub(crate) const AUTOMATION_SERVICE: &str = "spot_lab::jobs::automation_service";
pub(crate) const COORDINATOR: &str = "spot_lab::jobs::coordinator";
pub(crate) const SCHEDULE_RECOVERY: &str = "spot_lab::jobs::coordinator::schedule_recovery";
pub(crate) const REALTIME_RUNTIME: &str = "spot_lab::jobs::realtime_runtime";
pub(crate) const RESEARCH_CONTROL: &str = "spot_lab::jobs::research_control";
pub(crate) const REALTIME: &str = "spot_lab::realtime";
pub(crate) const REALTIME_SOCKET: &str = "spot_lab::realtime::runtime";
pub(crate) const INGEST_COLLECTION: &str = "spot_lab::ingest::collection";
