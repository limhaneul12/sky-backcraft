//! Bounded reads of one explicitly selected saved decision source.

mod paper_lifecycle;
#[cfg(any(test, feature = "test-support"))]
mod test_support;

use super::super::Store;
use backcraft_contracts::{
    AutomationEvent, AutomationEventKind, AutomationFillView, AutomationIntentId,
    AutomationOrderIdentifier, AutomationOrderView, AutomationReviewSnapshot, ContentHash,
    DecisionAnalysisComparisonTarget, DecisionAnalysisDecisionDetail, DecisionAnalysisDecisionId,
    DecisionAnalysisDecisionRow, DecisionAnalysisFence, DecisionAnalysisMode,
    DecisionAnalysisObservationClock, DecisionAnalysisObservationScope,
    DecisionAnalysisPeriodPlacement, DecisionAnalysisPopulation, DecisionAnalysisQuery,
    DecisionAnalysisSelection, DecisionAnalysisSource, DecisionAnalysisSourceSnapshot, LabError,
    MAX_DECISION_ANALYSIS_FACTS, MAX_DECISION_ANALYSIS_INPUT_BYTES, PaperEventKind,
    PolicyRevisionRef, SavedFactCaptureStatus, SignalRecord, UtcTimestamp,
};
use backcraft_reporting::reporting::decision_analysis::{
    DecisionAnalysisObservation, DecisionAnalysisReadSnapshot, DecisionAnalysisSourceData,
};
use rusqlite::params;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, Instant};

const PAPER_ANALYSIS_PAGE_SIZE: u32 = 100;
const MAX_DECISION_ANALYSIS_STORAGE_MILLIS: u64 = 15_000;

#[derive(Debug)]
struct DecisionAnalysisReadBudget {
    started: Instant,
}

impl DecisionAnalysisReadBudget {
    fn new() -> Self {
        Self {
            started: Instant::now(),
        }
    }

    fn check_elapsed(&self) -> Result<(), LabError> {
        if self.started.elapsed().as_millis() > u128::from(MAX_DECISION_ANALYSIS_STORAGE_MILLIS) {
            return Err(LabError::ResourceLimit(
                "decision analysis storage read exceeded its 15-second owner budget; choose a smaller saved session and request a fresh overview".into(),
            ));
        }
        Ok(())
    }

    fn deadline(&self) -> Result<Instant, LabError> {
        self.started
            .checked_add(Duration::from_millis(MAX_DECISION_ANALYSIS_STORAGE_MILLIS))
            .ok_or_else(|| LabError::ResourceLimit("decision analysis deadline overflow".into()))
    }
}

#[derive(Default)]
struct AutomationDecisionProjection {
    decisions: Vec<DecisionAnalysisDecisionDetail>,
    predecessor_candidates: Vec<DecisionAnalysisDecisionDetail>,
    observations: Vec<DecisionAnalysisObservation>,
    fact_count: usize,
    explanation_bytes: usize,
}

struct AutomationRecordProjection {
    detail: Option<DecisionAnalysisDecisionDetail>,
    warmup_observation: Option<DecisionAnalysisObservation>,
    linked_facts: usize,
    explanation_bytes: usize,
}

#[derive(Debug, Clone)]
struct PaperDecisionCandidate {
    event_sequence: u64,
    signal: SignalRecord,
}

struct PaperEventPrefix {
    events: Vec<backcraft_contracts::PaperSessionEvent>,
    observations: Vec<DecisionAnalysisObservation>,
    source_facts: usize,
}

struct PaperDecisionProjection {
    decisions: Vec<DecisionAnalysisDecisionDetail>,
    predecessor_candidates: Vec<DecisionAnalysisDecisionDetail>,
    linked_facts: usize,
    explanation_bytes: usize,
}

#[derive(Debug, Default)]
struct AutomationLifecycleIndex {
    orders_by_intent: HashMap<AutomationIntentId, Vec<AutomationOrderView>>,
    client_ids_by_intent: HashMap<AutomationIntentId, BTreeSet<AutomationOrderIdentifier>>,
    fills_by_client: HashMap<String, Vec<AutomationFillView>>,
    events_by_intent: HashMap<AutomationIntentId, Vec<AutomationEvent>>,
}

impl AutomationLifecycleIndex {
    fn from_snapshot(snapshot: &AutomationReviewSnapshot) -> Self {
        let mut index = Self::default();
        let mut intents_by_client: HashMap<String, BTreeSet<AutomationIntentId>> = HashMap::new();
        for review_order in &snapshot.orders {
            let order = &review_order.order;
            index
                .orders_by_intent
                .entry(order.intent_id.clone())
                .or_default()
                .push(order.clone());
            index
                .client_ids_by_intent
                .entry(order.intent_id.clone())
                .or_default()
                .insert(order.client_identifier.clone());
            intents_by_client
                .entry(order.client_identifier.as_str().to_owned())
                .or_default()
                .insert(order.intent_id.clone());
        }
        let mut intents_by_observation: HashMap<String, BTreeSet<AutomationIntentId>> =
            HashMap::new();
        let mut intents_by_raw_id = HashMap::new();
        for decision in &snapshot.decisions {
            intents_by_observation
                .entry(decision.observation_id.as_str().to_owned())
                .or_default()
                .insert(decision.intent_id.clone());
            intents_by_raw_id.insert(
                decision.intent_id.as_str().to_owned(),
                decision.intent_id.clone(),
            );
        }
        for event in &snapshot.events {
            let mut matched = BTreeSet::new();
            if let Some(intent_id) = event
                .detail
                .get("intent_id")
                .and_then(serde_json::Value::as_str)
                && let Some(intent_id) = intents_by_raw_id.get(intent_id)
            {
                matched.insert(intent_id.clone());
            }
            if let Some(client_id) = event
                .detail
                .get("client_identifier")
                .and_then(serde_json::Value::as_str)
                && let Some(intent_ids) = intents_by_client.get(client_id)
            {
                matched.extend(intent_ids.iter().cloned());
            }
            if let Some(observation_id) = event
                .detail
                .get("observation_id")
                .and_then(serde_json::Value::as_str)
                && let Some(intent_ids) = intents_by_observation.get(observation_id)
            {
                matched.extend(intent_ids.iter().cloned());
            }
            for intent_id in matched {
                index
                    .events_by_intent
                    .entry(intent_id)
                    .or_default()
                    .push(event.clone());
            }
        }
        for fill in &snapshot.fills {
            index
                .fills_by_client
                .entry(fill.fill.client_identifier.as_str().to_owned())
                .or_default()
                .push(fill.fill.clone());
        }
        index
    }

    fn take_for_intent(
        &mut self,
        intent_id: &AutomationIntentId,
    ) -> (
        Vec<AutomationOrderView>,
        Vec<AutomationFillView>,
        Vec<AutomationEvent>,
    ) {
        let orders = self.orders_by_intent.remove(intent_id).unwrap_or_default();
        let client_ids = self
            .client_ids_by_intent
            .remove(intent_id)
            .unwrap_or_default();
        let fills = client_ids
            .iter()
            .filter_map(|client_id| self.fills_by_client.get(client_id.as_str()))
            .flatten()
            .cloned()
            .collect();
        let events = self.events_by_intent.remove(intent_id).unwrap_or_default();
        (orders, fills, events)
    }
}

impl Store {
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn decision_analysis_snapshot(
        &mut self,
        query: &DecisionAnalysisQuery,
    ) -> Result<DecisionAnalysisReadSnapshot, LabError> {
        let mut budget = DecisionAnalysisReadBudget::new();
        let (selected, compared) = match query {
            DecisionAnalysisQuery::Overview { population } => (
                self.load_decision_population(population, None, "selected", false, &mut budget)?,
                None,
            ),
            DecisionAnalysisQuery::Decisions { selection, .. }
            | DecisionAnalysisQuery::Decision { selection, .. } => (
                self.load_decision_population(
                    &selection.population,
                    Some(&selection.fence),
                    "selected",
                    false,
                    &mut budget,
                )?,
                None,
            ),
            DecisionAnalysisQuery::Compare {
                selection, against, ..
            } => {
                let selected = self.load_decision_population(
                    &selection.population,
                    Some(&selection.fence),
                    "selected",
                    matches!(against, DecisionAnalysisComparisonTarget::Previous),
                    &mut budget,
                )?;
                let compared = match against {
                    DecisionAnalysisComparisonTarget::Previous => None,
                    DecisionAnalysisComparisonTarget::Selected { selection, .. } => {
                        Some(self.load_decision_population(
                            &selection.population,
                            Some(&selection.fence),
                            "compared",
                            false,
                            &mut budget,
                        )?)
                    }
                };
                (selected, compared)
            }
        };
        budget.check_elapsed()?;
        Ok(DecisionAnalysisReadSnapshot { selected, compared })
    }

    fn load_decision_population(
        &mut self,
        population: &DecisionAnalysisPopulation,
        expected_fence: Option<&DecisionAnalysisFence>,
        side: &str,
        include_predecessor_context: bool,
        budget: &mut DecisionAnalysisReadBudget,
    ) -> Result<DecisionAnalysisSourceData, LabError> {
        match &population.source {
            DecisionAnalysisSource::Paper { session_id } => self.load_paper_population(
                population,
                session_id,
                expected_fence,
                side,
                include_predecessor_context,
                budget,
            ),
            DecisionAnalysisSource::Automation { session_id } => self.load_automation_population(
                population,
                session_id,
                expected_fence,
                side,
                include_predecessor_context,
                budget,
            ),
        }
    }

    fn load_paper_population(
        &mut self,
        population: &DecisionAnalysisPopulation,
        session_id: &backcraft_contracts::PaperSessionId,
        expected_fence: Option<&DecisionAnalysisFence>,
        side: &str,
        include_predecessor_context: bool,
        budget: &mut DecisionAnalysisReadBudget,
    ) -> Result<DecisionAnalysisSourceData, LabError> {
        let expected_as_of = match expected_fence {
            Some(DecisionAnalysisFence::Paper { as_of_sequence }) => Some(*as_of_sequence),
            Some(DecisionAnalysisFence::Automation { .. }) => {
                return Err(LabError::InvalidConfig(
                    "paper source requires a paper event-sequence fence".into(),
                ));
            }
            None => None,
        };
        let mut page_limit = PAPER_ANALYSIS_PAGE_SIZE;
        budget.check_elapsed()?;
        let first = self.read_paper_page(session_id, None, expected_as_of, &mut page_limit)?;
        let as_of_sequence = first.as_of_sequence;
        validate_paper_population(
            population,
            &first.configuration.policy_ref,
            &first.configuration.markets,
        )?;
        if expected_as_of.is_some_and(|expected| expected != as_of_sequence) {
            return Err(LabError::InputHashMismatch(format!(
                "paper {side} snapshot fence differs for session {session_id}"
            )));
        }
        let configuration = first.configuration.clone();
        let mode = match first.mode {
            backcraft_contracts::PaperSessionMode::Simulated => DecisionAnalysisMode::Simulated,
        };
        let selection = DecisionAnalysisSelection {
            population: population.clone(),
            fence: DecisionAnalysisFence::Paper { as_of_sequence },
        };
        let source_snapshot = DecisionAnalysisSourceSnapshot {
            selection,
            mode,
            policy_ref: configuration.policy_ref.clone(),
        };
        // Admit cumulative original bytes before retaining the remaining decoded review pages.
        let (event_digests, event_bytes) =
            self.paper_event_digests(session_id, as_of_sequence, budget)?;
        let prefix =
            self.collect_paper_prefix(session_id, as_of_sequence, first, &mut page_limit, budget)?;
        validate_paper_event_digests(&event_digests, &prefix.events)?;
        let index =
            paper_lifecycle::PaperLifecycleIndex::from_events(&prefix.events, budget.deadline()?)?;
        let projection = project_paper_prefix(
            &prefix.events,
            &event_digests,
            &index,
            population,
            &source_snapshot.policy_ref,
            include_predecessor_context,
            budget,
        )?;
        let mut input_bytes = event_bytes;
        add_input_bytes(
            &mut input_bytes,
            super::super::serialized_json_len(&configuration)?,
        )?;
        input_bytes = input_bytes.saturating_add(projection.explanation_bytes);
        let fact_count = prefix.source_facts.saturating_add(projection.linked_facts);
        if input_bytes > MAX_DECISION_ANALYSIS_INPUT_BYTES
            || fact_count > MAX_DECISION_ANALYSIS_FACTS
        {
            return Err(analysis_limit("paper decision-analysis projection"));
        }
        Ok(DecisionAnalysisSourceData {
            source_snapshot,
            decisions: projection.decisions,
            predecessor_candidates: projection.predecessor_candidates,
            observations: prefix.observations,
        })
    }

    fn read_paper_page(
        &mut self,
        session_id: &backcraft_contracts::PaperSessionId,
        after_sequence: Option<u64>,
        as_of_sequence: Option<u64>,
        page_limit: &mut u32,
    ) -> Result<backcraft_contracts::PaperSessionReviewPage, LabError> {
        loop {
            match self.paper_review_events(session_id, after_sequence, as_of_sequence, *page_limit)
            {
                Err(LabError::ResourceLimit(_)) if *page_limit > 1 => {
                    *page_limit = (*page_limit / 2).max(1);
                }
                result => return result,
            }
        }
    }

    fn collect_paper_prefix(
        &mut self,
        session_id: &backcraft_contracts::PaperSessionId,
        as_of_sequence: u64,
        first_page: backcraft_contracts::PaperSessionReviewPage,
        page_limit: &mut u32,
        budget: &mut DecisionAnalysisReadBudget,
    ) -> Result<PaperEventPrefix, LabError> {
        let mut events = Vec::new();
        let mut observations = Vec::new();
        let mut source_facts = 0_usize;
        let mut after = first_page
            .page
            .next_cursor
            .as_ref()
            .map(|cursor| cursor.sequence);
        absorb_paper_page(
            first_page.page.items,
            &mut events,
            &mut source_facts,
            &mut observations,
            budget,
        )?;
        while let Some(after_sequence) = after {
            budget.check_elapsed()?;
            let page = self.read_paper_page(
                session_id,
                Some(after_sequence),
                Some(as_of_sequence),
                page_limit,
            )?;
            after = page.page.next_cursor.as_ref().map(|cursor| cursor.sequence);
            absorb_paper_page(
                page.page.items,
                &mut events,
                &mut source_facts,
                &mut observations,
                budget,
            )?;
        }
        if u64::try_from(events.len()).ok() != Some(as_of_sequence) {
            return Err(LabError::DataCorrupt(
                "paper event vector differs from its fixed sequence prefix".into(),
            ));
        }
        Ok(PaperEventPrefix {
            events,
            observations,
            source_facts,
        })
    }

    fn paper_event_digests(
        &self,
        session_id: &backcraft_contracts::PaperSessionId,
        as_of_sequence: u64,
        budget: &DecisionAnalysisReadBudget,
    ) -> Result<(HashMap<u64, ContentHash>, usize), LabError> {
        if as_of_sequence
            > u64::try_from(MAX_DECISION_ANALYSIS_FACTS)
                .map_err(|_| LabError::ResourceLimit("paper event count limit overflow".into()))?
        {
            return Err(analysis_limit("paper source prefix event count"));
        }
        let cutoff = i64::try_from(as_of_sequence).map_err(|_| {
            LabError::ResourceLimit("paper analysis fence exceeds SQLite range".into())
        })?;
        let mut statement = self
            .connection
            .prepare(
                "SELECT sequence,length(CAST(event_json AS BLOB)),event_json \
                 FROM paper_session_events WHERE session_id=?1 AND sequence<=?2 \
                 ORDER BY sequence",
            )
            .map_err(super::super::sql_error)?;
        let mut rows = statement
            .query(params![session_id.as_str(), cutoff])
            .map_err(super::super::sql_error)?;
        let capacity = usize::try_from(as_of_sequence).map_err(|_| {
            LabError::ResourceLimit("paper analysis fence exceeds memory range".into())
        })?;
        let mut digests = HashMap::with_capacity(capacity);
        let mut bytes = 0_usize;
        while let Some(row) = rows.next().map_err(super::super::sql_error)? {
            budget.check_elapsed()?;
            let sequence: i64 = row.get(0).map_err(super::super::sql_error)?;
            let stored_bytes: i64 = row.get(1).map_err(super::super::sql_error)?;
            let event_json: String = row.get(2).map_err(super::super::sql_error)?;
            let stored_bytes = usize::try_from(stored_bytes)
                .map_err(|_| LabError::DataCorrupt("negative paper event byte length".into()))?;
            if event_json.len() != stored_bytes {
                return Err(LabError::DataCorrupt(
                    "paper event JSON byte length differs from its stored length".into(),
                ));
            }
            bytes = admit_paper_event_json_bytes(bytes, stored_bytes)?;
            let sequence = u64::try_from(sequence)
                .map_err(|_| LabError::DataCorrupt("negative paper event sequence".into()))?;
            if digests.len() >= MAX_DECISION_ANALYSIS_FACTS {
                return Err(analysis_limit("paper source prefix event count"));
            }
            if digests
                .insert(sequence, ContentHash::of_bytes(event_json.as_bytes()))
                .is_some()
            {
                return Err(LabError::DataCorrupt(
                    "paper event prefix repeats a durable sequence".into(),
                ));
            }
        }
        if u64::try_from(digests.len()).ok() != Some(as_of_sequence) {
            return Err(LabError::DataCorrupt(
                "paper raw event digest count differs from its fixed sequence prefix".into(),
            ));
        }
        Ok((digests, bytes))
    }

    fn load_automation_population(
        &mut self,
        population: &DecisionAnalysisPopulation,
        session_id: &backcraft_contracts::AutomationSessionId,
        expected_fence: Option<&DecisionAnalysisFence>,
        side: &str,
        include_predecessor_context: bool,
        budget: &mut DecisionAnalysisReadBudget,
    ) -> Result<DecisionAnalysisSourceData, LabError> {
        let expected_digest = match expected_fence {
            Some(DecisionAnalysisFence::Automation { snapshot_digest }) => Some(snapshot_digest),
            Some(DecisionAnalysisFence::Paper { .. }) => {
                return Err(LabError::InvalidConfig(
                    "automation source requires an automation snapshot-digest fence".into(),
                ));
            }
            None => None,
        };
        budget.check_elapsed()?;
        let snapshot = self.automation_review_snapshot(session_id)?;
        if snapshot.session.session_id != *session_id
            || snapshot.frozen_policy.reference != snapshot.session.policy_ref
        {
            return Err(LabError::DataCorrupt(
                "automation decision-analysis snapshot identity differs".into(),
            ));
        }
        if population
            .market
            .as_ref()
            .is_some_and(|market| market != &snapshot.session.market)
        {
            return Err(LabError::InvalidConfig(
                "requested market does not match the saved automation session market".into(),
            ));
        }
        validate_policy_filter(population, &snapshot.session.policy_ref)?;
        let manifest =
            backcraft_reporting::reporting::automation_review::export_manifest(&snapshot)?;
        budget.check_elapsed()?;
        if expected_digest.is_some_and(|expected| expected != &manifest.snapshot_digest) {
            return Err(LabError::InputHashMismatch(format!(
                "automation {side} source/session {session_id} changed after its overview; refresh that selection"
            )));
        }
        let fence = DecisionAnalysisFence::Automation {
            snapshot_digest: manifest.snapshot_digest,
        };
        let selection = DecisionAnalysisSelection {
            population: population.clone(),
            fence,
        };
        let mode = match snapshot.session.mode {
            backcraft_contracts::AutomationSessionMode::Mock => DecisionAnalysisMode::Mock,
            backcraft_contracts::AutomationSessionMode::Live => DecisionAnalysisMode::Live,
        };
        let source_snapshot = DecisionAnalysisSourceSnapshot {
            selection,
            mode,
            policy_ref: snapshot.session.policy_ref.clone(),
        };
        let encoded_bytes = validate_automation_source_bounds(&snapshot)?;
        budget.check_elapsed()?;
        let projection =
            automation_decisions(&snapshot, population, include_predecessor_context, budget)?;
        budget.check_elapsed()?;
        let mut observations = projection.observations;
        append_automation_event_observations(&mut observations, &snapshot)?;
        let fact_count = projection.fact_count.saturating_add(observations.len());
        let decoded_bytes = encoded_bytes.saturating_add(projection.explanation_bytes);
        if fact_count > MAX_DECISION_ANALYSIS_FACTS
            || decoded_bytes > MAX_DECISION_ANALYSIS_INPUT_BYTES
        {
            return Err(analysis_limit("automation decision-analysis projection"));
        }
        Ok(DecisionAnalysisSourceData {
            source_snapshot,
            decisions: projection.decisions,
            predecessor_candidates: projection.predecessor_candidates,
            observations,
        })
    }
}

fn validate_automation_source_bounds(
    snapshot: &AutomationReviewSnapshot,
) -> Result<usize, LabError> {
    let fact_count = snapshot
        .decisions
        .len()
        .saturating_add(snapshot.orders.len())
        .saturating_add(snapshot.fills.len())
        .saturating_add(snapshot.events.len())
        .saturating_add(snapshot.candles.len())
        .saturating_add(snapshot.fee_accruals.len());
    if fact_count > MAX_DECISION_ANALYSIS_FACTS {
        return Err(analysis_limit("automation source fact count"));
    }
    let encoded_bytes = super::super::serialized_json_len(snapshot)?;
    if encoded_bytes > MAX_DECISION_ANALYSIS_INPUT_BYTES {
        return Err(analysis_limit("automation decoded source bytes"));
    }
    Ok(encoded_bytes)
}

fn validate_paper_population(
    population: &DecisionAnalysisPopulation,
    saved_policy_ref: &PolicyRevisionRef,
    saved_markets: &[backcraft_contracts::PaperMarketStart],
) -> Result<(), LabError> {
    validate_policy_filter(population, saved_policy_ref)?;
    if population
        .market
        .as_ref()
        .is_some_and(|market| !saved_markets.iter().any(|saved| &saved.market == market))
    {
        return Err(LabError::InvalidConfig(
            "requested market is absent from the saved paper session configuration".into(),
        ));
    }
    Ok(())
}

fn validate_paper_event_digests(
    digests: &HashMap<u64, ContentHash>,
    events: &[backcraft_contracts::PaperSessionEvent],
) -> Result<(), LabError> {
    if digests.len() != events.len()
        || events
            .iter()
            .any(|event| !digests.contains_key(&event.sequence))
    {
        return Err(LabError::DataCorrupt(
            "paper raw event digests differ from the decoded fixed prefix".into(),
        ));
    }
    Ok(())
}

fn admit_paper_event_json_bytes(total: usize, event_bytes: usize) -> Result<usize, LabError> {
    let total = total.checked_add(event_bytes).ok_or_else(|| {
        LabError::ResourceLimit("paper stored event JSON byte count overflow".into())
    })?;
    if total > MAX_DECISION_ANALYSIS_INPUT_BYTES {
        return Err(analysis_limit("paper stored event JSON bytes"));
    }
    Ok(total)
}

fn validate_policy_filter(
    population: &DecisionAnalysisPopulation,
    saved_policy_ref: &PolicyRevisionRef,
) -> Result<(), LabError> {
    if population
        .policy_ref
        .as_ref()
        .is_some_and(|policy_ref| policy_ref != saved_policy_ref)
    {
        return Err(LabError::InvalidConfig(
            "requested policy revision differs from the saved session configuration".into(),
        ));
    }
    Ok(())
}

fn absorb_paper_page(
    events: Vec<backcraft_contracts::PaperSessionEvent>,
    prefix: &mut Vec<backcraft_contracts::PaperSessionEvent>,
    fact_count: &mut usize,
    observations: &mut Vec<DecisionAnalysisObservation>,
    budget: &mut DecisionAnalysisReadBudget,
) -> Result<(), LabError> {
    for event in events {
        budget.check_elapsed()?;
        *fact_count = fact_count
            .saturating_add(1)
            .saturating_add(event.signals.len())
            .saturating_add(event.orders.len())
            .saturating_add(event.order_events.len())
            .saturating_add(event.fills.len())
            .saturating_add(event.account_marks.len())
            .saturating_add(event.episodes.len());
        if *fact_count > MAX_DECISION_ANALYSIS_FACTS {
            return Err(analysis_limit("paper source prefix fact count"));
        }
        observations.extend(paper_observations(&event)?);
        prefix.push(event);
    }
    Ok(())
}

fn project_paper_prefix(
    events: &[backcraft_contracts::PaperSessionEvent],
    event_digests: &HashMap<u64, ContentHash>,
    index: &paper_lifecycle::PaperLifecycleIndex<'_>,
    population: &DecisionAnalysisPopulation,
    policy_ref: &PolicyRevisionRef,
    include_predecessor_context: bool,
    budget: &mut DecisionAnalysisReadBudget,
) -> Result<PaperDecisionProjection, LabError> {
    let mut decisions = Vec::new();
    let mut predecessor_candidates = BTreeMap::new();
    let mut linked_facts = 0_usize;
    let mut explanation_bytes = 0_usize;
    for event in events {
        budget.check_elapsed()?;
        for signal in &event.signals {
            if population
                .market
                .as_ref()
                .is_some_and(|market| market != &signal.context.market)
            {
                continue;
            }
            if include_predecessor_context && signal.decision_available_at < population.period.start
            {
                let candidate = PaperDecisionCandidate {
                    event_sequence: event.sequence,
                    signal: signal.clone(),
                };
                let replace = predecessor_candidates
                    .get(&signal.context.market)
                    .is_none_or(|existing: &PaperDecisionCandidate| {
                        compare_paper_candidates(&candidate, existing).is_gt()
                    });
                if replace {
                    predecessor_candidates.insert(signal.context.market.clone(), candidate);
                }
                continue;
            }
            if placement(population, Some(signal.decision_available_at)).is_none() {
                continue;
            }
            let event_digest = event_digests.get(&event.sequence).ok_or_else(|| {
                LabError::DataCorrupt("paper event digest is absent from its prefix".into())
            })?;
            let detail = paper_decision_detail(
                index,
                event.sequence,
                signal,
                policy_ref,
                event_digest,
                population,
            )?;
            linked_facts = linked_facts
                .saturating_add(detail.explanation.orders.len())
                .saturating_add(detail.explanation.fills.len());
            add_input_bytes(
                &mut explanation_bytes,
                super::super::serialized_json_len(&detail.explanation)?,
            )?;
            decisions.push(detail);
        }
    }

    let mut predecessors = Vec::new();
    for candidate in predecessor_candidates.into_values() {
        budget.check_elapsed()?;
        if candidate.signal.decision_available_at >= population.period.start {
            return Err(LabError::DataCorrupt(
                "paper predecessor does not precede selected period".into(),
            ));
        }
        let event_digest = event_digests
            .get(&candidate.event_sequence)
            .ok_or_else(|| {
                LabError::DataCorrupt("paper predecessor digest is absent from its prefix".into())
            })?;
        let mut context_population = population.clone();
        context_population.period = backcraft_contracts::DecisionAnalysisPeriod {
            start: candidate.signal.decision_available_at,
            end: population.period.start,
        };
        let detail = paper_decision_detail(
            index,
            candidate.event_sequence,
            &candidate.signal,
            policy_ref,
            event_digest,
            &context_population,
        )?;
        linked_facts = linked_facts
            .saturating_add(detail.explanation.orders.len())
            .saturating_add(detail.explanation.fills.len());
        add_input_bytes(
            &mut explanation_bytes,
            super::super::serialized_json_len(&detail.explanation)?,
        )?;
        predecessors.push(detail);
    }
    Ok(PaperDecisionProjection {
        decisions,
        predecessor_candidates: predecessors,
        linked_facts,
        explanation_bytes,
    })
}

fn paper_decision_detail(
    index: &paper_lifecycle::PaperLifecycleIndex<'_>,
    event_sequence: u64,
    signal: &SignalRecord,
    policy_ref: &PolicyRevisionRef,
    event_digest: &ContentHash,
    population: &DecisionAnalysisPopulation,
) -> Result<DecisionAnalysisDecisionDetail, LabError> {
    let explanation = index.explanation(signal, policy_ref)?;
    let period_placement = placement(population, explanation.decision_time).ok_or_else(|| {
        LabError::DataCorrupt("out-of-period paper signal escaped selection".into())
    })?;
    let row = paper_analysis_row(
        event_sequence,
        signal,
        policy_ref,
        event_digest,
        &explanation,
        period_placement,
    );
    let unified_rationale = Some(explanation.unified_rationale());
    Ok(DecisionAnalysisDecisionDetail {
        row,
        explanation,
        unified_rationale,
    })
}

fn paper_observations(
    event: &backcraft_contracts::PaperSessionEvent,
) -> Result<Vec<DecisionAnalysisObservation>, LabError> {
    let Some(kind) = paper_observation_kind(event.kind)? else {
        return Ok(Vec::new());
    };
    let event_time = event.finalized_at.or(event.source_event_at);
    match event.kind {
        PaperEventKind::DecisionDeferred => paper_deferred_observation(event, kind, event_time),
        PaperEventKind::Pause
        | PaperEventKind::Resume
        | PaperEventKind::Stop
        | PaperEventKind::RecoveryRequired => {
            paper_session_control_observation(event, kind, event_time)
        }
        PaperEventKind::ProviderRecovery => paper_recovery_observations(event, kind, event_time),
        PaperEventKind::CandleProcessed => Ok(Vec::new()),
    }
}

fn paper_observation_kind(kind: PaperEventKind) -> Result<Option<String>, LabError> {
    match kind {
        PaperEventKind::CandleProcessed => Ok(None),
        PaperEventKind::DecisionDeferred
        | PaperEventKind::Pause
        | PaperEventKind::Resume
        | PaperEventKind::Stop
        | PaperEventKind::RecoveryRequired
        | PaperEventKind::ProviderRecovery => serde_json::to_value(kind)?
            .as_str()
            .map(|value| Some(value.to_owned()))
            .ok_or_else(|| LabError::DataCorrupt("paper event kind is not a string".into())),
    }
}

fn paper_deferred_observation(
    event: &backcraft_contracts::PaperSessionEvent,
    kind: String,
    event_time: Option<UtcTimestamp>,
) -> Result<Vec<DecisionAnalysisObservation>, LabError> {
    let (scope, basis_time, at) = if let Some(preparation) = &event.preparation {
        if event
            .market
            .as_ref()
            .is_some_and(|market| market != &preparation.market)
        {
            return Err(LabError::DataCorrupt(
                "paper deferred event and preparation market identities differ".into(),
            ));
        }
        (
            DecisionAnalysisObservationScope::Market {
                market: preparation.market.clone(),
            },
            DecisionAnalysisObservationClock::PreparationDecisionTime,
            Some(preparation.decision_time),
        )
    } else if let Some(market) = &event.market {
        (
            DecisionAnalysisObservationScope::Market {
                market: market.clone(),
            },
            DecisionAnalysisObservationClock::PaperSourceOrFinalizedTime,
            event_time,
        )
    } else {
        (
            DecisionAnalysisObservationScope::Unknown,
            DecisionAnalysisObservationClock::PaperSourceOrFinalizedTime,
            event_time,
        )
    };
    Ok(vec![paper_observation_record(kind, basis_time, scope, at)])
}

fn paper_session_control_observation(
    event: &backcraft_contracts::PaperSessionEvent,
    kind: String,
    event_time: Option<UtcTimestamp>,
) -> Result<Vec<DecisionAnalysisObservation>, LabError> {
    if event.market.is_some() {
        return Err(LabError::DataCorrupt(
            "whole-session paper control event has a market identity".into(),
        ));
    }
    Ok(vec![paper_observation_record(
        kind,
        DecisionAnalysisObservationClock::PaperSourceOrFinalizedTime,
        DecisionAnalysisObservationScope::SessionWide,
        event_time,
    )])
}

fn paper_recovery_observations(
    event: &backcraft_contracts::PaperSessionEvent,
    kind: String,
    event_time: Option<UtcTimestamp>,
) -> Result<Vec<DecisionAnalysisObservation>, LabError> {
    let mut markets = event
        .provider_recovery
        .as_ref()
        .into_iter()
        .flat_map(|recovery| recovery.checkpoint_transitions.iter())
        .map(|transition| transition.market.clone())
        .collect::<BTreeSet<_>>();
    if let Some(event_market) = &event.market {
        if !markets.is_empty() && !markets.contains(event_market) {
            return Err(LabError::DataCorrupt(
                "paper provider-recovery market conflicts with its checkpoint transitions".into(),
            ));
        }
        markets.insert(event_market.clone());
    }
    if markets.is_empty() {
        return Ok(vec![paper_observation_record(
            kind,
            DecisionAnalysisObservationClock::PaperSourceOrFinalizedTime,
            DecisionAnalysisObservationScope::Unknown,
            event_time,
        )]);
    }
    Ok(markets
        .into_iter()
        .map(|market| {
            paper_observation_record(
                kind.clone(),
                DecisionAnalysisObservationClock::PaperSourceOrFinalizedTime,
                DecisionAnalysisObservationScope::Market { market },
                event_time,
            )
        })
        .collect())
}

fn paper_observation_record(
    kind: String,
    basis_time: DecisionAnalysisObservationClock,
    scope: DecisionAnalysisObservationScope,
    at: Option<UtcTimestamp>,
) -> DecisionAnalysisObservation {
    DecisionAnalysisObservation {
        kind,
        basis_time,
        scope,
        at,
    }
}

fn compare_paper_candidates(
    left: &PaperDecisionCandidate,
    right: &PaperDecisionCandidate,
) -> std::cmp::Ordering {
    left.signal
        .decision_available_at
        .cmp(&right.signal.decision_available_at)
        .then_with(|| left.event_sequence.cmp(&right.event_sequence))
        .then_with(|| {
            left.signal
                .signal_id
                .as_str()
                .cmp(right.signal.signal_id.as_str())
        })
}

fn paper_analysis_row(
    event_sequence: u64,
    signal: &SignalRecord,
    policy_ref: &PolicyRevisionRef,
    event_digest: &ContentHash,
    explanation: &backcraft_contracts::RecordedDecisionExplanation,
    period_placement: DecisionAnalysisPeriodPlacement,
) -> DecisionAnalysisDecisionRow {
    DecisionAnalysisDecisionRow {
        decision_id: DecisionAnalysisDecisionId::Paper {
            event_sequence,
            signal_id: signal.signal_id.clone(),
        },
        market: signal.context.market.clone(),
        decision_time: explanation.decision_time,
        period_placement,
        policy_ref: policy_ref.clone(),
        saved_fact_digest: event_digest.clone(),
        strategy_action: explanation.strategy_action,
        constrained_action: explanation.constrained_action,
        execution_state: explanation.execution_state,
        reasons: explanation.reasons.clone(),
    }
}

fn automation_decisions(
    snapshot: &AutomationReviewSnapshot,
    population: &DecisionAnalysisPopulation,
    include_predecessor_context: bool,
    budget: &mut DecisionAnalysisReadBudget,
) -> Result<AutomationDecisionProjection, LabError> {
    let mut lifecycle = AutomationLifecycleIndex::from_snapshot(snapshot);
    let mut decisions = Vec::with_capacity(snapshot.decisions.len());
    let mut predecessor_candidates = Vec::new();
    let mut observations = Vec::new();
    let mut bytes = 0_usize;
    let mut fact_count = 0_usize;
    for decision in &snapshot.decisions {
        budget.check_elapsed()?;
        fact_count = fact_count.saturating_add(1);
        let decision_in_period = placement(population, Some(decision.decision_time_utc)).is_some();
        let warmup_candidate = has_saved_policy_warmup_marker(&decision.evaluation);
        if !decision_in_period && !warmup_candidate {
            continue;
        }
        let projection = project_automation_record(
            snapshot,
            decision,
            &mut lifecycle,
            DecisionAnalysisPeriodPlacement::InPeriod,
        )?;
        fact_count = fact_count.saturating_add(projection.linked_facts);
        if fact_count > MAX_DECISION_ANALYSIS_FACTS {
            return Err(analysis_limit("automation decision-analysis rows"));
        }
        add_input_bytes(&mut bytes, projection.explanation_bytes)?;
        if let Some(warmup) = projection.warmup_observation
            && placement(population, warmup.at).is_some()
        {
            observations.push(warmup);
        }
        if decision_in_period && let Some(detail) = projection.detail {
            decisions.push(detail);
        }
    }

    if include_predecessor_context {
        let mut prior_decisions = snapshot
            .decisions
            .iter()
            .filter(|decision| {
                decision.decision_time_utc < population.period.start
                    && !has_saved_policy_warmup_marker(&decision.evaluation)
            })
            .collect::<Vec<_>>();
        prior_decisions.sort_by(|left, right| {
            right
                .decision_time_utc
                .cmp(&left.decision_time_utc)
                .then_with(|| right.intent_id.cmp(&left.intent_id))
        });
        for decision in prior_decisions {
            budget.check_elapsed()?;
            fact_count = fact_count.saturating_add(1);
            let projection = project_automation_record(
                snapshot,
                decision,
                &mut lifecycle,
                DecisionAnalysisPeriodPlacement::InPeriod,
            )?;
            fact_count = fact_count.saturating_add(projection.linked_facts);
            if fact_count > MAX_DECISION_ANALYSIS_FACTS {
                return Err(analysis_limit("automation predecessor linkage facts"));
            }
            add_input_bytes(&mut bytes, projection.explanation_bytes)?;
            if projection.warmup_observation.is_some() {
                continue;
            }
            let detail = projection.detail.ok_or_else(|| {
                LabError::DataCorrupt("automation predecessor projection has no decision".into())
            })?;
            let decision_time = detail.row.decision_time.ok_or_else(|| {
                LabError::DataCorrupt("automation predecessor has no saved decision time".into())
            })?;
            if decision_time >= population.period.start {
                return Err(LabError::DataCorrupt(
                    "automation predecessor does not precede selected period".into(),
                ));
            }
            predecessor_candidates.push(detail);
            break;
        }
    }
    budget.check_elapsed()?;
    Ok(AutomationDecisionProjection {
        decisions,
        predecessor_candidates,
        observations,
        fact_count,
        explanation_bytes: bytes,
    })
}

fn project_automation_record(
    snapshot: &AutomationReviewSnapshot,
    decision: &backcraft_contracts::AutomationDecisionRecord,
    lifecycle: &mut AutomationLifecycleIndex,
    period_placement: DecisionAnalysisPeriodPlacement,
) -> Result<AutomationRecordProjection, LabError> {
    let (orders, fills, events) = lifecycle.take_for_intent(&decision.intent_id);
    let linked_facts = orders.len() + fills.len() + events.len();
    let explanation =
        backcraft_reporting::reporting::decision_explanation::automation_recorded_decision(
            &snapshot.session.policy_ref,
            decision,
            &orders,
            &fills,
            &events,
        )?;
    let explanation_bytes = super::super::serialized_json_len(&explanation)?;
    if explanation.condition_trace_capture == SavedFactCaptureStatus::NotDecisionEvent {
        if !orders.is_empty() || !fills.is_empty() {
            return Err(LabError::DataCorrupt(
                "saved POLICY_WARMUP intent has linked order or fill facts".into(),
            ));
        }
        return Ok(AutomationRecordProjection {
            detail: None,
            warmup_observation: Some(warmup_observation(decision, &events)?),
            linked_facts,
            explanation_bytes,
        });
    }
    let row = automation_decision_row(
        decision,
        &snapshot.session.market,
        &snapshot.session.policy_ref,
        &explanation,
        period_placement,
    );
    Ok(AutomationRecordProjection {
        detail: Some(DecisionAnalysisDecisionDetail {
            row,
            unified_rationale: Some(explanation.unified_rationale()),
            explanation,
        }),
        warmup_observation: None,
        linked_facts,
        explanation_bytes,
    })
}

fn automation_decision_row(
    decision: &backcraft_contracts::AutomationDecisionRecord,
    market: &backcraft_contracts::MarketId,
    policy_ref: &PolicyRevisionRef,
    explanation: &backcraft_contracts::RecordedDecisionExplanation,
    period_placement: DecisionAnalysisPeriodPlacement,
) -> DecisionAnalysisDecisionRow {
    DecisionAnalysisDecisionRow {
        decision_id: DecisionAnalysisDecisionId::Automation {
            intent_id: decision.intent_id.clone(),
        },
        market: market.clone(),
        decision_time: explanation.decision_time,
        period_placement,
        policy_ref: policy_ref.clone(),
        saved_fact_digest: decision.evaluation_digest.clone(),
        strategy_action: explanation.strategy_action,
        constrained_action: explanation.constrained_action,
        execution_state: explanation.execution_state,
        reasons: explanation.reasons.clone(),
    }
}

fn warmup_observation(
    decision: &backcraft_contracts::AutomationDecisionRecord,
    events: &[AutomationEvent],
) -> Result<DecisionAnalysisObservation, LabError> {
    if !has_saved_policy_warmup_marker(&decision.evaluation) {
        return Err(LabError::DataCorrupt(
            "automation NotDecisionEvent classification has no saved POLICY_WARMUP marker".into(),
        ));
    }
    let event_time = events
        .iter()
        .find(|event| {
            event.kind == AutomationEventKind::SignalObserved
                && event
                    .detail
                    .get("intent_id")
                    .and_then(serde_json::Value::as_str)
                    == Some(decision.intent_id.as_str())
        })
        .map_or(decision.recorded_at_utc, |event| event.at_utc);
    Ok(DecisionAnalysisObservation {
        kind: "POLICY_WARMUP".into(),
        basis_time: DecisionAnalysisObservationClock::AutomationEventTime,
        scope: DecisionAnalysisObservationScope::Market {
            market: backcraft_contracts::MarketId::parse_upbit(&decision.candle.candle.market)?,
        },
        at: Some(event_time),
    })
}

fn has_saved_policy_warmup_marker(evaluation: &serde_json::Value) -> bool {
    ["phase", "kind"]
        .iter()
        .any(|key| evaluation.get(key).and_then(serde_json::Value::as_str) == Some("POLICY_WARMUP"))
}

fn is_automation_observation(kind: AutomationEventKind) -> bool {
    matches!(
        kind,
        AutomationEventKind::Started
            | AutomationEventKind::Paused
            | AutomationEventKind::Resumed
            | AutomationEventKind::Stopped
            | AutomationEventKind::CandleObserved
            | AutomationEventKind::DecisionDeferred
            | AutomationEventKind::NeedsReconciliation
            | AutomationEventKind::RecoveryBlocked
            | AutomationEventKind::BaselineRecorded
            | AutomationEventKind::BaselineBlocked
    )
}

fn append_automation_event_observations(
    observations: &mut Vec<DecisionAnalysisObservation>,
    snapshot: &AutomationReviewSnapshot,
) -> Result<(), LabError> {
    let candles_by_id: BTreeMap<&str, &backcraft_contracts::CandleObservation> = snapshot
        .candles
        .iter()
        .map(|candle| (candle.id.as_str(), candle))
        .collect();
    let orders_by_client_id: BTreeMap<&str, &backcraft_contracts::AutomationOrderView> = snapshot
        .orders
        .iter()
        .map(|order| (order.order.client_identifier.as_str(), &order.order))
        .collect();
    for event in &snapshot.events {
        if is_automation_observation(event.kind) {
            observations.push(DecisionAnalysisObservation {
                kind: serde_json::to_value(event.kind)?
                    .as_str()
                    .ok_or_else(|| {
                        LabError::DataCorrupt("automation event kind is not a string".into())
                    })?
                    .to_owned(),
                basis_time: DecisionAnalysisObservationClock::AutomationEventTime,
                scope: automation_observation_scope_indexed(
                    event,
                    snapshot,
                    &candles_by_id,
                    &orders_by_client_id,
                )?,
                at: Some(event.at_utc),
            });
        }
    }
    Ok(())
}

fn automation_observation_scope_indexed(
    event: &AutomationEvent,
    snapshot: &AutomationReviewSnapshot,
    candles_by_id: &BTreeMap<&str, &backcraft_contracts::CandleObservation>,
    orders_by_client_id: &BTreeMap<&str, &backcraft_contracts::AutomationOrderView>,
) -> Result<DecisionAnalysisObservationScope, LabError> {
    let direct_market = if let Some(value) = event.detail.get("market") {
        let code = value.as_str().ok_or_else(|| {
            LabError::DataCorrupt("automation observation market is not text".into())
        })?;
        Some(backcraft_contracts::MarketId::parse_upbit(code)?)
    } else {
        None
    };
    if matches!(
        event.kind,
        AutomationEventKind::Started
            | AutomationEventKind::Paused
            | AutomationEventKind::Resumed
            | AutomationEventKind::Stopped
    ) {
        if direct_market.is_some() {
            return Err(LabError::DataCorrupt(
                "whole-session automation control event has a market identity".into(),
            ));
        }
        return Ok(DecisionAnalysisObservationScope::SessionWide);
    }

    let mut markets = BTreeSet::new();
    if let Some(market) = direct_market {
        markets.insert(market);
    }
    if let Some(observation_id) = event
        .detail
        .get("observation_id")
        .and_then(serde_json::Value::as_str)
        && let Some(candle) = candles_by_id.get(observation_id)
    {
        markets.insert(backcraft_contracts::MarketId::parse_upbit(
            &candle.candle.market,
        )?);
    }
    if let Some(client_identifier) = event
        .detail
        .get("client_identifier")
        .and_then(serde_json::Value::as_str)
        && let Some(order) = orders_by_client_id.get(client_identifier)
    {
        markets.insert(order.market.clone());
    }
    if markets.len() > 1
        || markets
            .iter()
            .any(|market| market != &snapshot.session.market)
    {
        return Err(LabError::DataCorrupt(
            "automation observation has contradictory saved market identities".into(),
        ));
    }
    Ok(markets
        .into_iter()
        .next()
        .map_or(DecisionAnalysisObservationScope::Unknown, |market| {
            DecisionAnalysisObservationScope::Market { market }
        }))
}

fn placement(
    population: &DecisionAnalysisPopulation,
    decision_time: Option<UtcTimestamp>,
) -> Option<DecisionAnalysisPeriodPlacement> {
    match decision_time {
        Some(time) if time >= population.period.start && time < population.period.end => {
            Some(DecisionAnalysisPeriodPlacement::InPeriod)
        }
        None => Some(DecisionAnalysisPeriodPlacement::Unplaced),
        Some(_) => None,
    }
}

fn add_input_bytes(total: &mut usize, bytes: usize) -> Result<(), LabError> {
    *total = total.saturating_add(bytes);
    if *total > MAX_DECISION_ANALYSIS_INPUT_BYTES {
        return Err(analysis_limit("decoded decision-analysis source bytes"));
    }
    Ok(())
}

fn analysis_limit(scope: &str) -> LabError {
    LabError::ResourceLimit(format!(
        "{scope} exceeds the complete saved-source decision-analysis bound; choose a smaller saved session and request a fresh overview"
    ))
}

#[cfg(test)]
mod tests;
