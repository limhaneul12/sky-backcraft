use super::{
    ReplayQualification, build_review, export_run, read_export_package, semantic_digest, verify_run,
};
use backcraft_contracts::*;
use rust_decimal::Decimal;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use super::test_support::{
    bps, dec, fixture, multi_market_fixture, policy_fixture, price, qty, quote,
    refresh_bundle_hashes, signed, ts, weight, weight_ratio,
};

#[test]
fn f07_hand_accounting_fixture_passes_exact_independent_verification() {
    let bundle = fixture();
    let report = verify_run(&bundle);
    assert_eq!(
        report.status,
        ValidationStatus::Pass,
        "{:?}",
        report.findings
    );
    let final_mark = bundle.models[0]
        .account_marks
        .last()
        .expect("fixture final mark");
    assert_eq!(final_mark.state.cash_total.get(), dec("2077.90"));
    assert_eq!(final_mark.state.gross_realized.get(), dec("80"));
    assert_eq!(final_mark.state.cumulative_fees.get(), dec("2.10"));
    assert_eq!(final_mark.equity.get(), dec("2077.90"));
}

#[test]
fn price_cost_units_and_linked_episode_exit_reasons_are_explicit() {
    let bundle = fixture();
    let mut example = bundle.models[0].fills[0].clone();
    example.price_cost_attribution = signed("43000");
    example.qty = qty("0.07028686");
    assert_eq!(
        super::fill_price_cost_quote(&example)
            .expect("quantity-weighted quote cost")
            .get(),
        dec("3022.33498")
    );

    let review = build_review(&bundle).expect("review with typed cost and exit presentation");
    let model = &review.models[0];
    assert_eq!(
        model.costs.embedded_price_cost_attribution.get(),
        dec("200")
    );
    assert_eq!(
        model.costs.embedded_price_cost_attribution_unit,
        PriceCostAttributionUnit::Krw
    );
    assert_eq!(
        model.episode_summaries[0].exit_details.execution_result,
        Some(ReasonCode::MarketFilled)
    );
    assert_eq!(
        model.episode_summaries[0]
            .exit_details
            .strategy_exit_reasons,
        vec![ReasonCode::BandExit]
    );

    let mut terminal_episode = bundle.models[0].episodes[0].clone();
    terminal_episode.exit_reason = Some(ReasonCode::ArtificialTerminalExit);
    let mut terminal_fill = bundle.models[0].fills[1].clone();
    terminal_fill.artificial_terminal_exit = true;
    let terminal_order = bundle.models[0]
        .orders
        .iter()
        .find(|order| order.order_id == terminal_fill.order_id)
        .expect("terminal order");
    let mut terminal_signal = bundle.models[0]
        .signals
        .iter()
        .find(|signal| signal.signal_id == terminal_order.parent_signal_id)
        .expect("terminal signal")
        .clone();
    terminal_signal.reasons = vec![ReasonCode::ArtificialTerminalExit];
    let terminal_details = super::episode_exit_details(
        &terminal_episode,
        Some((&terminal_fill, terminal_order, &terminal_signal)),
    )
    .expect("terminal exit details");
    assert_eq!(
        terminal_details.execution_result,
        Some(ReasonCode::ArtificialTerminalExit)
    );
    assert_eq!(
        terminal_details.closing_signal_id,
        Some(terminal_signal.signal_id)
    );
    assert!(terminal_details.strategy_exit_reasons.is_empty());

    let mut legacy_json = serde_json::to_value(&review).expect("review JSON");
    let legacy_model = &mut legacy_json["models"][0];
    legacy_model["costs"]
        .as_object_mut()
        .expect("cost object")
        .remove("price_cost_schema_version");
    legacy_model["costs"]
        .as_object_mut()
        .expect("cost object")
        .remove("embedded_price_cost_attribution_unit");
    legacy_model["episode_summaries"][0]
        .as_object_mut()
        .expect("episode summary object")
        .remove("exit_details");
    let legacy: super::ReviewPayload =
        serde_json::from_value(legacy_json).expect("legacy review remains readable");
    assert_eq!(
        legacy.models[0].costs.embedded_price_cost_attribution_unit,
        PriceCostAttributionUnit::LegacySumKrwPerBaseUnit
    );
}

#[test]
fn passive_last_bar_fixture_requires_strict_penetration_and_frozen_lifecycle() {
    let bundle = passive_fixture();
    let report = verify_run(&bundle);
    assert_eq!(
        report.status,
        ValidationStatus::Pass,
        "{:?}",
        report.findings
    );
    let fill = &bundle.models[0].fills[0];
    assert!(
        matches!(&fill.timing, FillTiming::Interval { end, accounting_at, .. }
        if *end == bundle.plan.spec.range.end() && accounting_at == end)
    );

    let mut touched_only = bundle.clone();
    let source_id = touched_only.models[0].fills[0].source_bar_id.clone();
    let source = touched_only.datasets[0]
        .observations
        .iter_mut()
        .find(|row| row.id == source_id)
        .expect("passive source");
    source.candle.low = price("107.90");
    assert_failed_with(
        &touched_only,
        "passive fill fill-passive eligibility/size/lifecycle mismatch",
    );

    let mut crossing_open = bundle;
    let source_id = crossing_open.models[0].fills[0].source_bar_id.clone();
    let source = crossing_open.datasets[0]
        .observations
        .iter_mut()
        .find(|row| row.id == source_id)
        .expect("passive source");
    source.candle.open = price("107.91");
    assert_failed_with(
        &crossing_open,
        "passive fill fill-passive eligibility/size/lifecycle mismatch",
    );
}

#[test]
fn verifier_rejects_orphan_references_input_corruption_and_double_fee_debit() {
    let mut orphan = fixture();
    orphan.models[0].fills[0].order_id = OrderId::new("order-missing").expect("test ID");
    assert_failed_with(&orphan, "orphan order or episode link");

    let mut input = fixture();
    input.plan.dataset_digests[0].1 = ContentHash::of_bytes(b"corrupt");
    assert_failed_with(&input, "dataset digest/reference mismatch");

    let mut tolerance = fixture();
    tolerance.manifest.numeric_tolerance = "0.00000002".into();
    assert_failed_with(&tolerance, "numeric tolerance differs from the contract");

    let mut double_debit = fixture();
    let final_mark = double_debit.models[0]
        .account_marks
        .last_mut()
        .expect("fixture final mark");
    final_mark.equity = quote("2075.80");
    assert_failed_with(&double_debit, "equity identity / fee debit exactly once");

    let mut episode_corruption = fixture();
    episode_corruption.models[0].episodes[0].realized_price_pnl = signed("80.00000002");
    episode_corruption.models[0].episodes[0].net_realized = signed("77.90000002");
    assert_failed_with(&episode_corruption, "fill/basis/PnL conservation mismatch");

    let mut lifecycle = fixture();
    lifecycle.models[0].order_events[1].status = OrderStatus::Created;
    assert_failed_with(&lifecycle, "illegal or inconsistent lifecycle transition");

    let mut resized_order = fixture();
    resized_order.models[0].order_events[1].requested_qty = qty("11");
    assert_failed_with(
        &resized_order,
        "illegal or inconsistent lifecycle transition",
    );

    let mut retrospective_creation = fixture();
    retrospective_creation.models[0].order_events[0]
        .context
        .accounting_event_time = ts("2024-01-01T02:00:00Z");
    assert_failed_with(
        &retrospective_creation,
        "creation/latency does not follow its parent decision",
    );

    let mut sequence_gap = fixture();
    sequence_gap.models[0].signals[0].context.event_seq = 12;
    assert_failed_with(&sequence_gap, "event sequence has gaps");

    let mut wrong_execution_source = fixture();
    let wrong_source = wrong_execution_source.datasets[0].observations[2]
        .id
        .clone();
    wrong_execution_source.models[0].fills[0].source_bar_id = wrong_source;
    assert_failed_with(
        &wrong_execution_source,
        "timing does not match its execution source interval",
    );

    let mut future_liquidity = fixture();
    let future_source = future_liquidity.datasets[0].observations[5].id.clone();
    future_liquidity.models[0].fills[0].liquidity_source_bar_id = future_source;
    future_liquidity.models[0].fills[0].liquidity_source_close_time = ts("2024-01-01T05:00:00Z");
    assert_failed_with(&future_liquidity, "causal source/order/reference mismatch");

    let mut wrong_decision_reference = fixture();
    wrong_decision_reference.models[0].fills[0].decision_reference = price("101");
    assert_failed_with(
        &wrong_decision_reference,
        "causal source/order/reference mismatch",
    );
}

#[test]
fn frozen_policy_lineage_is_exported_and_trace_corruption_is_rejected() {
    let bundle = policy_fixture();
    let report = verify_run(&bundle);
    assert_eq!(
        report.status,
        ValidationStatus::Pass,
        "{:?}",
        report.findings
    );

    let root = unique_temp_root();
    fs::create_dir(&root).expect("create policy export root");
    let exported = export_run(&bundle, &root, None).expect("export frozen policy run");
    let package = read_export_package(&exported.directory).expect("read frozen policy export");
    assert_eq!(
        package.manifest.policy_revisions,
        bundle.plan.spec.policy_selections
    );

    let mut rejected = policy_fixture();
    rejected.plan.spec.market_rules.min_notional = quote("1000000");
    refresh_bundle_hashes(&mut rejected);
    let admission = rejected.plan.admissions[0].clone();
    rejected.models = vec![
        backcraft_engine::engine::run_model(
            &rejected.plan,
            &rejected.datasets,
            &rejected.manifest.run_id,
            &admission,
            1,
            &|| false,
        )
        .expect("run frozen rules with rejected orders"),
    ];
    refresh_bundle_hashes(&mut rejected);
    assert!(rejected.models[0].signals.iter().any(|signal| matches!(
        signal.outcome,
        SignalOutcome::CapitalBlocked | SignalOutcome::RuleBlocked | SignalOutcome::OrderUnfilled
    )));
    let rejected_report = verify_run(&rejected);
    assert_eq!(
        rejected_report.status,
        ValidationStatus::Pass,
        "{:?}",
        rejected_report.findings
    );

    let mut corrupt = bundle;
    corrupt.models[0].signals[0]
        .policy_trace
        .as_mut()
        .expect("policy trace")
        .state_after
        .push(NamedPolicyValue {
            id: "unfrozen_state".into(),
            value: 1.0,
        });
    assert_failed_with(&corrupt, "invalid rules policy trace");
    fs::remove_dir_all(&root).expect("remove policy export root");
}

#[test]
fn semantic_digest_excludes_occurrence_metadata_but_retains_economic_timing() {
    let bundle = fixture();
    let expected = semantic_digest(&bundle).expect("semantic digest");
    assert_eq!(
        expected,
        super::verify::semantic_digest_from_full_clone(&bundle)
            .expect("full-clone semantic digest")
    );
    let mut occurrence = bundle.clone();
    occurrence.manifest.run_id = RunId::new("run-other").expect("test ID");
    occurrence.manifest.job_id = JobId::new("job-other").expect("test ID");
    occurrence.manifest.attempt_id = AttemptId::new("attempt-other").expect("test ID");
    occurrence.manifest.created_at = ts("2025-01-01T00:00:00Z");
    for signal in &mut occurrence.models[0].signals {
        signal.context.run_id = occurrence.manifest.run_id.clone();
    }
    for order in &mut occurrence.models[0].orders {
        order.context.run_id = occurrence.manifest.run_id.clone();
    }
    for order_event in &mut occurrence.models[0].order_events {
        order_event.context.run_id = occurrence.manifest.run_id.clone();
    }
    for fill in &mut occurrence.models[0].fills {
        fill.context.run_id = occurrence.manifest.run_id.clone();
    }
    for mark in &mut occurrence.models[0].account_marks {
        mark.context.run_id = occurrence.manifest.run_id.clone();
    }
    occurrence.models[0].episodes[0].run_id = occurrence.manifest.run_id.clone();
    assert_eq!(
        semantic_digest(&occurrence).expect("semantic digest"),
        expected
    );

    occurrence.models[0].fills[0].context.accounting_event_time = ts("2024-01-01T02:00:01Z");
    assert_ne!(
        semantic_digest(&occurrence).expect("semantic digest"),
        expected
    );
}

/// Identity of the binary that runs these tests' reproduction packages.
const TEST_BUILD: super::BuildIdentity = super::BuildIdentity {
    git_revision: "reporting-test-revision",
    source_sha256: "3333333333333333333333333333333333333333333333333333333333333333",
    lockfile_sha256: "4444444444444444444444444444444444444444444444444444444444444444",
    toolchain: "reporting-test-toolchain",
};

#[test]
fn reproduction_package_is_derived_from_verified_facts_and_masks_free_form_metadata() {
    let mut bundle = policy_fixture();
    let private = "test-private-metadata-canary";
    bundle.manifest.assumptions.push(private.to_owned());
    bundle.manifest.code_revision = Some(private.to_owned());
    refresh_bundle_hashes(&mut bundle);
    let root = unique_temp_root();
    let export = export_run(&bundle, &root, None).expect("export");
    let package = super::export::reproduction::reproduction_package(&export.directory, &TEST_BUILD)
        .expect("evidence");
    let json = serde_json::to_value(package).expect("serialize evidence");
    assert!(!json.to_string().contains(private));
    assert_eq!(json["evidence"]["free_form_metadata"], "[REDACTED]");
    assert_eq!(
        json["evidence"]["schema"],
        "spot-lab-reproduction-evidence-v2"
    );
    assert_eq!(
        json["evidence"]["replay_inputs"]
            .as_array()
            .expect("dependencies")
            .len(),
        2
    );
    assert_eq!(
        json["evidence"]["models"][0]["policy_revision_identity_sha256"],
        json["evidence"]["policy_revisions"][0]["revision_identity_sha256"],
    );
    assert_eq!(
        json["evidence"]["models"][0]["fills"][0]["fee"],
        serde_json::to_value(bundle.models[0].fills[0].fee).expect("exact fee")
    );
    let order = &json["evidence"]["models"][0]["order_events"][0];
    assert_eq!(
        order["decision_sha256"],
        json["evidence"]["models"][0]["decisions"][0]["decision_sha256"]
    );
    let mut review = OpenOptions::new()
        .append(true)
        .open(export.directory.join("review.json"))
        .expect("open review");
    review.write_all(b"\n").expect("tamper review");
    assert!(
        super::export::reproduction::reproduction_package(&export.directory, &TEST_BUILD).is_err()
    );
    fs::remove_dir_all(root).expect("remove temp export");
}

#[test]
fn export_review_and_reproduction_bytes_are_pinned_for_fixed_inputs() {
    let mut bundle = policy_fixture();
    // Values no build can have, so the identity section is withheld.
    bundle.manifest.code_revision = Some("fixture-revision".to_owned());
    bundle.manifest.toolchain = "fixture-toolchain".to_owned();
    refresh_bundle_hashes(&mut bundle);
    let root = unique_temp_root();
    let export = export_run(&bundle, &root, None).expect("export");
    let artifacts: Vec<_> = export
        .artifacts
        .iter()
        .map(|artifact| (artifact.relative_path.as_str(), artifact.sha256.as_str()))
        .collect();
    // Re-pinned for the engine v3 label the run carries, and the artifact and
    // reproduction digests again for the v5 export manifest; the review is unchanged.
    assert_eq!(
        ContentHash::of_value(&artifacts)
            .expect("artifact digest")
            .as_str(),
        "97ba6111b106a7ac192e3ab7039443d19a7d2352114fb0223189c236bcbb2d25"
    );
    let review_bytes = fs::read(export.directory.join("review.json")).expect("review bytes");
    assert_eq!(
        ContentHash::of_bytes(&review_bytes).as_str(),
        "9b421565acc3c1449e98ad0964a6e51438b838d0dec277c80009df8c8e9c7329"
    );
    assert_eq!(
        ContentHash::of_value(&build_review(&bundle).expect("review"))
            .expect("review digest")
            .as_str(),
        "9b421565acc3c1449e98ad0964a6e51438b838d0dec277c80009df8c8e9c7329"
    );

    let withheld =
        super::export::reproduction::reproduction_package(&export.directory, &TEST_BUILD)
            .expect("evidence");
    let withheld_bytes = serde_json::to_vec(&withheld).expect("serialize evidence");
    assert_eq!(
        ContentHash::of_bytes(&withheld_bytes).as_str(),
        "2fb8f682287497297112c0ae2b23140d46a7ef94d93581745de91b46fc7f516a"
    );
    let withheld = serde_json::to_value(withheld).expect("evidence value");
    assert_eq!(
        withheld["evidence"]["build"],
        serde_json::json!({
            "code_revision": null,
            "engine_version": ENGINE_VERSION,
            "indicator_version": INDICATOR_VERSION,
            "rounding_version": ROUNDING_VERSION,
            "toolchain": null,
        })
    );
    fs::remove_dir_all(&root).expect("remove temp export");

    // A manifest naming the running build publishes exactly those two values.
    let (revision, toolchain) = (TEST_BUILD.git_revision, TEST_BUILD.toolchain);
    bundle.manifest.code_revision = Some(revision.to_owned());
    bundle.manifest.toolchain = toolchain.to_owned();
    refresh_bundle_hashes(&mut bundle);
    let root = unique_temp_root();
    let export = export_run(&bundle, &root, None).expect("export");
    let published = serde_json::to_value(
        super::export::reproduction::reproduction_package(&export.directory, &TEST_BUILD)
            .expect("evidence"),
    )
    .expect("evidence value");
    assert_eq!(published["evidence"]["build"]["code_revision"], revision);
    assert_eq!(published["evidence"]["build"]["toolchain"], toolchain);
    for field in ["engine_version", "indicator_version", "rounding_version"] {
        assert_eq!(
            published["evidence"]["build"][field],
            withheld["evidence"]["build"][field]
        );
    }
    fs::remove_dir_all(root).expect("remove temp export");
}

#[test]
fn review_separates_closed_open_and_emits_only_finite_or_typed_null_metrics() {
    let bundle = fixture();
    let review = build_review(&bundle).expect("review");
    assert_eq!(review.models[0].episodes.closed_count, 1);
    assert_eq!(review.models[0].episodes.open_count, 0);
    let json = serde_json::to_string(&review).expect("review JSON");
    assert!(!json.contains("NaN"));
    assert!(!json.contains("Infinity"));
    assert!(json.contains("NO_LOSING_EPISODES"));
}

#[test]
fn mixed_completed_and_blocked_models_require_empty_blocked_facts_and_null_metrics() {
    let mut bundle = fixture();
    let blocked_id = ModelId::new("model-btc-blocked").expect("model ID");
    let blocked_policy =
        backcraft_engine::engine::test_support::donchian_rules_policy(2, 2, "blocked");
    let blocked_ref = blocked_policy.reference.clone();
    let blocked = ModelLedger {
        model_id: blocked_id.clone(),
        market: bundle.models[0].market.clone(),
        strategy: StrategyBinding::Policy {
            reference: blocked_ref.clone(),
            family: StrategyKind::Other,
        },
        status: ModelStatus::BlockedData,
        status_reason: Some("decision warmup unavailable".into()),
        signals: Vec::new(),
        orders: Vec::new(),
        order_events: Vec::new(),
        fills: Vec::new(),
        episodes: Vec::new(),
        account_marks: Vec::new(),
        last_event_seq: bundle.models[0].last_event_seq,
    };
    bundle.plan.spec.policy_selections.push(blocked_ref.clone());
    bundle.plan.policy_revisions.push(blocked_policy);
    bundle.plan.admissions.push(ModelAdmission {
        model_id: blocked_id,
        market: blocked.market.clone(),
        strategy: StrategyKind::Other,
        policy_ref: Some(blocked_ref),
        status: AdmissionStatus::BlockedData,
        reasons: vec!["decision warmup unavailable".into()],
    });
    bundle.models.push(blocked);
    refresh_bundle_hashes(&mut bundle);

    let report = verify_run(&bundle);
    assert_eq!(
        report.status,
        ValidationStatus::Pass,
        "{:?}",
        report.findings
    );
    let review = build_review(&bundle).expect("review mixed model states");
    let blocked_review = review
        .models
        .iter()
        .find(|model| model.status == ModelStatus::BlockedData)
        .expect("blocked review");
    assert!(blocked_review.equity.initial_equity.is_none());
    assert!(blocked_review.equity.total_return.value.is_none());

    let mut corrupt = bundle;
    let mut leaked_signal = corrupt.models[0].signals[0].clone();
    let blocked = corrupt.models.last_mut().expect("blocked model");
    leaked_signal.context.model_id = blocked.model_id.clone();
    blocked.signals.push(leaked_signal);
    assert_failed_with(
        &corrupt,
        "blocked/skipped ledger must contain only a bounded status reason",
    );
}

#[test]
fn ready_grid_accounts_recorded_no_trade_spans_and_still_rejects_truncation() {
    let complete = fixture().datasets.remove(0);
    let market = complete.manifest.request.markets[0].clone();
    assert_eq!(super::verify::ready_grid_finding(&complete), None);
    let no_trade = |start: &str, end: &str, count: u64| QualityIssue {
        kind: QualityKind::ZeroVolume,
        severity: QualitySeverity::Warning,
        market: market.clone(),
        start: ts(start),
        end: ts(end),
        count,
        raw_object_ids: Vec::new(),
        detail: "Upbit omits no-trade intervals".into(),
    };
    let without = |index: usize, issues: Vec<QualityIssue>| {
        let mut snapshot = complete.clone();
        snapshot.observations.remove(index);
        snapshot.manifest.quality_issues = issues;
        snapshot
    };

    // An interior hour the dataset records as a no-trade span is accounted for.
    let recorded = without(
        2,
        vec![no_trade("2024-01-01T01:00:00Z", "2024-01-01T02:00:00Z", 1)],
    );
    assert_eq!(super::verify::ready_grid_finding(&recorded), None);

    let mismatch = Some(format!(
        "READY dataset {} grid count mismatch",
        complete.manifest.id
    ));
    // Truncation without a record is still corruption.
    assert_eq!(
        super::verify::ready_grid_finding(&without(2, Vec::new())),
        mismatch
    );
    // A span must be interior: a leading hole is an unknown source gap.
    assert_eq!(
        super::verify::ready_grid_finding(&without(
            0,
            vec![no_trade("2023-12-31T23:00:00Z", "2024-01-01T00:00:00Z", 1)],
        )),
        mismatch
    );
    // A row-level zero-volume record cannot account for a different missing row.
    assert_eq!(
        super::verify::ready_grid_finding(&without(
            2,
            vec![no_trade("2024-01-01T02:00:00Z", "2024-01-01T03:00:00Z", 1)],
        )),
        mismatch
    );
    // The recorded count must equal the span it claims.
    assert_eq!(
        super::verify::ready_grid_finding(&without(
            2,
            vec![no_trade("2024-01-01T01:00:00Z", "2024-01-01T02:00:00Z", 2)],
        )),
        mismatch
    );
}

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one export boundary test covers atomicity, qualification, hashes and corruption"
)]
fn export_is_deterministic_bounded_and_rejects_trailing_gzip_bytes() {
    let bundle = multi_market_fixture();
    let root = unique_temp_root();
    fs::create_dir(&root).expect("create test root");
    let legacy_export = root.join(format!("{}-full", bundle.manifest.run_id));
    fs::create_dir(&legacy_export).expect("create immutable legacy export fixture");
    let result = export_run(&bundle, &root, None).expect("export");
    assert!(legacy_export.exists());
    assert_ne!(result.directory, legacy_export);
    let round_trip = read_export_package(&result.directory).expect("read export");
    assert_eq!(round_trip.bundle.semantic_digest, bundle.semantic_digest);
    assert_eq!(result.manifest.artifacts.len(), 2);
    assert_eq!(result.artifacts.len(), 3);
    // Every packaged reference must already be the exact public lookup identity.
    let directory_name = result
        .directory
        .file_name()
        .expect("export name")
        .to_str()
        .expect("UTF-8");
    for reference in &result.manifest.artifacts {
        let catalog_path = format!("exports/{directory_name}/{}", reference.relative_path);
        assert_eq!(
            reference.id,
            ArtifactId::from_seed(&format!(
                "{}:{catalog_path}:{}",
                reference.run_id, reference.sha256
            ))
        );
    }
    let catalog = result
        .clone()
        .into_catalog_artifacts()
        .expect("qualify catalog paths");
    for reference in &result.manifest.artifacts {
        let published = catalog
            .iter()
            .find(|item| item.id == reference.id)
            .expect("same public ID");
        assert_eq!(published.sha256, reference.sha256);
        assert_eq!(published.bytes, reference.bytes);
    }
    let stale_staging = root.join(format!(
        ".{}-full-export-v5.attempt-{}",
        bundle.manifest.run_id, bundle.manifest.attempt_id
    ));
    fs::create_dir(&stale_staging).expect("create stale staging fixture");
    let retried = export_run(&bundle, &root, None).expect("idempotent export readback");
    assert_eq!(retried.directory, result.directory);
    assert_eq!(
        retried.manifest.semantic_digest,
        result.manifest.semantic_digest
    );
    assert_eq!(
        retried
            .artifacts
            .iter()
            .map(|artifact| (&artifact.relative_path, &artifact.sha256))
            .collect::<Vec<_>>(),
        result
            .artifacts
            .iter()
            .map(|artifact| (&artifact.relative_path, &artifact.sha256))
            .collect::<Vec<_>>()
    );
    assert!(stale_staging.exists());

    let mut incompatible = bundle.clone();
    incompatible
        .manifest
        .assumptions
        .push("different immutable export identity".into());
    incompatible.semantic_digest = semantic_digest(&incompatible).expect("semantic digest");
    assert!(matches!(
        export_run(&incompatible, &root, None),
        Err(LabError::Conflict(message)) if message.contains("immutable identity")
    ));
    let asset_result = export_run(
        &bundle,
        &root,
        Some(Asset::new("BTC").expect("asset symbol")),
    )
    .expect("asset export");
    let asset_package = read_export_package(&asset_result.directory).expect("read asset export");
    let full_ids: std::collections::BTreeSet<_> =
        result.artifacts.iter().map(|item| &item.id).collect();
    assert!(
        asset_result
            .artifacts
            .iter()
            .all(|item| !full_ids.contains(&item.id))
    );
    let mut mismatched = result.clone();
    mismatched.artifacts[0].id = asset_result.artifacts[0].id.clone();
    assert!(mismatched.into_catalog_artifacts().is_err());
    let asset_bundle = asset_package.bundle;
    assert_eq!(asset_bundle.models.len(), 1);
    assert_eq!(asset_bundle.datasets.len(), bundle.datasets.len());
    assert_eq!(asset_bundle.plan.config_digest, bundle.plan.config_digest);
    assert_eq!(asset_bundle.plan.input_digest, bundle.plan.input_digest);
    assert_eq!(asset_bundle.plan.spec.markets.len(), 2);
    assert_eq!(
        asset_package.manifest.replay_qualification,
        ReplayQualification::QualifiedAssetSubset
    );
    assert_eq!(asset_package.manifest.included_model_ids.len(), 1);
    assert_eq!(asset_package.manifest.excluded_model_ids.len(), 1);
    assert_eq!(
        asset_package.manifest.source_run_semantic_digest,
        bundle.semantic_digest
    );
    assert_ne!(asset_bundle.semantic_digest, bundle.semantic_digest);
    assert_eq!(verify_run(&asset_bundle).status, ValidationStatus::Fail);
    assert_eq!(
        asset_result.manifest.dataset_ids,
        result.manifest.dataset_ids
    );
    let manifest_path = result.directory.join("manifest.json");
    let mut versioned_manifest: super::ExportManifest =
        serde_json::from_slice(&fs::read(&manifest_path).expect("read manifest"))
            .expect("parse manifest");
    let review_path = result.directory.join("review.json");
    let original_review = fs::read(&review_path).expect("read review");
    let mut legacy_v3_review: serde_json::Value =
        serde_json::from_slice(&original_review).expect("parse review for v3");
    for model in legacy_v3_review["models"]
        .as_array_mut()
        .expect("v3 review models")
    {
        for episode in model["episode_summaries"]
            .as_array_mut()
            .expect("v3 episode summaries")
        {
            if let Some(details) = episode
                .get_mut("exit_details")
                .and_then(serde_json::Value::as_object_mut)
            {
                details.remove("strategy_exit_rule_id");
            }
        }
    }
    let legacy_v3_review = serde_json::to_vec(&legacy_v3_review).expect("encode v3 review");
    fs::write(&review_path, &legacy_v3_review).expect("write v3 review");
    let mut legacy_v3 = versioned_manifest.clone();
    legacy_v3.schema_version = "spot-lab-export-v3".into();
    let legacy_v3_review_ref = legacy_v3
        .artifacts
        .iter_mut()
        .find(|artifact| artifact.relative_path == "review.json")
        .expect("v3 review artifact");
    legacy_v3_review_ref.bytes = u64::try_from(legacy_v3_review.len()).expect("v3 review length");
    legacy_v3_review_ref.sha256 = ContentHash::of_bytes(&legacy_v3_review);
    for reference in &mut legacy_v3.artifacts {
        reference.id = ArtifactId::for_file(
            &reference.run_id,
            &reference.relative_path,
            &reference.sha256,
        );
    }
    fs::write(
        &manifest_path,
        serde_json::to_vec(&legacy_v3).expect("v3 JSON"),
    )
    .expect("v3 fixture");
    read_export_package(&result.directory).expect("immutable v3 remains readable");
    let mut legacy_review: serde_json::Value =
        serde_json::from_slice(&original_review).expect("parse review");
    for model in legacy_review["models"]
        .as_array_mut()
        .expect("review models")
    {
        let costs = model["costs"].as_object_mut().expect("review costs");
        costs.remove("price_cost_schema_version");
        costs.remove("embedded_price_cost_attribution_unit");
        for episode in model["episode_summaries"]
            .as_array_mut()
            .expect("episode summaries")
        {
            episode
                .as_object_mut()
                .expect("episode summary")
                .remove("exit_details");
        }
    }
    let legacy_review = serde_json::to_vec(&legacy_review).expect("encode legacy review");
    fs::write(&review_path, &legacy_review).expect("write legacy review");
    let legacy_review_ref = versioned_manifest
        .artifacts
        .iter_mut()
        .find(|artifact| artifact.relative_path == "review.json")
        .expect("review artifact");
    legacy_review_ref.bytes = u64::try_from(legacy_review.len()).expect("legacy review length");
    legacy_review_ref.sha256 = ContentHash::of_bytes(&legacy_review);
    versioned_manifest.schema_version = "spot-lab-export-v2".into();
    let mut manifest_json =
        serde_json::to_value(&versioned_manifest).expect("serialize legacy manifest");
    let manifest_object = manifest_json.as_object_mut().expect("manifest object");
    manifest_object.remove("raw_fill_price_cost_unit");
    manifest_object.remove("review_price_cost_unit");
    fs::write(
        &manifest_path,
        serde_json::to_vec(&manifest_json).expect("encode legacy manifest"),
    )
    .expect("write legacy manifest");
    read_export_package(&result.directory).expect("read immutable legacy export version");
    fs::write(&review_path, &original_review).expect("restore current review");
    let current_review_ref = versioned_manifest
        .artifacts
        .iter_mut()
        .find(|artifact| artifact.relative_path == "review.json")
        .expect("review artifact");
    current_review_ref.bytes = u64::try_from(original_review.len()).expect("review length");
    current_review_ref.sha256 = ContentHash::of_bytes(&original_review);
    versioned_manifest.schema_version = "backcraft-export-v6".into();
    fs::write(
        &manifest_path,
        serde_json::to_vec(&versioned_manifest).expect("serialize current manifest"),
    )
    .expect("restore current manifest");
    let mut tampered_review: serde_json::Value =
        serde_json::from_slice(&original_review).expect("parse review");
    tampered_review["models"][0]["costs"]["embedded_price_cost_attribution"] =
        serde_json::json!("999");
    let tampered_review = serde_json::to_vec(&tampered_review).expect("encode tampered review");
    fs::write(&review_path, &tampered_review).expect("write tampered review");
    let mut review_manifest: super::ExportManifest =
        serde_json::from_slice(&fs::read(&manifest_path).expect("read manifest"))
            .expect("parse manifest");
    let review_ref = review_manifest
        .artifacts
        .iter_mut()
        .find(|artifact| artifact.relative_path == "review.json")
        .expect("review artifact");
    review_ref.bytes = u64::try_from(tampered_review.len()).expect("tampered review length");
    review_ref.sha256 = ContentHash::of_bytes(&tampered_review);
    review_ref.id = ArtifactId::for_file(
        &review_ref.run_id,
        &format!("exports/{directory_name}/{}", review_ref.relative_path),
        &review_ref.sha256,
    );
    fs::write(
        &manifest_path,
        serde_json::to_vec(&review_manifest).expect("encode tampered manifest"),
    )
    .expect("write tampered manifest");
    assert!(matches!(
        read_export_package(&result.directory),
        Err(LabError::InputHashMismatch(message)) if message.contains("review differs")
    ));
    fs::write(&review_path, &original_review).expect("restore review");
    let review_ref = review_manifest
        .artifacts
        .iter_mut()
        .find(|artifact| artifact.relative_path == "review.json")
        .expect("review artifact");
    review_ref.bytes = u64::try_from(original_review.len()).expect("review length");
    review_ref.sha256 = ContentHash::of_bytes(&original_review);
    review_ref.id = ArtifactId::for_file(
        &review_ref.run_id,
        &format!("exports/{directory_name}/{}", review_ref.relative_path),
        &review_ref.sha256,
    );
    fs::write(
        &manifest_path,
        serde_json::to_vec(&review_manifest).expect("restore manifest"),
    )
    .expect("write restored manifest");
    let gzip_path = result.directory.join("ledger.json.gz");
    let mut header = [0_u8; 10];
    fs::File::open(&gzip_path)
        .expect("open gzip")
        .read_exact(&mut header)
        .expect("read gzip header");
    assert_eq!(&header[4..8], &[0, 0, 0, 0]);
    assert_eq!(header[9], 255);
    OpenOptions::new()
        .append(true)
        .open(&gzip_path)
        .expect("open gzip append")
        .write_all(b"trailing")
        .expect("append trailing bytes");
    let compressed = fs::read(&gzip_path).expect("read corrupted gzip");
    let mut manifest: super::ExportManifest =
        serde_json::from_slice(&fs::read(&manifest_path).expect("read manifest"))
            .expect("parse manifest");
    let ledger_ref = manifest
        .artifacts
        .iter_mut()
        .find(|artifact| artifact.relative_path == "ledger.json.gz")
        .expect("ledger artifact");
    ledger_ref.bytes = u64::try_from(compressed.len()).expect("test length");
    ledger_ref.sha256 = ContentHash::of_bytes(&compressed);
    ledger_ref.id = ArtifactId::for_file(
        &ledger_ref.run_id,
        &format!("exports/{directory_name}/{}", ledger_ref.relative_path),
        &ledger_ref.sha256,
    );
    fs::write(
        manifest_path,
        serde_json::to_vec(&manifest).expect("serialize manifest"),
    )
    .expect("rewrite manifest");
    let error = read_export_package(&result.directory).expect_err("trailing gzip must fail");
    assert!(matches!(error, LabError::DataCorrupt(message) if message.contains("trailing")));
    assert!(matches!(
        export_run(&bundle, &root, None),
        Err(LabError::DataCorrupt(message)) if message.contains("trailing")
    ));

    let staging_only_root = unique_temp_root();
    fs::create_dir(&staging_only_root).expect("create staging-only root");
    let staging_only = staging_only_root.join(format!(
        ".{}-full-export-v5.attempt-{}",
        bundle.manifest.run_id, bundle.manifest.attempt_id
    ));
    fs::create_dir(&staging_only).expect("create staging-only fixture");
    assert!(matches!(
        export_run(&bundle, &staging_only_root, None),
        Err(LabError::Conflict(message)) if message.contains("already exists")
    ));
    assert!(staging_only.exists());
    fs::remove_dir_all(&staging_only_root).expect("remove staging-only root");
    fs::remove_dir_all(&root).expect("remove test root");
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one KST accounting fixture covers the midnight cut, late receipts and reconciliation"
)]
fn kst_daily_debrief_reconciles_observed_balance_and_uses_trade_time_for_late_fills() {
    use super::metrics::{
        AlexandriaStorageStage, DebriefDataCompleteness, DebriefFillTimestamp,
        KST_DAILY_DEBRIEF_SCHEMA_VERSION, KstDailyDebriefReport, KstDailyDebriefRequest,
        alexandria_daily_debrief_key, kst_day_utc_bounds,
    };

    let (start, end) = kst_day_utc_bounds("2026-11-10").expect("valid KST date");
    assert_eq!(start, ts("2026-11-09T15:00:00Z"));
    assert_eq!(end, ts("2026-11-10T15:00:00Z"));
    assert_eq!(
        alexandria_daily_debrief_key("account-7", "2026-11-10").expect("stable key"),
        "backcraft/daily-debrief/account-7/2026-11-10"
    );
    assert!(alexandria_daily_debrief_key("account/7", "2026-11-10").is_err());
    assert!(alexandria_daily_debrief_key(" account-7", "2026-11-10").is_err());

    let fills = [
        DebriefFillTimestamp {
            trade_time_utc: ts("2026-11-10T14:59:59Z"),
            received_at_utc: end,
        },
        DebriefFillTimestamp {
            trade_time_utc: end,
            received_at_utc: ts("2026-11-10T15:00:01Z"),
        },
    ];
    let request = KstDailyDebriefRequest {
        schema_version: KST_DAILY_DEBRIEF_SCHEMA_VERSION.into(),
        account_id: "account-7".into(),
        kst_date: "2026-11-10".into(),
        opening_equity_krw: Some(quote("1000")),
        observed_closing_equity_krw: Some(quote("1020")),
        intraday_gross_pnl_krw: Some(signed("25")),
        intraday_fees_krw: Some(quote("5")),
        prior_cumulative_pnl_krw: Some(signed("50")),
        fills: fills.to_vec(),
        observed_cutoff_utc: Some(end),
        query_error: None,
        alexandria_storage_stage: AlexandriaStorageStage::NotStored,
    };
    let report = KstDailyDebriefReport::build(&request).expect("reconciled KST report");
    assert_eq!(
        report.intraday_net_pnl_krw.expect("intraday net").get(),
        dec("20")
    );
    assert_eq!(
        report
            .expected_closing_equity_krw
            .expect("expected close")
            .get(),
        dec("1020")
    );
    assert_eq!(
        report
            .observed_closing_equity_krw
            .expect("observed close")
            .get(),
        dec("1020")
    );
    assert_eq!(
        report
            .balance_reconciliation_delta_krw
            .expect("delta")
            .get(),
        Decimal::ZERO
    );
    assert_eq!(report.balance_reconciled, Some(true));
    assert_eq!(
        report
            .prior_cumulative_pnl_krw
            .expect("prior cumulative")
            .get(),
        dec("50")
    );
    assert_eq!(
        report.cumulative_net_pnl_krw.expect("cumulative").get(),
        dec("70")
    );
    assert_eq!(report.executed_fill_count, 1);
    assert_eq!(report.late_received_fill_count, 1);
    assert_eq!(
        report.completeness,
        DebriefDataCompleteness::CompleteWithTrades
    );
    assert_eq!(report.storage_stage, AlexandriaStorageStage::NotStored);

    let mut mismatched_request = request.clone();
    mismatched_request.observed_closing_equity_krw = Some(quote("1019"));
    let mismatched = KstDailyDebriefReport::build(&mismatched_request)
        .expect("report retains reconciliation residual");
    assert_eq!(mismatched.balance_reconciled, Some(false));
    assert_eq!(
        mismatched
            .balance_reconciliation_delta_krw
            .expect("delta")
            .get(),
        dec("-1")
    );

    let unknown = KstDailyDebriefReport::build(&KstDailyDebriefRequest {
        schema_version: KST_DAILY_DEBRIEF_SCHEMA_VERSION.into(),
        account_id: "account-7".into(),
        kst_date: "2026-11-10".into(),
        opening_equity_krw: None,
        observed_closing_equity_krw: None,
        intraday_gross_pnl_krw: None,
        intraday_fees_krw: None,
        prior_cumulative_pnl_krw: None,
        fills: Vec::new(),
        observed_cutoff_utc: None,
        query_error: None,
        alexandria_storage_stage: AlexandriaStorageStage::NotStored,
    })
    .expect("unknown cutoff remains explicit");
    let DebriefDataCompleteness::NotCaptured { reason } = unknown.completeness else {
        panic!("missing KST evidence must stay explicit");
    };
    assert!(reason.contains("opening_equity_krw"));
    assert!(reason.contains("observed_cutoff_utc"));
}

fn assert_failed_with(bundle: &RunBundle, expected: &str) {
    let report = verify_run(bundle);
    assert_eq!(report.status, ValidationStatus::Fail);
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.contains(expected)),
        "{:?}",
        report.findings
    );
}

#[allow(
    clippy::too_many_lines,
    reason = "one engine-free passive fixture keeps timing, cash and lifecycle facts explicit"
)]
fn passive_fixture() -> RunBundle {
    let mut bundle = fixture();
    bundle.plan.spec.latency_ms = 0;
    bundle.plan.spec.execution = ExecutionPolicy::PassiveBuy {
        offset_bps: bps("100"),
        penetration_ticks: 1,
        fill_fraction: PassiveFraction::Half,
        ttl_execution_bars: 1,
        participation_cap: weight("1"),
    };
    bundle.plan.spec.costs.maker_fee_bps = bps("10");
    let run_id = bundle.manifest.run_id.clone();
    let model_id = bundle.models[0].model_id.clone();
    let market = bundle.models[0].market.clone();
    let decision_bar = bundle.datasets[0].observations[4].id.clone();
    let execution_bar = bundle.datasets[0].observations[5].id.clone();
    let signal_id = SignalId::new("signal-passive").expect("signal ID");
    let order_id = OrderId::new("order-passive").expect("order ID");
    let fill_id = FillId::new("fill-passive").expect("fill ID");
    let episode_id = EpisodeId::new("episode-passive").expect("episode ID");
    let context = |event_seq: u64, at: &str| -> EventContext {
        EventContext {
            run_id: run_id.clone(),
            model_id: model_id.clone(),
            market: market.clone(),
            event_seq,
            accounting_event_time: ts(at),
        }
    };
    let policy_ref = bundle.plan.policy_revisions[0].reference.clone();
    let signal = SignalRecord {
        decision_trace: None,
        actual_weight_at_decision: None,
        context: context(6, "2024-01-01T04:00:00Z"),
        signal_id: signal_id.clone(),
        strategy: StrategyKind::Other,
        strategy_version: "bh-v1".into(),
        policy_ref: Some(policy_ref.clone()),
        policy_trace: Some(PolicyTrace {
            condition_trace: None,
            source_provenance: None,
            matched_rule_id: Some("always_long".into()),
            state_before: Vec::new(),
            state_after: Vec::new(),
        }),
        source_bar_ids: vec![decision_bar.clone()],
        signal_time: ts("2024-01-01T04:00:00Z"),
        decision_available_at: ts("2024-01-01T04:00:00Z"),
        valid_until: ts("2024-01-01T05:00:00Z"),
        state_before: PositionState::Cash,
        state_after: PositionState::Long,
        raw_target_weight: weight("0.5"),
        constrained_target_weight: weight("0.5"),
        intended_side: Some(Side::Buy),
        reasons: vec![ReasonCode::BandEntry],
        indicators: IndicatorSnapshot {
            version: INDICATOR_VERSION.into(),
            ema: None,
            bar_sigma: None,
            annual_vol: None,
            rsi: None,
            entry_high: None,
            exit_low: None,
            completed_bars_seen: 4,
            policy_values: vec![NamedPolicyValue {
                id: "close".into(),
                value: 100.0,
            }],
        },
        outcome: SignalOutcome::Executed,
    };
    let created = OrderRecord {
        context: context(7, "2024-01-01T04:00:00Z"),
        order_id: order_id.clone(),
        parent_signal_id: signal_id,
        episode_id: Some(episode_id.clone()),
        side: Side::Buy,
        order_type: SimulatedOrderType::PassiveBuyLimit,
        requested_price: Some(price("107.91")),
        requested_qty: qty("10"),
        created_at: ts("2024-01-01T04:00:00Z"),
        effective_at: ts("2024-01-01T04:00:00Z"),
        expires_at: ts("2024-01-01T05:00:00Z"),
        rule_snapshot_id: bundle.plan.spec.market_rules.id.clone(),
        policy_version: "passive-buy-v1".into(),
        reserved_cash: quote("1080.17910"),
        cumulative_filled_qty: qty("0"),
        status: OrderStatus::Created,
        reason: ReasonCode::BandEntry,
        order_origin: "SIMULATED".into(),
    };
    let mut partial = created.clone();
    partial.context = context(8, "2024-01-01T05:00:00Z");
    partial.cumulative_filled_qty = qty("5");
    partial.status = OrderStatus::PartiallyFilled;
    partial.reason = ReasonCode::PassivePartial;
    let mut cancelled = partial.clone();
    cancelled.context = context(11, "2024-01-01T05:00:00Z");
    cancelled.status = OrderStatus::Cancelled;
    cancelled.reason = ReasonCode::PassiveRemainderCancelled;
    let fill = FillRecord {
        context: context(9, "2024-01-01T05:00:00Z"),
        fill_id: fill_id.clone(),
        order_id: order_id.clone(),
        episode_id: episode_id.clone(),
        side: Side::Buy,
        price: price("107.91"),
        qty: qty("5"),
        notional: quote("539.55"),
        fee: quote("0.53955"),
        fee_bps: bps("10"),
        fee_currency: "KRW".into(),
        timing: FillTiming::Interval {
            start: ts("2024-01-01T04:00:00Z"),
            end: ts("2024-01-01T05:00:00Z"),
            accounting_at: ts("2024-01-01T05:00:00Z"),
        },
        source_bar_id: execution_bar.clone(),
        liquidity_source_bar_id: decision_bar.clone(),
        liquidity_source_close_time: ts("2024-01-01T04:00:00Z"),
        decision_reference: price("109"),
        bar_open_proxy: price("109"),
        arrival_mid: None,
        arrival_mid_null_reason: "DATA_NOT_CAPTURED".into(),
        adverse_slippage_bps: signed("-100"),
        price_cost_attribution: signed("-5.45"),
        liquidity_role_assumption: "MAKER_SCENARIO".into(),
        execution_origin: "SIMULATED_ONLY".into(),
        fill_observed: false,
        model_version: "passive-fill-v1".into(),
        artificial_terminal_exit: false,
        cost_provenance: None,
        accounting_mark_seq: 10,
    };
    let state = |cash, free, reserved, quantity, basis, fees| AccountState {
        cash_total: quote(cash),
        cash_free: quote(free),
        cash_reserved: quote(reserved),
        qty: qty(quantity),
        price_basis: quote(basis),
        gross_realized: signed("0"),
        cumulative_fees: quote(fees),
    };
    let source_ids: Vec<_> = bundle.datasets[0]
        .observations
        .iter()
        .skip(1)
        .map(|row| row.id.clone())
        .collect();
    let marks = vec![
        passive_mark(
            &context,
            1,
            "2024-01-01T00:00:00Z",
            MarkKind::Initial,
            state("2000", "2000", "0", "0", "0", "0"),
            "100",
            &source_ids[0],
            "0",
            "0",
            "2000",
            "0",
            "0",
        ),
        passive_mark(
            &context,
            2,
            "2024-01-01T01:00:00Z",
            MarkKind::ExecutionClose,
            state("2000", "2000", "0", "0", "0", "0"),
            "100",
            &source_ids[0],
            "0",
            "0",
            "2000",
            "0",
            "0",
        ),
        passive_mark(
            &context,
            3,
            "2024-01-01T02:00:00Z",
            MarkKind::ExecutionClose,
            state("2000", "2000", "0", "0", "0", "0"),
            "101",
            &source_ids[1],
            "0",
            "0",
            "2000",
            "0",
            "0",
        ),
        passive_mark(
            &context,
            4,
            "2024-01-01T03:00:00Z",
            MarkKind::ExecutionClose,
            state("2000", "2000", "0", "0", "0", "0"),
            "110",
            &source_ids[2],
            "0",
            "0",
            "2000",
            "0",
            "0",
        ),
        passive_mark(
            &context,
            5,
            "2024-01-01T04:00:00Z",
            MarkKind::ExecutionClose,
            state("2000", "2000", "0", "0", "0", "0"),
            "109",
            &source_ids[3],
            "0",
            "0",
            "2000",
            "0",
            "0",
        ),
        passive_mark(
            &context,
            10,
            "2024-01-01T05:00:00Z",
            MarkKind::AfterFill,
            state(
                "1459.91045",
                "919.82090",
                "540.08955",
                "5",
                "539.55",
                "0.53955",
            ),
            "109",
            &execution_bar,
            "545",
            "5.45",
            "2004.91045",
            "0.5",
            "0",
        ),
        passive_mark(
            &context,
            12,
            "2024-01-01T05:00:00Z",
            MarkKind::ExecutionClose,
            state("1459.91045", "1459.91045", "0", "5", "539.55", "0.53955"),
            "109",
            &execution_bar,
            "545",
            "5.45",
            "2004.91045",
            "0.5",
            "0",
        ),
    ];
    let episode = EpisodeRecord {
        episode_id,
        run_id,
        model_id: model_id.clone(),
        market: market.clone(),
        status: EpisodeStatus::Open,
        opened_at: ts("2024-01-01T05:00:00Z"),
        closed_at: None,
        fill_ids: vec![fill_id],
        order_ids: vec![order_id],
        buy_vwap: price("107.91"),
        sell_vwap: None,
        max_qty: qty("5"),
        time_weighted_avg_qty: qty("5"),
        holding_seconds: 0,
        realized_price_pnl: signed("0"),
        fees: quote("0.53955"),
        net_realized: signed("-0.53955"),
        residual_basis: quote("539.55"),
        residual_qty: qty("5"),
        marked_unrealized: signed("5.45"),
        exit_reason: None,
        start_equity: quote("2000"),
        mae_amount: signed("-0.53955"),
        mfe_amount: signed("4.91045"),
        mae_pct_of_start_equity: signed("-0.000269775"),
        mfe_pct_of_start_equity: signed("0.002455225"),
        time_to_mae_seconds: 0,
        time_to_mfe_seconds: 0,
        sampling_definition: "after-fill and execution-close net PnL path".into(),
        exit_peak_giveback: quote("0"),
    };
    bundle.models[0] = ModelLedger {
        model_id,
        market,
        strategy: StrategyBinding::Policy {
            reference: policy_ref,
            family: StrategyKind::Other,
        },
        status: ModelStatus::Completed,
        status_reason: None,
        signals: vec![signal],
        orders: vec![cancelled.clone()],
        order_events: vec![created, partial, cancelled],
        fills: vec![fill],
        episodes: vec![episode],
        account_marks: marks,
        last_event_seq: 12,
    };
    bundle.plan.estimated_events = 12;
    refresh_bundle_hashes(&mut bundle);
    bundle
}

#[allow(
    clippy::too_many_arguments,
    reason = "passive fixture mark fields remain explicit for independent arithmetic review"
)]
fn passive_mark(
    context: &impl Fn(u64, &str) -> EventContext,
    event_seq: u64,
    at: &str,
    kind: MarkKind,
    state: AccountState,
    mark_price: &str,
    source_bar_id: &ObservationId,
    position_value: &str,
    gross_unrealized: &str,
    equity: &str,
    target_weight: &str,
    drawdown: &str,
) -> AccountMark {
    AccountMark {
        context: context(event_seq, at),
        kind,
        state,
        mark_price: price(mark_price),
        source_bar_id: source_bar_id.clone(),
        position_value: quote(position_value),
        gross_unrealized: signed(gross_unrealized),
        equity: quote(equity),
        target_weight: weight(target_weight),
        actual_weight: if position_value == "0" {
            weight("0")
        } else {
            weight_ratio(position_value, equity)
        },
        peak_equity: quote(if dec(equity) > dec("2000") {
            equity
        } else {
            "2000"
        }),
        drawdown: weight(drawdown),
    }
}

fn unique_temp_root() -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "backcraft-reporting-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}
