//! One-pass run chart bundle inputs: summary, selected-model costs, sampled
//! equity, drawdown, mark and dataset close prices, fills and blocked signals.

use super::super::codec::{enum_text, json_error, sql_error, timestamp_from_ms};
use super::super::{
    EquityChartProjection, ModelCostSummary, ModelResultSummary, RunResultSummary, Store,
    research::equity_chart, research::ledger_seal, research::query_read,
};
use backcraft_contracts::{DatasetId, LabError, MarketId, UtcTimestamp};
use rusqlite::params;
use serde::Deserialize;
use std::collections::BTreeMap;

impl Store {
    /// Load summary, selected-model costs, sampled equity projection, exact max drawdown,
    /// dataset/fallback mark close prices, fills, and blocked signal timestamps in one pass.
    ///
    /// # Errors
    /// Reports unknown run/model IDs, invalid `max_points`, corrupt stored JSON/chunks, or SQLite failure.
    pub fn load_run_chart_bundle_inputs(
        &self,
        run_id: &backcraft_contracts::RunId,
        requested_model_id: Option<&backcraft_contracts::ModelId>,
        preferred_policy_id: Option<&backcraft_contracts::PolicyId>,
        max_points: u32,
    ) -> Result<RunChartBundleInputs, LabError> {
        let header = self
            .load_run_header(run_id)?
            .ok_or_else(|| LabError::InvalidConfig("unknown run ID".into()))?;
        let plan = self
            .load_plan(&header.plan_id)?
            .ok_or_else(|| LabError::DataCorrupt("run summary plan is missing".into()))?;
        let ledger_state = ledger_seal::read_run_ledger_state(self, run_id)?;
        let mut models = query_read::query_models(self, run_id, plan.resolved.spec.initial_cash)?;
        if models.len() > backcraft_contracts::MAX_MODELS
            || models.len() != plan.resolved.admissions.len()
        {
            return Err(LabError::DataCorrupt(
                "run summary model catalog differs from the frozen plan".into(),
            ));
        }
        let selected_header =
            select_chart_bundle_model(&models, requested_model_id, preferred_policy_id)
                .ok_or_else(|| LabError::InvalidConfig("run has no models".into()))?
                .clone();
        equity_chart::validate_equity_chart_max_points(max_points)?;

        let selected_model_id = selected_header.model_id.clone();
        let dataset_closes =
            self.load_plan_market_closes(&plan.resolved, &selected_header.market)?;
        let capture_mark_prices = dataset_closes.is_empty();

        let folded = if ledger_state == ledger_seal::RunLedgerState::Compacted {
            self.load_compacted_chart_bundle_parts(
                run_id,
                &mut models,
                &selected_header,
                max_points,
                capture_mark_prices,
            )?
        } else {
            self.load_detail_chart_bundle_parts(
                run_id,
                &mut models,
                &selected_header,
                max_points,
                capture_mark_prices,
            )?
        };

        let (validations, validation_truncated_reason) =
            query_read::query_validations(self, run_id)?;
        let artifact_count = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM run_artifacts WHERE run_id=?1",
                [run_id.as_str()],
                |row| row.get::<_, i64>(0),
            )
            .map_err(sql_error)
            .and_then(|value| {
                u64::try_from(value)
                    .map_err(|_| LabError::DataCorrupt("negative artifact count".into()))
            })?;
        let warnings = backcraft_research::planning::latency_rounding_warning(&plan.resolved.spec)
            .into_iter()
            .collect();
        let summary = RunResultSummary {
            run_id: run_id.clone(),
            job_id: header.manifest.job_id,
            attempt_id: header.manifest.attempt_id,
            plan_id: header.plan_id,
            state: header.state,
            input_digest: plan.resolved.input_digest,
            semantic_digest: header.semantic_digest,
            policy_revisions: plan
                .resolved
                .policy_revisions
                .into_iter()
                .map(|revision| revision.reference)
                .collect(),
            last_event_seq: header.last_committed_event_seq,
            models,
            validations,
            validation_truncated_reason,
            artifact_count,
            warnings,
        };

        Ok(RunChartBundleInputs {
            summary,
            selected_model_id,
            model_costs: folded.model_costs,
            equity_chart: folded.equity_chart,
            worst_drawdown_abs: folded.mark_stats.worst_drawdown_abs,
            mark_time_bounds: folded.mark_stats.time_bounds(),
            fallback_mark_prices: folded.mark_stats.fallback_prices,
            dataset_closes,
            fills: folded.fills,
            blocked_signal_times: folded.blocked_signal_times,
        })
    }

    #[expect(
        clippy::too_many_lines,
        reason = "single streaming pass over sealed chunks folds summary costs, sampled equity, drawdown, fills, and blocked signals together"
    )]
    fn load_compacted_chart_bundle_parts(
        &self,
        run_id: &backcraft_contracts::RunId,
        models: &mut [ModelResultSummary],
        selected_header: &ModelResultSummary,
        max_points: u32,
        capture_mark_prices: bool,
    ) -> Result<FoldedChartBundleParts, LabError> {
        let selected_model_id = &selected_header.model_id;
        let expected_mark_count = selected_header.account_mark_count;
        let mut cost_facts = BTreeMap::new();
        for model in models.iter() {
            if model.status == Some(backcraft_contracts::ModelStatus::Completed)
                || model.model_id == *selected_model_id
            {
                cost_facts.insert(
                    model.model_id.clone(),
                    query_read::ModelCostFacts::default(),
                );
            }
        }

        let mut mark_line_count = 0_u64;
        let mut previous_sequence = None;
        let mut noncanonical = false;
        let mut mark_deserialize_error = None;
        let mut mark_validation_error = None;
        let mut previous_mark_sequence = None;
        let mut sampler = usize::try_from(expected_mark_count)
            .ok()
            .map(|count| equity_chart::StreamingExtremaSampler::new(count, max_points as usize));
        let mut mark_stats = ChartMarkFold::default();
        let mut blocked_signals_seq: Vec<(u64, UtcTimestamp)> = Vec::new();
        let mut signal_parse_error: Option<LabError> = None;

        if !self.visit_run_ledger_lines_borrowed(run_id, |line| {
            if line.model_id.as_ref() != selected_model_id.as_str() {
                if let Some(facts) = cost_facts.get_mut(line.model_id.as_ref()) {
                    facts.observe_borrowed(line.section, line.event_seq, line.record_json);
                }
                return;
            }
            match line.section {
                backcraft_contracts::LedgerSection::Equity => {
                    if previous_sequence.is_some_and(|prev| line.event_seq < prev) {
                        noncanonical = true;
                    }
                    previous_sequence = Some(line.event_seq);
                    if noncanonical {
                        if let Some(facts) = cost_facts.get_mut(selected_model_id.as_str()) {
                            facts.observe_borrowed(line.section, line.event_seq, line.record_json);
                        }
                        return;
                    }
                    mark_line_count = mark_line_count.saturating_add(1);
                    if mark_deserialize_error.is_some() {
                        return;
                    }
                    let mark = match serde_json::from_str::<backcraft_contracts::AccountMark>(
                        line.record_json,
                    ) {
                        Ok(mark) => mark,
                        Err(error) => {
                            mark_deserialize_error = Some(json_error(error));
                            return;
                        }
                    };
                    if let Some(facts) = cost_facts.get_mut(selected_model_id.as_str()) {
                        facts.observe_parsed_mark(line.event_seq, &mark);
                    }
                    if mark_validation_error.is_none() {
                        mark_validation_error = equity_chart::validate_next_mark(
                            run_id,
                            selected_model_id,
                            &mark,
                            Some(line.event_seq),
                            previous_mark_sequence,
                        )
                        .err();
                        if mark_validation_error.is_none() {
                            previous_mark_sequence = Some(mark.context.event_seq);
                        }
                    }
                    if mark_validation_error.is_none() {
                        mark_stats.observe(&mark, capture_mark_prices);
                        if mark_line_count <= expected_mark_count
                            && let Some(sampler) = sampler.as_mut()
                        {
                            let (eq, dd) = (mark.equity.get(), mark.drawdown.get());
                            sampler.push(mark, eq, dd);
                        }
                    }
                }
                backcraft_contracts::LedgerSection::Fills => {
                    if let Some(facts) = cost_facts.get_mut(selected_model_id.as_str()) {
                        facts.observe_fill(line.event_seq, line.record_json);
                    }
                }
                backcraft_contracts::LedgerSection::Signals if signal_parse_error.is_none() => {
                    match serde_json::from_str::<SignalChartMarkerRow>(line.record_json)
                        .map_err(json_error)
                    {
                        Ok(row) => {
                            if row.is_blocked() {
                                blocked_signals_seq.push((line.event_seq, row.signal_time));
                            }
                        }
                        Err(error) => signal_parse_error = Some(error),
                    }
                }
                _ => {}
            }
        })? {
            return Err(LabError::DataCorrupt(
                "compacted run has no ledger chunks".into(),
            ));
        }

        if let Some(error) = signal_parse_error {
            return Err(error);
        }

        let (total_count, records) = if noncanonical {
            let marks =
                equity_chart::load_compacted_marks_fallback(self, run_id, selected_model_id)?;
            let total_count = u64::try_from(marks.len())
                .map_err(|_| LabError::ResourceLimit("account mark count exceeds u64".into()))?;
            if total_count != expected_mark_count {
                return Err(LabError::DataCorrupt(
                    "account mark ledger count differs from model projection".into(),
                ));
            }
            mark_stats = ChartMarkFold::default();
            for mark in &marks {
                mark_stats.observe(mark, capture_mark_prices);
            }
            (
                total_count,
                equity_chart::sample_extrema(marks, max_points as usize),
            )
        } else {
            if let Some(error) = mark_deserialize_error {
                return Err(error);
            }
            if let Some(error) = mark_validation_error {
                return Err(error);
            }
            if mark_line_count != expected_mark_count {
                return Err(LabError::DataCorrupt(
                    "account mark ledger count differs from model projection".into(),
                ));
            }
            let sampler = sampler.ok_or_else(|| {
                LabError::ResourceLimit("account mark count exceeds usize".into())
            })?;
            (mark_line_count, sampler.finish())
        };

        let equity_chart = equity_chart::finalize_equity_chart_projection(
            run_id,
            selected_model_id,
            total_count,
            records,
        )?;

        let mut selected_costs = None;
        let mut selected_fills = Vec::new();
        for model in models.iter_mut() {
            if model.model_id == *selected_model_id {
                let mut facts = cost_facts.remove(selected_model_id).unwrap_or_default();
                let (costs, fills) = Self::model_cost_summary_and_fills_from_facts_parts(
                    run_id,
                    &model.model_id,
                    model.status,
                    model.policy_ref.clone(),
                    model.fill_count,
                    &mut facts,
                )?;
                if model.status == Some(backcraft_contracts::ModelStatus::Completed) {
                    self.complete_model_summary_from_costs(run_id, model, &costs)?;
                } else {
                    model.financial_null_reason = Some(
                        model
                            .status_reason
                            .clone()
                            .unwrap_or_else(|| "MODEL_NOT_COMPLETED".into()),
                    );
                }
                selected_costs = Some(costs);
                selected_fills = fills;
            } else {
                self.complete_model_summary(run_id, model, cost_facts.get_mut(&model.model_id))?;
            }
        }
        let model_costs =
            selected_costs.ok_or_else(|| LabError::InvalidConfig("unknown run/model ID".into()))?;
        blocked_signals_seq.sort_by_key(|(seq, _)| *seq);
        let blocked_signal_times = blocked_signals_seq.into_iter().map(|(_, t)| t).collect();

        Ok(FoldedChartBundleParts {
            model_costs,
            equity_chart,
            mark_stats,
            fills: selected_fills,
            blocked_signal_times,
        })
    }

    fn load_detail_chart_bundle_parts(
        &self,
        run_id: &backcraft_contracts::RunId,
        models: &mut [ModelResultSummary],
        selected_header: &ModelResultSummary,
        max_points: u32,
        capture_mark_prices: bool,
    ) -> Result<FoldedChartBundleParts, LabError> {
        let selected_model_id = &selected_header.model_id;
        let expected_mark_count = selected_header.account_mark_count;
        let expected_len = usize::try_from(expected_mark_count)
            .map_err(|_| LabError::ResourceLimit("account mark count exceeds usize".into()))?;
        let mut detail_sampler =
            equity_chart::StreamingExtremaSampler::new(expected_len, max_points as usize);
        let mut mark_stats = ChartMarkFold::default();
        let mut terminal_mark = None;
        let total_count =
            equity_chart::stream_detail_marks(self, run_id, selected_model_id, |mark| {
                mark_stats.observe(&mark, capture_mark_prices);
                terminal_mark = Some(mark.clone());
                let (eq, dd) = (mark.equity.get(), mark.drawdown.get());
                detail_sampler.push(mark, eq, dd);
            })?;
        if total_count != expected_mark_count {
            return Err(LabError::DataCorrupt(
                "account mark ledger count differs from model projection".into(),
            ));
        }
        let equity_chart = equity_chart::finalize_equity_chart_projection(
            run_id,
            selected_model_id,
            total_count,
            detail_sampler.finish(),
        )?;

        let fills = query_read::load_cost_fills(self, run_id, selected_model_id)?;
        let model_costs = Self::finish_model_cost_summary(
            run_id,
            selected_model_id,
            selected_header.status,
            selected_header.policy_ref.clone(),
            selected_header.fill_count,
            &fills,
            terminal_mark,
        )?;
        for model in models.iter_mut() {
            if model.model_id == *selected_model_id {
                if model.status == Some(backcraft_contracts::ModelStatus::Completed) {
                    self.complete_model_summary_from_costs(run_id, model, &model_costs)?;
                } else {
                    model.financial_null_reason = Some(
                        model
                            .status_reason
                            .clone()
                            .unwrap_or_else(|| "MODEL_NOT_COMPLETED".into()),
                    );
                }
            } else {
                self.complete_model_summary(run_id, model, None)?;
            }
        }
        let blocked_signal_times =
            self.load_detail_blocked_signal_times(run_id, selected_model_id)?;

        Ok(FoldedChartBundleParts {
            model_costs,
            equity_chart,
            mark_stats,
            fills,
            blocked_signal_times,
        })
    }

    fn load_detail_blocked_signal_times(
        &self,
        run_id: &backcraft_contracts::RunId,
        model_id: &backcraft_contracts::ModelId,
    ) -> Result<Vec<UtcTimestamp>, LabError> {
        let mut stmt = self
            .connection
            .prepare(
                "SELECT record_json FROM signals WHERE run_id=?1 AND model_id=?2 ORDER BY event_seq",
            )
            .map_err(sql_error)?;
        let rows = stmt
            .query_map(params![run_id.as_str(), model_id.as_str()], |row| {
                row.get::<_, String>(0)
            })
            .map_err(sql_error)?;
        let mut blocked = Vec::new();
        for row in rows {
            let json = row.map_err(sql_error)?;
            let parsed: SignalChartMarkerRow = serde_json::from_str(&json).map_err(json_error)?;
            if parsed.is_blocked() {
                blocked.push(parsed.signal_time);
            }
        }
        Ok(blocked)
    }

    fn load_plan_market_closes(
        &self,
        plan: &backcraft_contracts::ResolvedPlan,
        market: &MarketId,
    ) -> Result<Vec<(UtcTimestamp, rust_decimal::Decimal)>, LabError> {
        let decision_interval = enum_text(&plan.spec.decision_interval)?;
        let market_code = market.code();
        for (dataset_id, _) in &plan.dataset_digests {
            let rows = self.query_dataset_market_closes(
                dataset_id,
                &market_code,
                Some(&decision_interval),
            )?;
            if !rows.is_empty() {
                return Ok(rows);
            }
        }
        for (dataset_id, _) in &plan.dataset_digests {
            let rows = self.query_dataset_market_closes(dataset_id, &market_code, None)?;
            if !rows.is_empty() {
                return Ok(rows);
            }
        }
        Ok(Vec::new())
    }

    fn query_dataset_market_closes(
        &self,
        dataset_id: &DatasetId,
        market_code: &str,
        interval: Option<&str>,
    ) -> Result<Vec<(UtcTimestamp, rust_decimal::Decimal)>, LabError> {
        let raw_rows: Vec<(i64, String)> = if let Some(interval_text) = interval {
            let mut stmt = self
                .connection
                .prepare(
                    "SELECT o.close_time_ms, o.close_decimal \
                     FROM dataset_members m \
                     JOIN candle_observations o ON o.id = m.observation_id \
                     WHERE m.dataset_id = ?1 AND o.market = ?2 AND o.interval = ?3 \
                     ORDER BY o.close_time_ms ASC",
                )
                .map_err(sql_error)?;
            stmt.query_map(
                params![dataset_id.as_str(), market_code, interval_text],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?
        } else {
            let mut stmt = self
                .connection
                .prepare(
                    "SELECT o.close_time_ms, o.close_decimal \
                     FROM dataset_members m \
                     JOIN candle_observations o ON o.id = m.observation_id \
                     WHERE m.dataset_id = ?1 AND o.market = ?2 \
                     ORDER BY o.close_time_ms ASC",
                )
                .map_err(sql_error)?;
            stmt.query_map(params![dataset_id.as_str(), market_code], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?
        };
        let mut out = Vec::with_capacity(raw_rows.len());
        for (close_ms, close_str) in raw_rows {
            let close_time = timestamp_from_ms(close_ms)?;
            let close_decimal = rust_decimal::Decimal::from_str_exact(&close_str)
                .or_else(|_| close_str.parse::<rust_decimal::Decimal>())
                .map_err(|error| {
                    LabError::DataCorrupt(format!("invalid candle close decimal: {error}"))
                })?;
            out.push((close_time, close_decimal));
        }
        Ok(out)
    }
}
#[derive(Debug, Clone)]
pub struct RunChartBundleInputs {
    pub summary: RunResultSummary,
    pub selected_model_id: backcraft_contracts::ModelId,
    pub model_costs: ModelCostSummary,
    pub equity_chart: EquityChartProjection,
    pub worst_drawdown_abs: Option<rust_decimal::Decimal>,
    pub mark_time_bounds: Option<(UtcTimestamp, UtcTimestamp)>,
    pub fallback_mark_prices: Vec<(UtcTimestamp, f64)>,
    pub dataset_closes: Vec<(UtcTimestamp, rust_decimal::Decimal)>,
    pub fills: Vec<backcraft_contracts::FillRecord>,
    pub blocked_signal_times: Vec<UtcTimestamp>,
}

#[derive(Deserialize)]
struct SignalChartMarkerRow {
    signal_time: UtcTimestamp,
    outcome: backcraft_contracts::SignalOutcome,
}

impl SignalChartMarkerRow {
    /// Every outcome other than an executed signal or a deliberate no-action is a block.
    fn is_blocked(&self) -> bool {
        !matches!(
            self.outcome,
            backcraft_contracts::SignalOutcome::Executed
                | backcraft_contracts::SignalOutcome::NoAction
        )
    }
}

#[derive(Default)]
struct ChartMarkFold {
    worst_drawdown_abs: Option<rust_decimal::Decimal>,
    first_time: Option<UtcTimestamp>,
    last_time: Option<UtcTimestamp>,
    fallback_prices: Vec<(UtcTimestamp, f64)>,
}

impl ChartMarkFold {
    fn observe(&mut self, mark: &backcraft_contracts::AccountMark, capture_price: bool) {
        use rust_decimal::prelude::ToPrimitive as _;
        let magnitude = mark.drawdown.get().abs();
        if self.worst_drawdown_abs.is_none_or(|cur| magnitude > cur) {
            self.worst_drawdown_abs = Some(magnitude);
        }
        let at = mark.context.accounting_event_time;
        if self.first_time.is_none() {
            self.first_time = Some(at);
        }
        self.last_time = Some(at);
        if capture_price
            && let Some(price) = mark.mark_price.get().to_f64().filter(|v| v.is_finite())
        {
            self.fallback_prices.push((at, price));
        }
    }

    fn time_bounds(&self) -> Option<(UtcTimestamp, UtcTimestamp)> {
        self.first_time.zip(self.last_time)
    }
}

struct FoldedChartBundleParts {
    model_costs: ModelCostSummary,
    equity_chart: EquityChartProjection,
    mark_stats: ChartMarkFold,
    fills: Vec<backcraft_contracts::FillRecord>,
    blocked_signal_times: Vec<UtcTimestamp>,
}

fn select_chart_bundle_model<'a>(
    models: &'a [ModelResultSummary],
    explicit_model_id: Option<&backcraft_contracts::ModelId>,
    preferred_policy_id: Option<&backcraft_contracts::PolicyId>,
) -> Option<&'a ModelResultSummary> {
    if let Some(model_id) = explicit_model_id
        && let Some(hit) = models.iter().find(|entry| &entry.model_id == model_id)
    {
        return Some(hit);
    }
    if let Some(policy_id) = preferred_policy_id
        && let Some(hit) = models.iter().find(|entry| {
            entry
                .policy_ref
                .as_ref()
                .is_some_and(|reference| &reference.policy_id == policy_id)
        })
    {
        return Some(hit);
    }
    models.first()
}
