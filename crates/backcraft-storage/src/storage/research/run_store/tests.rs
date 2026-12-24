use super::super::ledger_seal::tests::{
    ScaledRunConfig, TamperedChunkGuard, TempRoot, encode_result_page, seed_scaled_multi_model_run,
};
use super::*;
use backcraft_contracts::{QueryCursor, UtcRange};

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "regression test verifies all six ledger sections across models, offsets, ranges, and hidden-line corruption"
)]
fn compacted_pages_match_detail_across_models_ranges_and_reject_hidden_corruption() {
    let root = TempRoot::new("run-store-pages");
    let mut store = Store::open(&root.0).expect("open store");
    let seeded = seed_scaled_multi_model_run(
        &mut store,
        &ScaledRunConfig {
            run_id: "run-compacted-pages",
            completed_models: 2,
            signals_per_model: 240,
            roundtrips_per_model: 120,
            marks_per_model: 260,
            include_blocked_model: true,
        },
    );
    let range = UtcRange::new(
        UtcTimestamp::parse_rfc3339("2024-01-01T00:30:00Z").expect("range start"),
        UtcTimestamp::parse_rfc3339("2024-01-01T02:15:00Z").expect("range end"),
    )
    .expect("valid range");

    let mut queries = Vec::new();
    for model in &seeded.completed_models {
        for section in [
            LedgerSection::Signals,
            LedgerSection::Orders,
            LedgerSection::OrderEvents,
            LedgerSection::Fills,
            LedgerSection::Episodes,
            LedgerSection::Equity,
        ] {
            for offset in [0_u64, 100, 200] {
                queries.push(ResultQuery {
                    run_id: seeded.run_id.clone(),
                    model_id: Some(model.clone()),
                    section,
                    range: None,
                    limit: 100,
                    cursor: (offset > 0).then(|| QueryCursor {
                        model_id: model.clone(),
                        offset,
                    }),
                });
            }
            queries.push(ResultQuery {
                run_id: seeded.run_id.clone(),
                model_id: Some(model.clone()),
                section,
                range: Some(range),
                limit: 50,
                cursor: None,
            });
        }
    }

    let detail_pages: Vec<Vec<u8>> = queries
        .iter()
        .map(|q| encode_result_page(&store.query_result(q).expect("detail page query")))
        .collect();

    store
        .seal_and_compact_run_ledger(&seeded.run_id)
        .expect("seal and compact run");

    for (q, expected) in queries.iter().zip(detail_pages.iter()) {
        let actual = encode_result_page(&store.query_result(q).expect("compacted page query"));
        assert_eq!(&actual, expected, "mismatch on compacted query {q:?}");
    }

    let canonical_page_index = queries
        .iter()
        .position(|query| {
            query.model_id.as_ref() == Some(&seeded.completed_models[0])
                && query.section == LedgerSection::Signals
                && query.range.is_none()
                && query.cursor.is_none()
        })
        .expect("first model signal page");
    let canonical_page_query = &queries[canonical_page_index];
    let expected_canonical_page = &detail_pages[canonical_page_index];

    // An opaque out-of-page record passes envelope parsing until its own page is selected.
    let opaque_out_of_page_guard =
        TamperedChunkGuard::rewrite_lines(&store, &seeded.run_id, 0, |lines| {
            let tail_sig = lines
                .iter_mut()
                .find(|line| line.contains("sig-00-0239"))
                .expect("out-of-page signal line");
            let mut envelope: serde_json::Value =
                serde_json::from_str(tail_sig).expect("signal envelope JSON");
            envelope["r"] = serde_json::json!("opaque record");
            *tail_sig = serde_json::to_string(&envelope).expect("encode opaque envelope");
        });
    let opaque_page = store
        .query_result(canonical_page_query)
        .expect("page excludes opaque out-of-page record");
    assert_eq!(&encode_result_page(&opaque_page), expected_canonical_page);
    assert!(matches!(
        store.query_result(&ResultQuery {
            run_id: seeded.run_id.clone(),
            model_id: Some(seeded.completed_models[0].clone()),
            section: LedgerSection::Signals,
            range: None,
            limit: 1,
            cursor: Some(QueryCursor {
                model_id: seeded.completed_models[0].clone(),
                offset: 239,
            }),
        }),
        Err(LabError::Internal(_))
    ));
    opaque_out_of_page_guard.restore(&store, &seeded.run_id);

    // Reordered selected lines remain sorted by event sequence in the public page.
    let reordered_guard = TamperedChunkGuard::rewrite_lines(&store, &seeded.run_id, 0, |lines| {
        let selected_positions = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| {
                line.contains("\"kind\":\"SIGNAL\"") && line.contains("\"model\":\"model-00\"")
            })
            .take(2)
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        assert_eq!(selected_positions.len(), 2, "two selected signals in chunk");
        let first_sequence =
            serde_json::from_str::<serde_json::Value>(&lines[selected_positions[0]])
                .expect("first signal envelope")
                .get("seq")
                .and_then(serde_json::Value::as_u64)
                .expect("first signal sequence");
        let second_sequence =
            serde_json::from_str::<serde_json::Value>(&lines[selected_positions[1]])
                .expect("second signal envelope")
                .get("seq")
                .and_then(serde_json::Value::as_u64)
                .expect("second signal sequence");
        assert!(
            first_sequence < second_sequence,
            "fixture starts in canonical order"
        );
        lines.swap(selected_positions[0], selected_positions[1]);
    });
    assert_eq!(
        &encode_result_page(
            &store
                .query_result(canonical_page_query)
                .expect("reordered compacted page")
        ),
        expected_canonical_page
    );
    reordered_guard.restore(&store, &seeded.run_id);

    // A negative hidden-line sequence invalidates the envelope while retaining its record.
    let other_model_guard = TamperedChunkGuard::rewrite_lines(&store, &seeded.run_id, 0, |lines| {
        let other_line = lines
            .iter_mut()
            .find(|line| line.contains("\"model\":\"model-01\""))
            .expect("model-01 line");
        let mut envelope: serde_json::Value =
            serde_json::from_str(other_line).expect("hidden line envelope JSON");
        envelope["seq"] = serde_json::json!(-1);
        *other_line = serde_json::to_string(&envelope).expect("encode bad envelope");
    });
    assert!(matches!(
        store.query_result(&ResultQuery {
            run_id: seeded.run_id.clone(),
            model_id: Some(seeded.completed_models[0].clone()),
            section: LedgerSection::Signals,
            range: None,
            limit: 5,
            cursor: None,
        }),
        Err(LabError::DataCorrupt(_))
    ));
    other_model_guard.restore(&store, &seeded.run_id);
}

#[test]
fn sealed_cursor_past_end_is_empty_like_detail() {
    let root = TempRoot::new("run-store-cursor-past-end");
    let mut store = Store::open(&root.0).expect("open store");
    let seeded = seed_scaled_multi_model_run(
        &mut store,
        &ScaledRunConfig {
            run_id: "run-cursor-past-end",
            completed_models: 1,
            signals_per_model: 2,
            roundtrips_per_model: 1,
            marks_per_model: 2,
            include_blocked_model: false,
        },
    );
    let model_id = seeded.completed_models[0].clone();
    let run_id = seeded.run_id.clone();
    let detail_head = store
        .query_result(&ResultQuery {
            run_id: run_id.clone(),
            model_id: Some(model_id.clone()),
            section: LedgerSection::Signals,
            range: None,
            limit: 1,
            cursor: None,
        })
        .expect("detail first page");
    let ResultPage::Signals(head_page) = &detail_head else {
        panic!("expected signals page");
    };
    let offset = head_page
        .total_count
        .checked_add(1)
        .expect("representable past-end offset");
    let query = ResultQuery {
        run_id,
        model_id: Some(model_id.clone()),
        section: LedgerSection::Signals,
        range: None,
        limit: 1,
        cursor: Some(QueryCursor { model_id, offset }),
    };
    let detail_past_end = store
        .query_result(&query)
        .expect("detail past-end cursor returns empty page");
    let ResultPage::Signals(page) = &detail_past_end else {
        panic!("expected signals page");
    };
    assert!(page.items.is_empty());
    assert_eq!(page.returned_count, 0);
    assert_eq!(page.total_count, head_page.total_count);
    assert!(page.next_cursor.is_none());
    assert!(page.truncated_reason.is_none());
    let expected_page = encode_result_page(&detail_past_end);

    store
        .seal_and_compact_run_ledger(&seeded.run_id)
        .expect("seal and compact run");
    let compacted_past_end = store
        .query_result(&query)
        .expect("sealed past-end cursor matches detail");
    assert_eq!(encode_result_page(&compacted_past_end), expected_page);
}
