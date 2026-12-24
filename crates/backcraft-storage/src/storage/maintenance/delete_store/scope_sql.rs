//! The deletion closure as SQL: temp scope tables, closure edges, shared-input
//! pruning, and the ordered row-count and delete statements over the scope.

/// Ordered child-first delete statements over the temp scope tables.
pub(super) const SCOPE_DELETES: &[&str] = &[
    // automation parents release links but retain ordinary plans/jobs/runs/datasets
    "DELETE FROM research_suite_cases WHERE id IN (SELECT id FROM del_suite_cases)",
    "DELETE FROM research_suite_folds WHERE suite_id IN (SELECT id FROM del_suites)",
    "DELETE FROM research_suites WHERE id IN (SELECT id FROM del_suites)",
    "DELETE FROM schedule_fires WHERE id IN (SELECT id FROM del_schedule_fires)",
    "DELETE FROM collection_schedules WHERE id IN (SELECT id FROM del_schedules)",
    "DELETE FROM managed_backups WHERE id IN (SELECT id FROM del_backups)",
    "DELETE FROM paper_request_receipts WHERE session_id IN (SELECT id FROM del_paper_sessions)",
    "DELETE FROM paper_session_events WHERE session_id IN (SELECT id FROM del_paper_sessions)",
    "DELETE FROM paper_market_checkpoints WHERE session_id IN (SELECT id FROM del_paper_sessions)",
    "DELETE FROM paper_sessions WHERE session_id IN (SELECT id FROM del_paper_sessions)",
    // job output join tables reference runs, artifacts, datasets, and attempts
    "DELETE FROM job_attempt_dataset_outputs WHERE attempt_id IN (SELECT id FROM del_attempts) OR dataset_id IN (SELECT id FROM del_datasets)",
    "DELETE FROM job_attempt_run_outputs WHERE attempt_id IN (SELECT id FROM del_attempts) OR run_id IN (SELECT id FROM del_runs)",
    "DELETE FROM job_attempt_artifact_outputs WHERE attempt_id IN (SELECT id FROM del_attempts) OR artifact_id IN (SELECT id FROM del_artifacts)",
    // run bundles
    "DELETE FROM run_artifacts WHERE id IN (SELECT id FROM del_artifacts) OR run_id IN (SELECT id FROM del_runs)",
    "DELETE FROM validation_results WHERE run_id IN (SELECT id FROM del_runs)",
    "DELETE FROM signal_source_bars WHERE signal_id IN (SELECT signal_id FROM signals WHERE run_id IN (SELECT id FROM del_runs))",
    "DELETE FROM episode_fills WHERE run_id IN (SELECT id FROM del_runs)",
    "DELETE FROM episode_orders WHERE run_id IN (SELECT id FROM del_runs)",
    "DELETE FROM fills WHERE run_id IN (SELECT id FROM del_runs)",
    "DELETE FROM episodes WHERE run_id IN (SELECT id FROM del_runs)",
    "DELETE FROM order_events WHERE run_id IN (SELECT id FROM del_runs)",
    "DELETE FROM orders WHERE run_id IN (SELECT id FROM del_runs)",
    "DELETE FROM order_identities WHERE run_id IN (SELECT id FROM del_runs)",
    "DELETE FROM signals WHERE run_id IN (SELECT id FROM del_runs)",
    "DELETE FROM account_marks WHERE run_id IN (SELECT id FROM del_runs)",
    "DELETE FROM episode_identities WHERE run_id IN (SELECT id FROM del_runs)",
    "DELETE FROM run_events WHERE run_id IN (SELECT id FROM del_runs)",
    "DELETE FROM run_model_comparisons WHERE run_id IN (SELECT id FROM del_runs)",
    "DELETE FROM run_models WHERE run_id IN (SELECT id FROM del_runs)",
    "DELETE FROM run_ledger_chunks WHERE run_id IN (SELECT id FROM del_runs)",
    "DELETE FROM runs WHERE id IN (SELECT id FROM del_runs)",
    // portfolio run bundles
    "DELETE FROM portfolio_projection_rows WHERE run_id IN (SELECT id FROM portfolio_runs WHERE id IN (SELECT id FROM del_runs) OR plan_id IN (SELECT id FROM del_plans))",
    "DELETE FROM portfolio_projection_meta WHERE run_id IN (SELECT id FROM portfolio_runs WHERE id IN (SELECT id FROM del_runs) OR plan_id IN (SELECT id FROM del_plans))",
    "DELETE FROM portfolio_facts WHERE run_id IN (SELECT id FROM portfolio_runs WHERE id IN (SELECT id FROM del_runs) OR plan_id IN (SELECT id FROM del_plans))",
    "DELETE FROM portfolio_runs WHERE id IN (SELECT id FROM del_runs) OR plan_id IN (SELECT id FROM del_plans)",
    // job history
    "DELETE FROM job_attempts WHERE job_id IN (SELECT id FROM del_jobs)",
    "DELETE FROM jobs WHERE id IN (SELECT id FROM del_jobs)",
    // frozen plans
    "DELETE FROM plan_policy_revisions WHERE plan_id IN (SELECT id FROM del_plans)",
    "DELETE FROM plan_datasets WHERE plan_id IN (SELECT id FROM del_plans)",
    "DELETE FROM plans WHERE id IN (SELECT id FROM del_plans)",
    // datasets
    "DELETE FROM quality_issue_raw_objects WHERE dataset_id IN (SELECT id FROM del_datasets)",
    "DELETE FROM quality_issues WHERE dataset_id IN (SELECT id FROM del_datasets)",
    "DELETE FROM dataset_observation_raw_objects WHERE dataset_id IN (SELECT id FROM del_datasets)",
    "DELETE FROM dataset_raw_objects WHERE dataset_id IN (SELECT id FROM del_datasets)",
    "DELETE FROM dataset_members WHERE dataset_id IN (SELECT id FROM del_datasets)",
    "DELETE FROM datasets WHERE id IN (SELECT id FROM del_datasets)",
    // collection provenance
    "DELETE FROM collection_page_members WHERE request_id IN (SELECT id FROM del_requests)",
    "DELETE FROM collection_pages WHERE request_id IN (SELECT id FROM del_requests)",
    "DELETE FROM collection_raw_objects WHERE request_id IN (SELECT id FROM del_requests)",
    "DELETE FROM collections WHERE request_id IN (SELECT id FROM del_requests)",
    // policies; the revision parent FK is deferrable, so the whole history
    // deletes inside one transaction regardless of revision order
    "DELETE FROM policy_revisions WHERE policy_id IN (SELECT id FROM del_policies)",
    "DELETE FROM policies WHERE policy_id IN (SELECT id FROM del_policies)",
    // shared-content cleanup
    "DELETE FROM observation_raw_objects WHERE observation_id IN (SELECT id FROM del_obs)",
    "DELETE FROM candle_observations WHERE id IN (SELECT id FROM del_obs)",
    "DELETE FROM raw_objects WHERE id IN (SELECT id FROM del_raws)",
];

/// Row-count queries mirroring `SCOPE_DELETES` for exact preview accounting.
pub(super) const SCOPE_COUNTS: &[&str] = &[
    "SELECT COUNT(*) FROM research_suite_cases WHERE id IN (SELECT id FROM del_suite_cases)",
    "SELECT COUNT(*) FROM research_suite_folds WHERE suite_id IN (SELECT id FROM del_suites)",
    "SELECT COUNT(*) FROM research_suites WHERE id IN (SELECT id FROM del_suites)",
    "SELECT COUNT(*) FROM schedule_fires WHERE id IN (SELECT id FROM del_schedule_fires)",
    "SELECT COUNT(*) FROM collection_schedules WHERE id IN (SELECT id FROM del_schedules)",
    "SELECT COUNT(*) FROM managed_backups WHERE id IN (SELECT id FROM del_backups)",
    "SELECT COUNT(*) FROM paper_request_receipts WHERE session_id IN (SELECT id FROM del_paper_sessions)",
    "SELECT COUNT(*) FROM paper_session_events WHERE session_id IN (SELECT id FROM del_paper_sessions)",
    "SELECT COUNT(*) FROM paper_market_checkpoints WHERE session_id IN (SELECT id FROM del_paper_sessions)",
    "SELECT COUNT(*) FROM paper_sessions WHERE session_id IN (SELECT id FROM del_paper_sessions)",
    "SELECT COUNT(*) FROM job_attempt_dataset_outputs WHERE attempt_id IN (SELECT id FROM del_attempts) OR dataset_id IN (SELECT id FROM del_datasets)",
    "SELECT COUNT(*) FROM job_attempt_run_outputs WHERE attempt_id IN (SELECT id FROM del_attempts) OR run_id IN (SELECT id FROM del_runs)",
    "SELECT COUNT(*) FROM job_attempt_artifact_outputs WHERE attempt_id IN (SELECT id FROM del_attempts) OR artifact_id IN (SELECT id FROM del_artifacts)",
    "SELECT COUNT(*) FROM run_artifacts WHERE id IN (SELECT id FROM del_artifacts) OR run_id IN (SELECT id FROM del_runs)",
    "SELECT COUNT(*) FROM validation_results WHERE run_id IN (SELECT id FROM del_runs)",
    "SELECT COUNT(*) FROM signal_source_bars WHERE signal_id IN (SELECT signal_id FROM signals WHERE run_id IN (SELECT id FROM del_runs))",
    "SELECT COUNT(*) FROM episode_fills WHERE run_id IN (SELECT id FROM del_runs)",
    "SELECT COUNT(*) FROM episode_orders WHERE run_id IN (SELECT id FROM del_runs)",
    "SELECT COUNT(*) FROM fills WHERE run_id IN (SELECT id FROM del_runs)",
    "SELECT COUNT(*) FROM episodes WHERE run_id IN (SELECT id FROM del_runs)",
    "SELECT COUNT(*) FROM order_events WHERE run_id IN (SELECT id FROM del_runs)",
    "SELECT COUNT(*) FROM orders WHERE run_id IN (SELECT id FROM del_runs)",
    "SELECT COUNT(*) FROM order_identities WHERE run_id IN (SELECT id FROM del_runs)",
    "SELECT COUNT(*) FROM signals WHERE run_id IN (SELECT id FROM del_runs)",
    "SELECT COUNT(*) FROM account_marks WHERE run_id IN (SELECT id FROM del_runs)",
    "SELECT COUNT(*) FROM episode_identities WHERE run_id IN (SELECT id FROM del_runs)",
    "SELECT COUNT(*) FROM run_events WHERE run_id IN (SELECT id FROM del_runs)",
    "SELECT COUNT(*) FROM run_model_comparisons WHERE run_id IN (SELECT id FROM del_runs)",
    "SELECT COUNT(*) FROM run_models WHERE run_id IN (SELECT id FROM del_runs)",
    "SELECT COUNT(*) FROM run_ledger_chunks WHERE run_id IN (SELECT id FROM del_runs)",
    "SELECT COUNT(*) FROM runs WHERE id IN (SELECT id FROM del_runs)",
    "SELECT COUNT(*) FROM portfolio_projection_rows WHERE run_id IN (SELECT id FROM portfolio_runs WHERE id IN (SELECT id FROM del_runs) OR plan_id IN (SELECT id FROM del_plans))",
    "SELECT COUNT(*) FROM portfolio_projection_meta WHERE run_id IN (SELECT id FROM portfolio_runs WHERE id IN (SELECT id FROM del_runs) OR plan_id IN (SELECT id FROM del_plans))",
    "SELECT COUNT(*) FROM portfolio_facts WHERE run_id IN (SELECT id FROM portfolio_runs WHERE id IN (SELECT id FROM del_runs) OR plan_id IN (SELECT id FROM del_plans))",
    "SELECT COUNT(*) FROM portfolio_runs WHERE id IN (SELECT id FROM del_runs) OR plan_id IN (SELECT id FROM del_plans)",
    "SELECT COUNT(*) FROM job_attempts WHERE job_id IN (SELECT id FROM del_jobs)",
    "SELECT COUNT(*) FROM jobs WHERE id IN (SELECT id FROM del_jobs)",
    "SELECT COUNT(*) FROM plan_policy_revisions WHERE plan_id IN (SELECT id FROM del_plans)",
    "SELECT COUNT(*) FROM plan_datasets WHERE plan_id IN (SELECT id FROM del_plans)",
    "SELECT COUNT(*) FROM plans WHERE id IN (SELECT id FROM del_plans)",
    "SELECT COUNT(*) FROM quality_issue_raw_objects WHERE dataset_id IN (SELECT id FROM del_datasets)",
    "SELECT COUNT(*) FROM quality_issues WHERE dataset_id IN (SELECT id FROM del_datasets)",
    "SELECT COUNT(*) FROM dataset_observation_raw_objects WHERE dataset_id IN (SELECT id FROM del_datasets)",
    "SELECT COUNT(*) FROM dataset_raw_objects WHERE dataset_id IN (SELECT id FROM del_datasets)",
    "SELECT COUNT(*) FROM dataset_members WHERE dataset_id IN (SELECT id FROM del_datasets)",
    "SELECT COUNT(*) FROM datasets WHERE id IN (SELECT id FROM del_datasets)",
    "SELECT COUNT(*) FROM collection_page_members WHERE request_id IN (SELECT id FROM del_requests)",
    "SELECT COUNT(*) FROM collection_pages WHERE request_id IN (SELECT id FROM del_requests)",
    "SELECT COUNT(*) FROM collection_raw_objects WHERE request_id IN (SELECT id FROM del_requests)",
    "SELECT COUNT(*) FROM collections WHERE request_id IN (SELECT id FROM del_requests)",
    "SELECT COUNT(*) FROM policy_revisions WHERE policy_id IN (SELECT id FROM del_policies)",
    "SELECT COUNT(*) FROM policies WHERE policy_id IN (SELECT id FROM del_policies)",
    "SELECT COUNT(*) FROM observation_raw_objects WHERE observation_id IN (SELECT id FROM del_obs)",
    "SELECT COUNT(*) FROM candle_observations WHERE id IN (SELECT id FROM del_obs)",
    "SELECT COUNT(*) FROM raw_objects WHERE id IN (SELECT id FROM del_raws)",
];

pub(super) const SCOPE_TABLE_SQL: &str = "\
DROP TABLE IF EXISTS temp.del_policies;
CREATE TEMP TABLE del_policies(id TEXT PRIMARY KEY);
DROP TABLE IF EXISTS temp.del_revisions;
CREATE TEMP TABLE del_revisions(id TEXT PRIMARY KEY);
DROP TABLE IF EXISTS temp.del_plans;
CREATE TEMP TABLE del_plans(id TEXT PRIMARY KEY);
DROP TABLE IF EXISTS temp.del_jobs;
CREATE TEMP TABLE del_jobs(id TEXT PRIMARY KEY);
DROP TABLE IF EXISTS temp.del_attempts;
CREATE TEMP TABLE del_attempts(id TEXT PRIMARY KEY);
DROP TABLE IF EXISTS temp.del_runs;
CREATE TEMP TABLE del_runs(id TEXT PRIMARY KEY);
DROP TABLE IF EXISTS temp.del_datasets;
CREATE TEMP TABLE del_datasets(id TEXT PRIMARY KEY);
DROP TABLE IF EXISTS temp.del_artifacts;
CREATE TEMP TABLE del_artifacts(id TEXT PRIMARY KEY);
DROP TABLE IF EXISTS temp.del_requests;
CREATE TEMP TABLE del_requests(id TEXT PRIMARY KEY);
DROP TABLE IF EXISTS temp.del_obs;
CREATE TEMP TABLE del_obs(id TEXT PRIMARY KEY);
DROP TABLE IF EXISTS temp.del_raws;
CREATE TEMP TABLE del_raws(id TEXT PRIMARY KEY);
DROP TABLE IF EXISTS temp.del_suites;
CREATE TEMP TABLE del_suites(id TEXT PRIMARY KEY);
DROP TABLE IF EXISTS temp.del_suite_cases;
CREATE TEMP TABLE del_suite_cases(id TEXT PRIMARY KEY);
DROP TABLE IF EXISTS temp.del_schedules;
CREATE TEMP TABLE del_schedules(id TEXT PRIMARY KEY);
DROP TABLE IF EXISTS temp.del_schedule_fires;
CREATE TEMP TABLE del_schedule_fires(id TEXT PRIMARY KEY);
DROP TABLE IF EXISTS temp.del_backups;
CREATE TEMP TABLE del_backups(id TEXT PRIMARY KEY);
DROP TABLE IF EXISTS temp.del_paper_sessions;
CREATE TEMP TABLE del_paper_sessions(id TEXT PRIMARY KEY);
CREATE INDEX IF NOT EXISTS idx_fk_observation_raw_objects_raw ON observation_raw_objects(raw_object_id);
CREATE INDEX IF NOT EXISTS idx_fk_collection_page_members_obs ON collection_page_members(observation_id);
CREATE INDEX IF NOT EXISTS idx_fk_dataset_members_obs ON dataset_members(observation_id);
CREATE INDEX IF NOT EXISTS idx_fk_dataset_raw_objects_raw ON dataset_raw_objects(raw_object_id);
CREATE INDEX IF NOT EXISTS idx_fk_dataset_obs_raw_objects_obs ON dataset_observation_raw_objects(observation_id);
CREATE INDEX IF NOT EXISTS idx_fk_dataset_obs_raw_objects_raw ON dataset_observation_raw_objects(raw_object_id);
CREATE INDEX IF NOT EXISTS idx_fk_quality_issue_raw_objects_raw ON quality_issue_raw_objects(raw_object_id);
CREATE INDEX IF NOT EXISTS idx_fk_collection_raw_objects_raw ON collection_raw_objects(raw_object_id);
CREATE INDEX IF NOT EXISTS idx_fk_signal_source_bars_obs ON signal_source_bars(observation_id);
CREATE INDEX IF NOT EXISTS idx_fk_fills_source_bar ON fills(source_bar_id);
CREATE INDEX IF NOT EXISTS idx_fk_account_marks_source_bar ON account_marks(source_bar_id);
CREATE INDEX IF NOT EXISTS idx_fk_automation_candles_obs ON automation_candles(observation_id);
CREATE INDEX IF NOT EXISTS idx_fk_paper_market_checkpoints_market ON paper_market_checkpoints(market);
CREATE INDEX IF NOT EXISTS idx_fk_absence_pending_pre_anchor ON provider_absence_pending_reads(pre_anchor_id);
CREATE INDEX IF NOT EXISTS idx_fk_absence_pending_post_anchor ON provider_absence_pending_reads(post_anchor_id);
CREATE INDEX IF NOT EXISTS idx_fk_absence_pending_conflict_obs ON provider_absence_pending_reads(conflict_observation_id);
CREATE INDEX IF NOT EXISTS idx_fk_absence_pending_first_raw ON provider_absence_pending_reads(first_raw_object_id);
CREATE INDEX IF NOT EXISTS idx_fk_absence_pending_conflict_raw ON provider_absence_pending_reads(conflict_raw_object_id);
CREATE INDEX IF NOT EXISTS idx_fk_absence_spans_first_raw ON provider_absence_spans(first_raw_object_id);
CREATE INDEX IF NOT EXISTS idx_fk_absence_spans_second_raw ON provider_absence_spans(second_raw_object_id);
CREATE INDEX IF NOT EXISTS idx_fk_absence_conflicts_obs ON provider_absence_conflicts(observation_id);
CREATE INDEX IF NOT EXISTS idx_fk_absence_conflicts_raw ON provider_absence_conflicts(raw_object_id);
CREATE INDEX IF NOT EXISTS idx_fk_recovery_pages_raw ON provider_feed_recovery_pages(raw_object_id);";

/// Observations still referenced by survivors are retained, never deleted.
pub(super) const PRUNE_SHARED_OBSERVATIONS_SQL: &str = "DELETE FROM del_obs WHERE
 EXISTS (SELECT 1 FROM dataset_members m WHERE m.observation_id=del_obs.id AND m.dataset_id NOT IN (SELECT id FROM del_datasets))
 OR EXISTS (SELECT 1 FROM signal_source_bars s JOIN signals sg ON sg.signal_id=s.signal_id WHERE s.observation_id=del_obs.id AND sg.run_id NOT IN (SELECT id FROM del_runs))
 OR EXISTS (SELECT 1 FROM fills f WHERE f.source_bar_id=del_obs.id AND f.run_id NOT IN (SELECT id FROM del_runs))
 OR EXISTS (SELECT 1 FROM account_marks am WHERE am.source_bar_id=del_obs.id AND am.run_id NOT IN (SELECT id FROM del_runs))
 OR EXISTS (SELECT 1 FROM collection_page_members pm WHERE pm.observation_id=del_obs.id AND pm.request_id NOT IN (SELECT id FROM del_requests))
 OR EXISTS (SELECT 1 FROM automation_candles ac WHERE ac.observation_id=del_obs.id)
 OR EXISTS (SELECT 1 FROM provider_absence_pending_reads pap WHERE pap.pre_anchor_id=del_obs.id OR pap.post_anchor_id=del_obs.id OR pap.conflict_observation_id=del_obs.id)
 OR EXISTS (SELECT 1 FROM provider_absence_conflicts pac WHERE pac.observation_id=del_obs.id)
 OR EXISTS (SELECT 1 FROM candle_observations co JOIN provider_feed_recovery_cursors pfrc ON pfrc.market=co.market AND pfrc.interval=co.interval WHERE co.id=del_obs.id AND (json_extract(pfrc.accepted_anchor_json, '$.observation_id')=del_obs.id OR json_extract(pfrc.last_recovered_tip_json, '$.observation_id')=del_obs.id))
 OR EXISTS (SELECT 1 FROM candle_observations co JOIN paper_market_checkpoints pmc ON pmc.market=co.market WHERE co.id=del_obs.id AND pmc.session_id NOT IN (SELECT id FROM del_paper_sessions));";

/// Raw objects still referenced by survivors are retained, never deleted.
pub(super) const PRUNE_SHARED_RAWS_SQL: &str = "DELETE FROM del_raws WHERE
 EXISTS (SELECT 1 FROM dataset_raw_objects r WHERE r.raw_object_id=del_raws.id AND r.dataset_id NOT IN (SELECT id FROM del_datasets))
 OR EXISTS (SELECT 1 FROM quality_issue_raw_objects q WHERE q.raw_object_id=del_raws.id AND q.dataset_id NOT IN (SELECT id FROM del_datasets))
 OR EXISTS (SELECT 1 FROM observation_raw_objects o WHERE o.raw_object_id=del_raws.id AND o.observation_id NOT IN (SELECT id FROM del_obs))
 OR EXISTS (SELECT 1 FROM collection_raw_objects c WHERE c.raw_object_id=del_raws.id AND c.request_id NOT IN (SELECT id FROM del_requests))
 OR EXISTS (SELECT 1 FROM collection_pages p WHERE p.raw_object_id=del_raws.id AND p.request_id NOT IN (SELECT id FROM del_requests))
 OR EXISTS (SELECT 1 FROM provider_absence_pending_reads WHERE first_raw_object_id=del_raws.id OR conflict_raw_object_id=del_raws.id)
 OR EXISTS (SELECT 1 FROM provider_absence_spans WHERE first_raw_object_id=del_raws.id OR second_raw_object_id=del_raws.id)
 OR EXISTS (SELECT 1 FROM provider_absence_conflicts WHERE raw_object_id=del_raws.id)
 OR EXISTS (SELECT 1 FROM provider_feed_recovery_pages WHERE raw_object_id=del_raws.id);";

/// Closure-expansion edges; each `INSERT..SELECT` returns newly added rows.
pub(super) const SCOPE_EDGES: &[&str] = &[
    // automation parents own links only; ordinary linked resources survive
    "INSERT OR IGNORE INTO del_suite_cases SELECT id FROM research_suite_cases WHERE suite_id IN (SELECT id FROM del_suites)",
    "INSERT OR IGNORE INTO del_schedule_fires SELECT id FROM schedule_fires WHERE schedule_id IN (SELECT id FROM del_schedules)",
    // runs -> owning jobs; plans -> their runs
    "INSERT OR IGNORE INTO del_runs SELECT id FROM runs WHERE plan_id IN (SELECT id FROM del_plans)",
    "INSERT OR IGNORE INTO del_runs SELECT id FROM portfolio_runs WHERE plan_id IN (SELECT id FROM del_plans)",
    "INSERT OR IGNORE INTO del_jobs SELECT job_id FROM runs WHERE id IN (SELECT id FROM del_runs)",
    "INSERT OR IGNORE INTO del_jobs SELECT a.job_id FROM job_attempts a WHERE json_extract(a.state_json, '$.output.kind')='PORTFOLIO' AND json_extract(a.state_json, '$.output.run_id') IN (SELECT id FROM del_runs)",
    // jobs -> attempts -> outputs
    "INSERT OR IGNORE INTO del_attempts SELECT id FROM job_attempts WHERE job_id IN (SELECT id FROM del_jobs)",
    "INSERT OR IGNORE INTO del_runs SELECT run_id FROM job_attempt_run_outputs WHERE attempt_id IN (SELECT id FROM del_attempts)",
    "INSERT OR IGNORE INTO del_runs SELECT id FROM runs WHERE job_id IN (SELECT id FROM del_jobs) OR attempt_id IN (SELECT id FROM del_attempts)",
    "INSERT OR IGNORE INTO del_runs SELECT p.id FROM portfolio_runs p JOIN job_attempts a ON json_extract(a.state_json, '$.output.run_id')=p.id WHERE a.id IN (SELECT id FROM del_attempts) AND json_extract(a.state_json, '$.output.kind')='PORTFOLIO'",
    "INSERT OR IGNORE INTO del_datasets SELECT dataset_id FROM job_attempt_dataset_outputs WHERE attempt_id IN (SELECT id FROM del_attempts)",
    "INSERT OR IGNORE INTO del_artifacts SELECT artifact_id FROM job_attempt_artifact_outputs WHERE attempt_id IN (SELECT id FROM del_attempts)",
    // dataset consumers
    "INSERT OR IGNORE INTO del_plans SELECT plan_id FROM plan_datasets WHERE dataset_id IN (SELECT id FROM del_datasets)",
    // jobs whose collected/verified outputs are in scope
    "INSERT OR IGNORE INTO del_jobs SELECT a.job_id FROM job_attempts a JOIN job_attempt_dataset_outputs o ON o.attempt_id=a.id WHERE o.dataset_id IN (SELECT id FROM del_datasets)",
    "INSERT OR IGNORE INTO del_jobs SELECT a.job_id FROM job_attempts a JOIN job_attempt_artifact_outputs o ON o.attempt_id=a.id WHERE o.artifact_id IN (SELECT id FROM del_artifacts)",
    // artifacts of scope runs
    "INSERT OR IGNORE INTO del_artifacts SELECT id FROM run_artifacts WHERE run_id IN (SELECT id FROM del_runs)",
    // policy consumers
    "INSERT OR IGNORE INTO del_runs SELECT run_id FROM run_models WHERE policy_id IN (SELECT id FROM del_policies)",
    "INSERT OR IGNORE INTO del_plans SELECT plan_id FROM plan_policy_revisions WHERE policy_id IN (SELECT id FROM del_policies)",
];
