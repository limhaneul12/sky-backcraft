//! Bounded, server-owned equity chart projection over the verified run ledger.

use super::ledger_seal::{records_of_kind, visit_run_ledger_source_borrowed};
use super::{Store, json_error, sql_error};
use backcraft_contracts::{AccountMark, LabError, LedgerSection, ModelId, RunId};
use rusqlite::{OptionalExtension, params};
use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub(super) const MIN_POINTS: u32 = 4;
pub(super) const MAX_POINTS: u32 = 4_096;
// The HTTP transport owns a 512 KiB response cap. Keep headroom for the MCP
// content envelope instead of authorizing a larger storage payload.
const MAX_SERIALIZED_PROJECTION_BYTES: usize = 352 * 1024;

pub(super) fn validate_equity_chart_max_points(max_points: u32) -> Result<(), LabError> {
    if !(MIN_POINTS..=MAX_POINTS).contains(&max_points) {
        return Err(LabError::ResourceLimit(format!(
            "equity chart max_points must be {MIN_POINTS}..={MAX_POINTS}"
        )));
    }
    Ok(())
}

/// Exact authoritative marks selected for chart rendering.
///
/// Exactly `min(total_count, max_points)` marks are returned unless
/// `byte_budget_limited`. When `sampled`, the first and last marks and each
/// bucket's highest-equity and deepest-drawdown marks are kept, and evenly
/// spaced marks fill the slots left where a bucket's two extremes coincide, so
/// the selection is not spread evenly in time. Time-share figures such as
/// exposure or time in market computed from these records are biased; read
/// them from the full `equity` ledger section.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EquityChartProjection {
    pub run_id: RunId,
    pub model_id: ModelId,
    pub total_count: u64,
    pub records: Vec<AccountMark>,
    pub sample_count: u64,
    pub sampled: bool,
    /// True when the response byte budget, not `max_points`, bounded the
    /// selection: as many marks as fit the budget are returned, fewer than
    /// `min(total_count, max_points)`. Omitted when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub byte_budget_limited: bool,
}

impl Store {
    /// Read and validate one model's marks once, then deterministically retain
    /// chart extrema without calculating any financial metric.
    ///
    /// # Errors
    /// Rejects invalid capacity, unknown run/model identities, corrupt ledger
    /// rows or sealed chunks, and projections that exceed the transport budget.
    #[expect(
        clippy::too_many_lines,
        reason = "one projection read preserves generic, typed, domain and count error order across both storage paths"
    )]
    pub fn equity_chart_projection(
        &self,
        run_id: &RunId,
        model_id: &ModelId,
        max_points: u32,
    ) -> Result<EquityChartProjection, LabError> {
        validate_equity_chart_max_points(max_points)?;

        let expected_count = self
            .connection
            .query_row(
                "SELECT account_mark_count FROM run_models WHERE run_id=?1 AND model_id=?2",
                params![run_id.as_str(), model_id.as_str()],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| LabError::InvalidConfig("unknown result model".into()))?;
        let expected_count = u64::try_from(expected_count)
            .map_err(|_| LabError::DataCorrupt("negative account mark count".into()))?;

        let mut line_count = 0_u64;
        let mut previous_sequence = None;
        let mut noncanonical = false;
        let mut deserialize_error = None;
        let mut validation_error = None;
        let mut previous_mark_sequence = None;
        let mut sampler = usize::try_from(expected_count)
            .ok()
            .map(|count| StreamingExtremaSampler::new(count, max_points as usize));
        let sealed = visit_run_ledger_source_borrowed(self, run_id, |line| {
            if line.section != LedgerSection::Equity || line.model_id.as_ref() != model_id.as_str()
            {
                return;
            }
            if previous_sequence.is_some_and(|previous| line.event_seq < previous) {
                noncanonical = true;
            }
            previous_sequence = Some(line.event_seq);
            if noncanonical {
                return;
            }
            line_count = line_count.saturating_add(1);
            if deserialize_error.is_some() {
                return;
            }
            let envelope_sequence = line.event_seq;
            let mark = match serde_json::from_str::<AccountMark>(line.record_json) {
                Ok(mark) => mark,
                Err(error) => {
                    deserialize_error = Some(json_error(error));
                    return;
                }
            };
            if validation_error.is_none() {
                validation_error = validate_next_mark(
                    run_id,
                    model_id,
                    &mark,
                    Some(envelope_sequence),
                    previous_mark_sequence,
                )
                .err();
                if validation_error.is_none() {
                    previous_mark_sequence = Some(mark.context.event_seq);
                }
            }
            if validation_error.is_none()
                && line_count <= expected_count
                && let Some(sampler) = sampler.as_mut()
            {
                let (equity, drawdown) = (mark.equity.get(), mark.drawdown.get());
                sampler.push(mark, equity, drawdown);
            }
        })?;
        let (total_count, records) = if sealed {
            if noncanonical {
                let marks = load_compacted_marks_fallback(self, run_id, model_id)?;
                let total_count = u64::try_from(marks.len()).map_err(|_| {
                    LabError::ResourceLimit("account mark count exceeds u64".into())
                })?;
                if total_count != expected_count {
                    return Err(LabError::DataCorrupt(
                        "account mark ledger count differs from model projection".into(),
                    ));
                }
                (total_count, sample_extrema(marks, max_points as usize))
            } else {
                if let Some(error) = deserialize_error {
                    return Err(error);
                }
                if let Some(error) = validation_error {
                    return Err(error);
                }
                if line_count != expected_count {
                    return Err(LabError::DataCorrupt(
                        "account mark ledger count differs from model projection".into(),
                    ));
                }
                let sampler = sampler.ok_or_else(|| {
                    LabError::ResourceLimit("account mark count exceeds usize".into())
                })?;
                (line_count, sampler.finish())
            }
        } else {
            let expected_len = usize::try_from(expected_count)
                .map_err(|_| LabError::ResourceLimit("account mark count exceeds usize".into()))?;
            let mut detail_sampler =
                StreamingExtremaSampler::new(expected_len, max_points as usize);
            let total_count = stream_detail_marks(self, run_id, model_id, |mark| {
                let (equity, drawdown) = (mark.equity.get(), mark.drawdown.get());
                detail_sampler.push(mark, equity, drawdown);
            })?;
            if total_count != expected_count {
                return Err(LabError::DataCorrupt(
                    "account mark ledger count differs from model projection".into(),
                ));
            }
            (total_count, detail_sampler.finish())
        };
        finalize_equity_chart_projection(run_id, model_id, total_count, records)
    }
}

pub(super) fn finalize_equity_chart_projection(
    run_id: &RunId,
    model_id: &ModelId,
    total_count: u64,
    records: Vec<AccountMark>,
) -> Result<EquityChartProjection, LabError> {
    let sample_count = u64::try_from(records.len())
        .map_err(|_| LabError::ResourceLimit("equity sample count exceeds u64".into()))?;
    let mut projection = EquityChartProjection {
        run_id: run_id.clone(),
        model_id: model_id.clone(),
        total_count,
        sampled: sample_count < total_count,
        sample_count,
        records,
        byte_budget_limited: false,
    };
    let mut encoded = serde_json::to_vec(&projection).map_err(json_error)?;
    if encoded.len() > MAX_SERIALIZED_PROJECTION_BYTES
        && projection.records.len() > MIN_POINTS as usize
    {
        fit_byte_budget(&mut projection)?;
        encoded = serde_json::to_vec(&projection).map_err(json_error)?;
    }
    if encoded.len() > MAX_SERIALIZED_PROJECTION_BYTES {
        return Err(LabError::ResourceLimit(format!(
            "equity chart projection exceeds {MAX_SERIALIZED_PROJECTION_BYTES} bytes"
        )));
    }
    Ok(projection)
}

/// Replace the selection with the largest resample of it whose compact
/// encoding fits the response budget. That encoding is the projection header
/// plus the records joined by commas, so each candidate size is exact from the
/// per-record lengths without encoding the projection again.
fn fit_byte_budget(projection: &mut EquityChartProjection) -> Result<(), LabError> {
    let source = std::mem::take(&mut projection.records);
    let sizes = source
        .iter()
        .map(|mark| serde_json::to_vec(mark).map(|bytes| bytes.len()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(json_error)?;
    let select = |cap: usize| {
        let mut sampler = StreamingExtremaSampler::new(source.len(), cap);
        for (index, mark) in source.iter().enumerate() {
            sampler.push(index, mark.equity.get(), mark.drawdown.get());
        }
        sampler.finish()
    };
    projection.byte_budget_limited = true;
    let (mut fitting, mut too_large) = (MIN_POINTS as usize, source.len());
    while too_large - fitting > 1 {
        let candidate = fitting + (too_large - fitting) / 2;
        let indices = select(candidate);
        set_sample_count(projection, indices.len())?;
        let header = serde_json::to_vec(&*projection).map_err(json_error)?.len();
        let records = indices.iter().map(|&index| sizes[index]).sum::<usize>();
        if header + records + indices.len() - 1 <= MAX_SERIALIZED_PROJECTION_BYTES {
            fitting = candidate;
        } else {
            too_large = candidate;
        }
    }
    let indices = select(fitting);
    set_sample_count(projection, indices.len())?;
    projection.records = indices
        .into_iter()
        .map(|index| source[index].clone())
        .collect();
    Ok(())
}

fn set_sample_count(projection: &mut EquityChartProjection, count: usize) -> Result<(), LabError> {
    projection.sample_count = u64::try_from(count)
        .map_err(|_| LabError::ResourceLimit("equity sample count exceeds u64".into()))?;
    projection.sampled = projection.sample_count < projection.total_count;
    Ok(())
}

fn column_text<'a>(row: &'a rusqlite::Row<'_>, index: usize) -> Result<&'a str, LabError> {
    row.get_ref(index)
        .map_err(sql_error)?
        .as_str()
        .map_err(|error| {
            LabError::DataCorrupt(format!("account mark column {index} is not text: {error}"))
        })
}

pub(super) fn stream_detail_marks(
    store: &Store,
    run_id: &RunId,
    model_id: &ModelId,
    mut on_mark: impl FnMut(AccountMark),
) -> Result<u64, LabError> {
    let mut statement = store
        .connection
        .prepare(
            "SELECT run_id,model_id,event_seq,source_bar_id,record_json \
             FROM account_marks WHERE run_id=?1 AND model_id=?2 ORDER BY event_seq",
        )
        .map_err(sql_error)?;
    let mut rows = statement
        .query(params![run_id.as_str(), model_id.as_str()])
        .map_err(sql_error)?;
    let mut previous = None;
    let mut count = 0_u64;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let indexed_run = column_text(row, 0)?;
        let indexed_model = column_text(row, 1)?;
        let indexed_seq: i64 = row.get(2).map_err(sql_error)?;
        let indexed_bar = column_text(row, 3)?;
        let json = column_text(row, 4)?;
        let mark: AccountMark = serde_json::from_str(json).map_err(|error| {
            LabError::DataCorrupt(format!("malformed account mark record: {error}"))
        })?;
        let indexed_seq = u64::try_from(indexed_seq)
            .map_err(|_| LabError::DataCorrupt("negative account mark sequence".into()))?;
        if indexed_run != run_id.as_str()
            || indexed_model != model_id.as_str()
            || mark.context.run_id != *run_id
            || mark.context.model_id != *model_id
            || mark.context.event_seq != indexed_seq
            || mark.source_bar_id.as_str() != indexed_bar
        {
            return Err(LabError::DataCorrupt(
                "account mark record identity differs from indexed columns".into(),
            ));
        }
        previous = Some(validate_next_mark(run_id, model_id, &mark, None, previous)?);
        count = count
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("account mark count exceeds u64".into()))?;
        on_mark(mark);
    }
    Ok(count)
}

pub(super) fn load_compacted_marks_fallback(
    store: &Store,
    run_id: &RunId,
    model_id: &ModelId,
) -> Result<Vec<AccountMark>, LabError> {
    let lines = store
        .load_run_ledger_lines(run_id)?
        .ok_or_else(|| LabError::DataCorrupt("compacted run has no ledger chunks".into()))?;
    let mut line_sequences = lines
        .iter()
        .filter(|line| line.section == LedgerSection::Equity && line.model_id == *model_id)
        .map(|line| line.event_seq)
        .collect::<Vec<_>>();
    line_sequences.sort_unstable();
    let marks = records_of_kind::<AccountMark>(&lines, model_id, LedgerSection::Equity)?;
    validate_marks(run_id, model_id, &marks, Some(&line_sequences))?;
    Ok(marks)
}

fn validate_marks(
    run_id: &RunId,
    model_id: &ModelId,
    marks: &[AccountMark],
    envelope_sequences: Option<&[u64]>,
) -> Result<(), LabError> {
    if envelope_sequences.is_some_and(|sequences| sequences.len() != marks.len()) {
        return Err(LabError::DataCorrupt(
            "sealed account mark envelope count mismatch".into(),
        ));
    }
    let mut previous = None;
    for (index, mark) in marks.iter().enumerate() {
        previous = Some(validate_next_mark(
            run_id,
            model_id,
            mark,
            envelope_sequences.map(|sequences| sequences[index]),
            previous,
        )?);
    }
    Ok(())
}

pub(super) fn validate_next_mark(
    run_id: &RunId,
    model_id: &ModelId,
    mark: &AccountMark,
    envelope_sequence: Option<u64>,
    previous: Option<u64>,
) -> Result<u64, LabError> {
    if mark.context.run_id != *run_id || mark.context.model_id != *model_id {
        return Err(LabError::DataCorrupt(
            "account mark record has mismatched run/model identity".into(),
        ));
    }
    if envelope_sequence.is_some_and(|sequence| sequence != mark.context.event_seq) {
        return Err(LabError::DataCorrupt(
            "sealed account mark record differs from envelope sequence".into(),
        ));
    }
    if previous.is_some_and(|sequence| sequence >= mark.context.event_seq) {
        return Err(LabError::DataCorrupt(
            "account mark sequences are not strictly increasing".into(),
        ));
    }
    Ok(mark.context.event_seq)
}

/// Streaming selection of exactly `min(total_len, max_points)` items in input
/// order. The first and last items and each bucket's highest-equity and
/// deepest-drawdown item are kept; where a bucket's peak and trough coincide,
/// the freed slots go to items from an evenly spaced grid, so a request is
/// never answered with fewer points than it allows.
pub(super) struct StreamingExtremaSampler<T> {
    total_len: usize,
    max_points: usize,
    seen: usize,
    selected: Vec<(usize, T)>,
    grid: Vec<(usize, T)>,
    bucket_count: usize,
    interior_len: usize,
    bucket_index: usize,
    bucket_end: usize,
    peak: Option<(usize, Decimal, T)>,
    drawdown: Option<(usize, Decimal, T)>,
}

impl<T: Clone> StreamingExtremaSampler<T> {
    pub(super) fn new(total_len: usize, max_points: usize) -> Self {
        let interior_budget = max_points - 2;
        let last_index = total_len.saturating_sub(1);
        let interior_len = last_index.saturating_sub(1);
        let bucket_count = if total_len <= max_points {
            0
        } else {
            interior_budget.div_ceil(2)
        };
        let bucket_end = interior_len
            .checked_div(bucket_count)
            .map_or(0, |end| 1 + end);
        Self {
            total_len,
            max_points,
            seen: 0,
            selected: Vec::with_capacity(max_points),
            grid: Vec::new(),
            bucket_count,
            interior_len,
            bucket_index: 0,
            bucket_end,
            peak: None,
            drawdown: None,
        }
    }

    /// Index of the `step`-th of `max_points` evenly spaced grid positions.
    fn grid_index(&self, step: usize) -> usize {
        step * (self.total_len - 1) / (self.max_points - 1)
    }

    pub(super) fn push(&mut self, item: T, equity: Decimal, drawdown: Decimal) {
        let index = self.seen;
        self.seen += 1;
        if self.total_len <= self.max_points {
            self.selected.push((index, item));
            return;
        }
        if self.grid_index(self.grid.len()) == index {
            self.grid.push((index, item.clone()));
        }
        if index == 0 {
            self.selected.push((index, item));
            return;
        }
        if index + 1 == self.total_len {
            self.flush_bucket();
            self.selected.push((index, item));
            return;
        }
        while index >= self.bucket_end {
            self.flush_bucket();
            self.bucket_index += 1;
            self.bucket_end = 1 + self.interior_len * (self.bucket_index + 1) / self.bucket_count;
        }
        if self
            .peak
            .as_ref()
            .is_none_or(|(_, peak, _)| equity >= *peak)
        {
            self.peak = Some((index, equity, item.clone()));
        }
        if self
            .drawdown
            .as_ref()
            .is_none_or(|(_, deepest, _)| drawdown >= *deepest)
        {
            self.drawdown = Some((index, drawdown, item));
        }
    }

    fn flush_bucket(&mut self) {
        let (Some((peak_index, _, peak)), Some((drawdown_index, _, drawdown))) =
            (self.peak.take(), self.drawdown.take())
        else {
            return;
        };
        let interior_budget = self.max_points - 2;
        let remaining = interior_budget - (self.selected.len() - 1);
        if remaining == 1 {
            self.selected.push((drawdown_index, drawdown));
        } else if peak_index <= drawdown_index {
            self.selected.push((peak_index, peak));
            if drawdown_index != peak_index {
                self.selected.push((drawdown_index, drawdown));
            }
        } else {
            self.selected.push((drawdown_index, drawdown));
            self.selected.push((peak_index, peak));
        }
    }

    pub(super) fn finish(mut self) -> Vec<T> {
        if self.total_len > self.max_points {
            self.flush_bucket();
        }
        self.selected.sort_by_key(|(index, _)| *index);
        self.selected.dedup_by_key(|(index, _)| *index);
        self.selected.truncate(self.max_points);
        let free = self.max_points.min(self.total_len) - self.selected.len();
        if free > 0 {
            // The grid holds `max_points` distinct positions, so at least `free`
            // of them are unselected; spread the fill evenly across those.
            let unselected = self
                .grid
                .into_iter()
                .filter(|(index, _)| {
                    self.selected
                        .binary_search_by_key(index, |(selected, _)| *selected)
                        .is_err()
                })
                .collect::<Vec<_>>();
            let available = unselected.len();
            let mut positions = (0..free).map(|step| step * available / free).peekable();
            for (position, entry) in unselected.into_iter().enumerate() {
                if positions.next_if_eq(&position).is_some() {
                    self.selected.push(entry);
                }
            }
            self.selected.sort_by_key(|(index, _)| *index);
        }
        self.selected.into_iter().map(|(_, item)| item).collect()
    }
}

pub(super) fn sample_extrema(marks: Vec<AccountMark>, max_points: usize) -> Vec<AccountMark> {
    let mut sampler = StreamingExtremaSampler::new(marks.len(), max_points);
    for mark in marks {
        let (equity, drawdown) = (mark.equity.get(), mark.drawdown.get());
        sampler.push(mark, equity, drawdown);
    }
    sampler.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use backcraft_contracts::{
        AccountState, AssetQuantity, EventContext, MarkKind, MarketId, ObservationId, PriceKrw,
        QuoteAmount, SignedAmount, UtcTimestamp, Weight,
    };
    use rusqlite::params;
    use rust_decimal::Decimal;
    use std::fs;
    use std::str::FromStr;
    use std::sync::atomic::{AtomicU64, Ordering};

    mod byte_budget;

    static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TempRoot(std::path::PathBuf);

    impl TempRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "sky-backcraft-equity-chart-{}-{}",
                std::process::id(),
                TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).expect("create fixture root");
            Self(path)
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ignored = fs::remove_dir_all(&self.0);
        }
    }

    fn decimal(text: &str) -> Decimal {
        Decimal::from_str(text).expect("fixture decimal")
    }

    fn mark(sequence: u64, equity: &str, drawdown: &str) -> AccountMark {
        mark_for("model-selected", sequence, equity, drawdown)
    }

    fn mark_for(model_id: &str, sequence: u64, equity: &str, drawdown: &str) -> AccountMark {
        AccountMark {
            context: EventContext {
                run_id: RunId::new("run-equity-chart").expect("run id"),
                model_id: ModelId::new(model_id).expect("model id"),
                market: MarketId::parse_upbit("KRW-XRP").expect("market"),
                event_seq: sequence,
                accounting_event_time: UtcTimestamp::parse_rfc3339("2024-01-01T00:00:00Z")
                    .expect("time"),
            },
            kind: MarkKind::ExecutionClose,
            state: AccountState {
                cash_total: QuoteAmount::new(decimal("100")).expect("cash"),
                cash_free: QuoteAmount::new(decimal("100")).expect("cash"),
                cash_reserved: QuoteAmount::new(Decimal::ZERO).expect("cash"),
                qty: AssetQuantity::new(Decimal::ZERO).expect("qty"),
                price_basis: QuoteAmount::new(Decimal::ZERO).expect("basis"),
                gross_realized: SignedAmount::new(Decimal::ZERO).expect("pnl"),
                cumulative_fees: QuoteAmount::new(Decimal::ZERO).expect("fees"),
            },
            mark_price: PriceKrw::new(decimal("1")).expect("price"),
            source_bar_id: ObservationId::new(format!("bar-{sequence}")).expect("observation id"),
            position_value: QuoteAmount::new(Decimal::ZERO).expect("position"),
            gross_unrealized: SignedAmount::new(Decimal::ZERO).expect("pnl"),
            equity: QuoteAmount::new(decimal(equity)).expect("equity"),
            target_weight: Weight::new(Decimal::ZERO).expect("weight"),
            actual_weight: Weight::new(Decimal::ZERO).expect("weight"),
            peak_equity: QuoteAmount::new(decimal("200")).expect("peak"),
            drawdown: Weight::new(decimal(drawdown)).expect("drawdown"),
        }
    }

    fn fixture_store(root: &TempRoot) -> Store {
        let store = Store::open(&root.0).expect("open fixture store");
        store
            .connection
            .execute_batch("PRAGMA foreign_keys=OFF;")
            .expect("disable fixture foreign keys");
        store
            .connection
            .execute(
                "INSERT INTO runs(id,job_id,attempt_id,plan_id,state,created_at_ms,\
                 last_committed_event_seq,semantic_digest,manifest_json) \
                 VALUES (?1,'job-fixture','attempt-fixture','plan-fixture','COMPLETED',0,106,NULL,'{}')",
                ["run-equity-chart"],
            )
            .expect("insert fixture run");
        for model_id in ["model-selected", "model-other"] {
            store
                .connection
                .execute(
                    "INSERT INTO run_models(run_id,model_id,market,strategy_kind,strategy_json,\
                     status,last_committed_event_seq,account_mark_count) \
                     VALUES ('run-equity-chart',?1,'KRW-XRP','BUY_HOLD','{}','COMPLETED',106,6)",
                    [model_id],
                )
                .expect("insert fixture model");
        }
        for (model_id, base) in [("model-selected", 0_u64), ("model-other", 100_u64)] {
            for index in 1..=6_u64 {
                let sequence = base + index;
                let record = mark_for(
                    model_id,
                    sequence,
                    &(100 + index).to_string(),
                    if index == 3 { "0.4" } else { "0.1" },
                );
                store
                    .connection
                    .execute(
                        "INSERT INTO account_marks(run_id,model_id,event_seq,kind,\
                         cash_total_decimal,cash_free_decimal,cash_reserved_decimal,qty_decimal,\
                         price_basis_decimal,cumulative_fees_decimal,equity_decimal,source_bar_id,record_json) \
                         VALUES (?1,?2,?3,'EXECUTION_CLOSE','100','100','0','0','0','0',?4,?5,?6)",
                        params![
                            record.context.run_id.as_str(),
                            record.context.model_id.as_str(),
                            i64::try_from(sequence).expect("sequence"),
                            record.equity.get().to_string(),
                            record.source_bar_id.as_str(),
                            serde_json::to_string(&record).expect("serialize mark")
                        ],
                    )
                    .expect("insert fixture mark");
            }
        }
        store
    }

    #[test]
    fn sampler_preserves_first_last_bucket_peak_and_deepest_drawdown() {
        let marks = vec![
            mark(1, "100", "0"),
            mark(2, "120", "0"),
            mark(3, "80", "0.25"),
            mark(4, "110", "0.05"),
            mark(5, "150", "0"),
            mark(6, "70", "0.40"),
            mark(7, "105", "0.10"),
            mark(8, "101", "0.12"),
        ];

        let sampled = sample_extrema(marks, 6);
        let sequences = sampled
            .iter()
            .map(|mark| mark.context.event_seq)
            .collect::<Vec<_>>();
        assert_eq!(sequences, vec![1, 2, 3, 5, 6, 8]);
        assert!(
            sampled
                .windows(2)
                .all(|pair| { pair[0].context.event_seq < pair[1].context.event_seq })
        );
    }

    #[test]
    fn sampler_fills_every_requested_point_when_bucket_extremes_coincide() {
        // A steadily rising curve puts each bucket's peak and deepest drawdown
        // on the same mark; the freed slots must still be used.
        let marks = (1..=100_u64)
            .map(|sequence| mark(sequence, &(100 + sequence).to_string(), "0"))
            .collect::<Vec<_>>();
        for max_points in [4, 10, 33, 99] {
            let sampled = sample_extrema(marks.clone(), max_points);
            let sequences = sampled
                .iter()
                .map(|mark| mark.context.event_seq)
                .collect::<Vec<_>>();
            assert_eq!(sequences.len(), max_points, "{sequences:?}");
            assert_eq!(sequences.first(), Some(&1));
            assert_eq!(sequences.last(), Some(&100));
            assert!(sequences.windows(2).all(|pair| pair[0] < pair[1]));
        }
        assert_eq!(sample_extrema(marks.clone(), 100).len(), 100);
        assert_eq!(sample_extrema(marks, 4_096).len(), 100);
    }

    #[test]
    fn validation_rejects_wrong_identity_and_envelope_sequence() {
        let run_id = RunId::new("run-equity-chart").expect("run id");
        let model_id = ModelId::new("model-selected").expect("model id");
        let mut wrong_model = mark(1, "100", "0");
        wrong_model.context.model_id = ModelId::new("model-other").expect("model id");
        assert!(matches!(
            validate_marks(&run_id, &model_id, &[wrong_model], None),
            Err(LabError::DataCorrupt(_))
        ));

        assert!(matches!(
            validate_marks(&run_id, &model_id, &[mark(1, "100", "0")], Some(&[2])),
            Err(LabError::DataCorrupt(_))
        ));
    }

    #[test]
    fn detail_projection_isolates_selected_model_and_preserves_envelope_identity() {
        let root = TempRoot::new();
        let store = fixture_store(&root);
        let run_id = RunId::new("run-equity-chart").expect("run id");
        let model_id = ModelId::new("model-selected").expect("model id");

        let projection = store
            .equity_chart_projection(&run_id, &model_id, 4)
            .expect("project chart");

        assert_eq!(projection.run_id, run_id);
        assert_eq!(projection.model_id, model_id);
        assert_eq!(projection.total_count, 6);
        assert_eq!(projection.sample_count, 4);
        assert!(projection.sampled);
        assert_eq!(projection.records[0].context.event_seq, 1);
        assert_eq!(projection.records[3].context.event_seq, 6);
        assert!(
            projection
                .records
                .iter()
                .all(|record| record.context.model_id == projection.model_id)
        );
    }

    #[test]
    fn detail_projection_rejects_malformed_and_tampered_records() {
        let root = TempRoot::new();
        let store = fixture_store(&root);
        let run_id = RunId::new("run-equity-chart").expect("run id");
        let model_id = ModelId::new("model-selected").expect("model id");

        store
            .connection
            .execute(
                "UPDATE account_marks SET record_json='{' WHERE run_id=?1 AND event_seq=1",
                [run_id.as_str()],
            )
            .expect("corrupt mark JSON");
        assert!(matches!(
            store.equity_chart_projection(&run_id, &model_id, 4),
            Err(LabError::DataCorrupt(_))
        ));

        let tampered = mark_for("model-other", 1, "101", "0.1");
        store
            .connection
            .execute(
                "UPDATE account_marks SET record_json=?1 WHERE run_id=?2 AND event_seq=1",
                params![
                    serde_json::to_string(&tampered).expect("serialize tampered mark"),
                    run_id.as_str()
                ],
            )
            .expect("tamper mark identity");
        assert!(matches!(
            store.equity_chart_projection(&run_id, &model_id, 4),
            Err(LabError::DataCorrupt(_))
        ));
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "regression test verifies compacted/detail projections, count mismatch, extrema and unselected-mark corruption"
    )]
    fn compacted_projection_matches_detail_and_rejects_hidden_corruption() {
        use super::super::ledger_seal::tests::{
            ScaledRunConfig, TamperedChunkGuard, TempRoot as SharedTempRoot,
            seed_scaled_multi_model_run,
        };

        let root = SharedTempRoot::new("equity-chart-compacted");
        let mut store = Store::open(&root.0).expect("open store");
        let seeded = seed_scaled_multi_model_run(
            &mut store,
            &ScaledRunConfig {
                run_id: "run-compacted-chart",
                completed_models: 2,
                signals_per_model: 10,
                roundtrips_per_model: 5,
                marks_per_model: 30,
                include_blocked_model: false,
            },
        );
        let capacities = [4_u32, 6, 10, 32];
        let mut detail_projections = Vec::new();
        for model in &seeded.completed_models {
            for &cap in &capacities {
                let proj = store
                    .equity_chart_projection(&seeded.run_id, model, cap)
                    .expect("detail chart projection");
                detail_projections.push((
                    model.clone(),
                    cap,
                    serde_json::to_vec(&proj).expect("encode detail chart"),
                ));
            }
        }

        store
            .seal_and_compact_run_ledger(&seeded.run_id)
            .expect("seal and compact run");

        for (model, cap, expected_bytes) in &detail_projections {
            let proj = store
                .equity_chart_projection(&seeded.run_id, model, *cap)
                .expect("compacted chart projection");
            assert_eq!(
                &serde_json::to_vec(&proj).expect("encode compacted chart"),
                expected_bytes,
                "chart mismatch for {model} at max_points={cap}"
            );
        }

        let selected_model = &seeded.completed_models[0];
        let original_mark_count: i64 = store
            .connection
            .query_row(
                "SELECT account_mark_count FROM run_models WHERE run_id=?1 AND model_id=?2",
                params![seeded.run_id.as_str(), selected_model.as_str()],
                |row| row.get(0),
            )
            .expect("read selected model mark count");
        assert_eq!(original_mark_count, 30);
        store
            .connection
            .execute(
                "UPDATE run_models SET account_mark_count=10 WHERE run_id=?1 AND model_id=?2",
                params![seeded.run_id.as_str(), selected_model.as_str()],
            )
            .expect("lower projected mark count");
        assert!(matches!(
            store.equity_chart_projection(&seeded.run_id, selected_model, 4),
            Err(LabError::DataCorrupt(_))
        ));
        store
            .connection
            .execute(
                "UPDATE run_models SET account_mark_count=?1 WHERE run_id=?2 AND model_id=?3",
                params![
                    original_mark_count,
                    seeded.run_id.as_str(),
                    selected_model.as_str()
                ],
            )
            .expect("restore projected mark count");

        // Verify the 00:05 mark is unselected at max_points=6 and that corrupting
        // its inner record still fails closed.
        let unselected_mark_time =
            backcraft_contracts::UtcTimestamp::parse_rfc3339("2024-01-01T00:05:00Z")
                .expect("unselected mark timestamp");
        let unselected_mark_time_ms = unselected_mark_time.0.timestamp_millis();
        let unselected_mark_time_marker = format!("\"t\":{unselected_mark_time_ms}");
        let p6 = store
            .equity_chart_projection(&seeded.run_id, &seeded.completed_models[0], 6)
            .expect("compacted chart 6");
        assert!(
            !p6.records
                .iter()
                .any(|mark| mark.context.accounting_event_time == unselected_mark_time),
            "the 00:05 interior mark must not be selected at max_points=6"
        );

        let unselected_guard =
            TamperedChunkGuard::rewrite_lines(&store, &seeded.run_id, 0, |lines| {
                let line = lines
                    .iter_mut()
                    .find(|entry| {
                        entry.contains("\"kind\":\"ACCOUNT_MARK\"")
                            && entry.contains("\"model\":\"model-00\"")
                            && entry.contains(unselected_mark_time_marker.as_str())
                    })
                    .expect("unselected 00:05 model-00 mark line");
                let mut envelope: serde_json::Value =
                    serde_json::from_str(line).expect("unselected mark envelope JSON");
                envelope["r"]["context"]["model_id"] = serde_json::json!("model-01");
                *line = serde_json::to_string(&envelope).expect("encode mismatched mark");
            });
        assert!(matches!(
            store.equity_chart_projection(&seeded.run_id, &seeded.completed_models[0], 6),
            Err(LabError::DataCorrupt(_))
        ));
        unselected_guard.restore(&store, &seeded.run_id);

        // A negative hidden-line sequence invalidates the envelope while retaining its record.
        let hidden_model_guard =
            TamperedChunkGuard::rewrite_lines(&store, &seeded.run_id, 0, |lines| {
                let line = lines
                    .iter_mut()
                    .find(|entry| {
                        entry.contains("\"kind\":\"ACCOUNT_MARK\"")
                            && entry.contains("\"model\":\"model-01\"")
                            && entry.contains(unselected_mark_time_marker.as_str())
                    })
                    .expect("model-01 mark line at 00:05");
                let mut envelope: serde_json::Value =
                    serde_json::from_str(line).expect("hidden mark envelope JSON");
                envelope["seq"] = serde_json::json!(-1);
                *line = serde_json::to_string(&envelope).expect("encode bad hidden envelope");
            });
        assert!(matches!(
            store.equity_chart_projection(&seeded.run_id, &seeded.completed_models[0], 6),
            Err(LabError::DataCorrupt(_))
        ));
        hidden_model_guard.restore(&store, &seeded.run_id);
    }

    #[test]
    fn projection_downsamples_large_serialized_records_within_byte_cap() {
        let root = TempRoot::new();
        let store = Store::open(&root.0).expect("open fixture store");
        store
            .connection
            .execute_batch("PRAGMA foreign_keys=OFF;")
            .expect("disable fixture foreign keys");
        let run_id_str = "run-93ef30183010e08749cce18d1478db8659db68fb808a1f4b4a2ea8ad46833340";
        let model_id_str = "model-2a7dce758f6b98a549a02ae7fd3a0e321f6aede74df554f34d4509213185d7d1";
        let run_id = RunId::new(run_id_str).expect("run id");
        let model_id = ModelId::new(model_id_str).expect("model id");
        let total_marks = 1_012_u64;
        store
            .connection
            .execute(
                "INSERT INTO runs(id,job_id,attempt_id,plan_id,state,created_at_ms,\
                 last_committed_event_seq,semantic_digest,manifest_json) \
                 VALUES (?1,'job-fixture','attempt-fixture','plan-fixture','COMPLETED',0,1012,NULL,'{}')",
                [run_id_str],
            )
            .expect("insert fixture run");
        store
            .connection
            .execute(
                "INSERT INTO run_models(run_id,model_id,market,strategy_kind,strategy_json,\
                 status,last_committed_event_seq,account_mark_count) \
                 VALUES (?1,?2,'KRW-BTC','BUY_HOLD','{}','COMPLETED',1012,?3)",
                params![
                    run_id_str,
                    model_id_str,
                    i64::try_from(total_marks).expect("mark count")
                ],
            )
            .expect("insert fixture model");
        for seq in 1..=total_marks {
            let mut record = mark_for(
                model_id_str,
                seq,
                "299850.074962518740629685",
                "0.012345678901234567",
            );
            record.context.run_id = run_id.clone();
            record.source_bar_id =
                ObservationId::new(format!("obs-{seq:064x}")).expect("long observation id");
            record.mark_price = PriceKrw::new(decimal("111635000.12345678")).expect("price");
            record.position_value =
                QuoteAmount::new(decimal("299850.074962518740629685")).expect("position");
            record.state.qty = AssetQuantity::new(decimal("0.00268599")).expect("qty");
            record.state.price_basis =
                QuoteAmount::new(decimal("299850.074962518740629685")).expect("basis");
            store
                .connection
                .execute(
                    "INSERT INTO account_marks(run_id,model_id,event_seq,kind,\
                     cash_total_decimal,cash_free_decimal,cash_reserved_decimal,qty_decimal,\
                     price_basis_decimal,cumulative_fees_decimal,equity_decimal,source_bar_id,record_json) \
                     VALUES (?1,?2,?3,'EXECUTION_CLOSE','100','100','0','0','0','0',?4,?5,?6)",
                    params![
                        run_id_str,
                        model_id_str,
                        i64::try_from(seq).expect("seq"),
                        record.equity.get().to_string(),
                        record.source_bar_id.as_str(),
                        serde_json::to_string(&record).expect("serialize mark")
                    ],
                )
                .expect("insert mark");
        }

        let projection = store
            .equity_chart_projection(&run_id, &model_id, 512)
            .expect("project large marks within byte cap");
        let encoded = serde_json::to_vec(&projection).expect("encode projection");
        assert!(encoded.len() <= MAX_SERIALIZED_PROJECTION_BYTES);
        assert_eq!(projection.total_count, total_marks);
        assert_eq!(
            projection.sample_count,
            u64::try_from(projection.records.len()).expect("sample count")
        );
        assert!(projection.sampled);
        assert_eq!(
            projection.records.first().expect("first").context.event_seq,
            1
        );
        assert_eq!(
            projection.records.last().expect("last").context.event_seq,
            total_marks
        );
    }
}
