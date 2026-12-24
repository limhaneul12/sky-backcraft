//! Deletion blockers: live and protected references to the scope, active jobs and
//! paper sessions in it, and queued/running work whose held inputs intersect it.

use super::{
    DELETE_PREVIEW_EXAMPLES, DeleteBlocker, DeleteBlockerClass, DeleteEntryKind, DeleteResource,
    DeleteRetainedGroup, DeleteScope, LabError, Store, json_error, params, sql_error,
};
use backcraft_contracts::JobStatus;

impl Store {
    /// Direct live references to the seeded target that cascade removes.
    pub(super) fn live_reference_blockers(
        &self,
        resource: &DeleteResource,
    ) -> Result<Vec<DeleteBlocker>, LabError> {
        use DeleteResource as R;
        let mut blockers = Vec::new();
        let mut push_all = |rows: Vec<String>, reason: &str| {
            for reference in rows.iter().take(DELETE_PREVIEW_EXAMPLES) {
                blockers.push(DeleteBlocker {
                    class: DeleteBlockerClass::LiveReference,
                    reference: reference.clone(),
                    reason: reason.into(),
                });
            }
            if rows.len() > DELETE_PREVIEW_EXAMPLES {
                blockers.push(DeleteBlocker {
                    class: DeleteBlockerClass::LiveReference,
                    reference: format!("…({} more)", rows.len() - DELETE_PREVIEW_EXAMPLES),
                    reason: reason.into(),
                });
            }
        };
        match resource {
            R::Policy { .. } => {
                push_all(
                    self.string_column(
                        "SELECT plan_id FROM plan_policy_revisions WHERE policy_id IN (SELECT id FROM del_policies) ORDER BY plan_id",
                    )?,
                    "a frozen plan uses this policy; cascade removes the plan and its runs",
                );
                push_all(
                    self.string_column(
                        "SELECT run_id FROM run_models WHERE policy_id IN (SELECT id FROM del_policies) ORDER BY run_id",
                    )?,
                    "a run records models of this policy; cascade removes those runs",
                );
            }
            R::Dataset { .. } => {
                push_all(
                    self.string_column(
                        "SELECT plan_id FROM plan_datasets WHERE dataset_id IN (SELECT id FROM del_datasets) ORDER BY plan_id",
                    )?,
                    "a frozen plan includes this dataset; cascade removes the plan and its runs",
                );
                push_all(
                    self.string_column(
                        "SELECT a.job_id FROM job_attempts a JOIN job_attempt_dataset_outputs o ON o.attempt_id=a.id WHERE o.dataset_id IN (SELECT id FROM del_datasets) ORDER BY a.job_id",
                    )?,
                    "a job attempt published this dataset; cascade removes the job history",
                );
            }
            R::Job { .. } => {
                push_all(
                    self.string_column(
                        "SELECT o.dataset_id FROM job_attempt_dataset_outputs o WHERE o.attempt_id IN (SELECT id FROM del_attempts) ORDER BY o.dataset_id",
                    )?,
                    "this job published a dataset; cascade removes it",
                );
                push_all(
                    self.string_column(
                        "SELECT id FROM (SELECT o.run_id AS id FROM job_attempt_run_outputs o WHERE o.attempt_id IN (SELECT id FROM del_attempts) UNION SELECT r.id FROM runs r WHERE r.job_id IN (SELECT id FROM del_jobs) OR r.attempt_id IN (SELECT id FROM del_attempts) UNION SELECT p.id FROM portfolio_runs p JOIN job_attempts a ON json_extract(a.state_json, '$.output.run_id')=p.id WHERE a.id IN (SELECT id FROM del_attempts) AND json_extract(a.state_json, '$.output.kind')='PORTFOLIO') ORDER BY id",
                    )?,
                    "this job published a run; cascade removes it",
                );
                push_all(
                    self.string_column(
                        "SELECT o.artifact_id FROM job_attempt_artifact_outputs o WHERE o.attempt_id IN (SELECT id FROM del_attempts) ORDER BY o.artifact_id",
                    )?,
                    "this job published export artifacts; cascade removes them",
                );
            }
            R::Run { .. } => {
                push_all(
                    self.string_column(
                        "SELECT job_id FROM (SELECT job_id FROM runs WHERE id IN (SELECT id FROM del_runs) UNION SELECT a.job_id FROM job_attempts a WHERE json_extract(a.state_json, '$.output.kind')='PORTFOLIO' AND json_extract(a.state_json, '$.output.run_id') IN (SELECT id FROM del_runs)) ORDER BY job_id",
                    )?,
                    "the producing job attempt records this run as its output; cascade removes the job history",
                );
            }
            R::Artifact { .. } => {
                push_all(
                    self.string_column(
                        "SELECT a.job_id FROM job_attempts a JOIN job_attempt_artifact_outputs o ON o.attempt_id=a.id WHERE o.artifact_id IN (SELECT id FROM del_artifacts) ORDER BY a.job_id",
                    )?,
                    "a job attempt lists this artifact as its output; cascade removes the job history",
                );
            }
            R::Suite { .. } | R::Schedule { .. } | R::Backup { .. } | R::PaperSession { .. } => {}
        }
        Ok(blockers)
    }

    pub(super) fn protected_automation_blockers(
        &self,
        scope: &mut DeleteScope,
    ) -> Result<(), LabError> {
        let queries = [
            (
                "SELECT 'suite:' || c.suite_id FROM research_suite_cases c WHERE c.plan_id IN (SELECT id FROM del_plans) OR c.job_id IN (SELECT id FROM del_jobs) OR c.attempt_id IN (SELECT id FROM del_attempts) OR c.run_id IN (SELECT id FROM del_runs) ORDER BY c.suite_id,c.case_index",
                "a research suite retains this frozen lineage; preview-delete the suite first",
            ),
            (
                "SELECT 'schedule:' || f.schedule_id FROM schedule_fires f WHERE f.job_id IN (SELECT id FROM del_jobs) OR f.attempt_id IN (SELECT id FROM del_attempts) OR f.dataset_id IN (SELECT id FROM del_datasets) ORDER BY f.schedule_id,f.boundary_ms",
                "a collection schedule retains this fire lineage; preview-delete the schedule first",
            ),
            (
                "SELECT 'schedule:' || c.schedule_id FROM schedule_recovery_chunks c WHERE c.job_id IN (SELECT id FROM del_jobs) OR c.attempt_id IN (SELECT id FROM del_attempts) OR c.dataset_id IN (SELECT id FROM del_datasets) ORDER BY c.schedule_id,c.target_ms,c.chunk_index",
                "a collection schedule retains this recovery lineage; preview-delete the schedule first",
            ),
            (
                "SELECT 'schedule:' || s.id FROM collection_schedules s WHERE s.last_success_dataset_id IN (SELECT id FROM del_datasets) ORDER BY s.id",
                "a collection schedule retains this last-success dataset; preview-delete the schedule first",
            ),
            (
                "SELECT 'paper:' || p.session_id FROM paper_sessions p WHERE (p.policy_id IN (SELECT id FROM del_policies) OR p.policy_revision_id IN (SELECT id FROM del_revisions)) AND p.session_id NOT IN (SELECT id FROM del_paper_sessions) ORDER BY p.session_id",
                "a persistent paper session retains this frozen policy revision",
            ),
            (
                "SELECT 'automation:' || a.session_id FROM automation_sessions a WHERE json_extract(a.policy_ref_json, '$.policy_id') IN (SELECT id FROM del_policies) OR json_extract(a.policy_ref_json, '$.revision_id') IN (SELECT id FROM del_revisions) ORDER BY a.session_id",
                "a strategy automation session retains this frozen policy revision and execution history",
            ),
        ];
        for (sql, reason) in queries {
            let rows = self.string_column(sql)?;
            for reference in rows.iter().take(DELETE_PREVIEW_EXAMPLES) {
                scope.blockers.push(DeleteBlocker {
                    class: DeleteBlockerClass::ProtectedReference,
                    reference: reference.clone(),
                    reason: reason.into(),
                });
            }
            if rows.len() > DELETE_PREVIEW_EXAMPLES {
                scope.blockers.push(DeleteBlocker {
                    class: DeleteBlockerClass::ProtectedReference,
                    reference: format!("…({} more)", rows.len() - DELETE_PREVIEW_EXAMPLES),
                    reason: reason.into(),
                });
            }
        }
        Ok(())
    }

    fn string_column(&self, sql: &str) -> Result<Vec<String>, LabError> {
        let mut statement = self.connection.prepare(sql).map_err(sql_error)?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        Ok(rows)
    }

    /// Queued or running jobs anywhere in scope refuse deletion outright.
    pub(super) fn check_active_jobs(&self, scope: &mut DeleteScope) -> Result<(), LabError> {
        let queued = crate::storage::enum_text(&JobStatus::Queued)?;
        let running = crate::storage::enum_text(&JobStatus::Running)?;
        let mut statement = self.connection.prepare(
            "SELECT id FROM jobs WHERE current_status IN (?1, ?2) AND (
                id IN (SELECT id FROM del_jobs)
                OR id IN (SELECT job_id FROM research_suite_cases WHERE suite_id IN (SELECT id FROM del_suites) AND job_id IS NOT NULL)
                OR id IN (SELECT job_id FROM schedule_fires WHERE schedule_id IN (SELECT id FROM del_schedules) AND job_id IS NOT NULL)
                OR id IN (SELECT job_id FROM schedule_recovery_chunks WHERE schedule_id IN (SELECT id FROM del_schedules))
             ) ORDER BY id",
        ).map_err(sql_error)?;
        let rows = statement
            .query_map(params![queued, running], |row| row.get::<_, String>(0))
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        for job_id in rows {
            scope.blockers.push(DeleteBlocker {
                class: DeleteBlockerClass::ActiveJob,
                reference: format!("job:{job_id}"),
                reason: "queued/running work refuses deletion; cancel the job first and wait for a terminal state".into(),
            });
        }
        self.check_active_paper_sessions(scope)?;
        let retained = [
            (
                DeleteEntryKind::Policy,
                "SELECT COUNT(DISTINCT policy_id) FROM paper_sessions WHERE session_id IN (SELECT id FROM del_paper_sessions) AND policy_id NOT IN (SELECT id FROM del_policies)",
            ),
            (
                DeleteEntryKind::PolicyRevision,
                "SELECT COUNT(DISTINCT policy_revision_id) FROM paper_sessions WHERE session_id IN (SELECT id FROM del_paper_sessions) AND policy_revision_id NOT IN (SELECT id FROM del_revisions)",
            ),
            (
                DeleteEntryKind::Plan,
                "SELECT COUNT(DISTINCT plan_id) FROM research_suite_cases WHERE suite_id IN (SELECT id FROM del_suites) AND plan_id IS NOT NULL",
            ),
            (
                DeleteEntryKind::Job,
                "SELECT COUNT(DISTINCT job_id) FROM research_suite_cases WHERE suite_id IN (SELECT id FROM del_suites) AND job_id IS NOT NULL",
            ),
            (
                DeleteEntryKind::Attempt,
                "SELECT COUNT(DISTINCT attempt_id) FROM research_suite_cases WHERE suite_id IN (SELECT id FROM del_suites) AND attempt_id IS NOT NULL",
            ),
            (
                DeleteEntryKind::Run,
                "SELECT COUNT(DISTINCT run_id) FROM research_suite_cases WHERE suite_id IN (SELECT id FROM del_suites) AND run_id IS NOT NULL",
            ),
            (
                DeleteEntryKind::Job,
                "SELECT COUNT(*) FROM (
                    SELECT job_id FROM schedule_fires WHERE schedule_id IN (SELECT id FROM del_schedules) AND job_id IS NOT NULL
                    UNION SELECT job_id FROM schedule_recovery_chunks WHERE schedule_id IN (SELECT id FROM del_schedules)
                )",
            ),
            (
                DeleteEntryKind::Attempt,
                "SELECT COUNT(*) FROM (
                    SELECT attempt_id FROM schedule_fires WHERE schedule_id IN (SELECT id FROM del_schedules) AND attempt_id IS NOT NULL
                    UNION SELECT attempt_id FROM schedule_recovery_chunks WHERE schedule_id IN (SELECT id FROM del_schedules)
                )",
            ),
            (
                DeleteEntryKind::Dataset,
                "SELECT COUNT(*) FROM (
                    SELECT dataset_id AS id FROM schedule_fires WHERE schedule_id IN (SELECT id FROM del_schedules) AND dataset_id IS NOT NULL
                    UNION
                    SELECT dataset_id FROM schedule_recovery_chunks WHERE schedule_id IN (SELECT id FROM del_schedules) AND dataset_id IS NOT NULL
                    UNION
                    SELECT last_success_dataset_id FROM collection_schedules WHERE id IN (SELECT id FROM del_schedules) AND last_success_dataset_id IS NOT NULL
                 )",
            ),
        ];
        for (kind, sql) in retained {
            let count = self.scalar(sql)?;
            if count > 0 {
                if let Some(group) = scope
                    .retained_shared
                    .iter_mut()
                    .find(|group| group.kind == kind)
                {
                    group.count = group.count.saturating_add(count);
                } else {
                    scope
                        .retained_shared
                        .push(DeleteRetainedGroup { kind, count });
                }
            }
        }
        Ok(())
    }

    fn check_active_paper_sessions(&self, scope: &mut DeleteScope) -> Result<(), LabError> {
        let mut paper_statement = self
            .connection
            .prepare(
                "SELECT session_id, state FROM paper_sessions \
                 WHERE session_id IN (SELECT id FROM del_paper_sessions) AND state != 'STOPPED' \
                 ORDER BY session_id",
            )
            .map_err(sql_error)?;
        let active_papers = paper_statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        for (session_id, state) in active_papers {
            scope.blockers.push(DeleteBlocker {
                class: DeleteBlockerClass::ActiveJob,
                reference: format!("paper:{session_id}"),
                reason: format!(
                    "paper session is in {state} state and refuses deletion; stop the paper session first"
                ),
            });
        }
        Ok(())
    }

    /// Protect every input a queued/running consumer or claimed worker may still read.
    /// The runtime-owned hold remains authoritative across terminal commit and post-work.
    pub(super) fn check_active_job_inputs(&self, scope: &mut DeleteScope) -> Result<(), LabError> {
        let mut protected_jobs = std::collections::BTreeSet::new();
        for blocker in &scope.blockers {
            if blocker.class == DeleteBlockerClass::ActiveJob
                && let Some(id) = blocker.reference.strip_prefix("job:")
            {
                protected_jobs.insert(id.to_owned());
            }
        }

        for hold in self.active_job_input_holds.values() {
            if protected_jobs.contains(hold.job_id.as_str()) {
                continue;
            }
            if self.hold_intersects_scope(&hold.inputs, scope)? {
                push_active_input_blocker(scope, hold);
                protected_jobs.insert(hold.job_id.as_str().to_owned());
            }
        }

        let queued = crate::storage::enum_text(&JobStatus::Queued)?;
        let running = crate::storage::enum_text(&JobStatus::Running)?;
        let mut statement = self
            .connection
            .prepare(
                "SELECT id,payload_json FROM jobs WHERE current_status IN (?1,?2) \
                 ORDER BY id LIMIT 10",
            )
            .map_err(sql_error)?;
        let rows = statement
            .query_map(params![queued, running], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(sql_error)?;
        let active_jobs = rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)?;
        if active_jobs.len() > 9 {
            return Err(LabError::DataCorrupt(
                "durable job queue exceeds its bounded active input scan".into(),
            ));
        }
        for (job_id_text, payload_json) in active_jobs {
            if protected_jobs.contains(&job_id_text) {
                continue;
            }
            let payload: backcraft_contracts::JobPayload =
                serde_json::from_str(&payload_json).map_err(json_error)?;
            let job_id = backcraft_contracts::JobId::new(job_id_text.clone())?;
            let hold = crate::storage::research::job_inputs::active_hold(
                &self.connection,
                job_id,
                &payload,
            )?;
            if self.hold_intersects_scope(&hold.inputs, scope)? {
                push_active_input_blocker(scope, &hold);
                protected_jobs.insert(job_id_text);
            }
        }
        Ok(())
    }

    fn hold_intersects_scope(
        &self,
        inputs: &[crate::storage::research::job_inputs::JobInputRef],
        scope: &DeleteScope,
    ) -> Result<bool, LabError> {
        use crate::storage::research::job_inputs::JobInputRef;
        use DeleteResource as R;

        for input in inputs {
            let intersects = match input {
                JobInputRef::CollectionRequest(request_id) => self
                    .connection
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM del_requests WHERE id=?1)",
                        [request_id.as_str()],
                        |row| row.get::<_, bool>(0),
                    )
                    .map_err(sql_error)?,
                JobInputRef::Plan(plan_id) => scope.plans.iter().any(|id| id == plan_id.as_str()),
                JobInputRef::Resource(resource) => match resource {
                    R::Policy { policy_id } => {
                        scope.policies.iter().any(|id| id == policy_id.as_str())
                    }
                    R::Dataset { dataset_id } => {
                        scope.datasets.iter().any(|id| id == dataset_id.as_str())
                    }
                    R::Run { run_id } => scope.runs.iter().any(|id| id == run_id.as_str()),
                    R::Artifact { artifact_id } => {
                        scope.artifacts.iter().any(|id| id == artifact_id.as_str())
                    }
                    R::Job { job_id } => scope.jobs.iter().any(|id| id == job_id.as_str()),
                    R::Suite { .. }
                    | R::Schedule { .. }
                    | R::Backup { .. }
                    | R::PaperSession { .. } => false,
                },
            };
            if intersects {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

fn push_active_input_blocker(
    scope: &mut DeleteScope,
    hold: &crate::storage::research::job_inputs::ActiveJobInputHold,
) {
    scope.blockers.push(DeleteBlocker {
        class: DeleteBlockerClass::ActiveJob,
        reference: format!("job:{}", hold.job_id),
        reason: "queued/running work still owns inputs in this deletion scope; wait for its terminal readback and cleanup".into(),
    });
}
