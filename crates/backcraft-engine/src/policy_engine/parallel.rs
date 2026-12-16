//! Bounded, order-preserving parallel map with deterministic failure reporting.

use backcraft_contracts::LabError;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};

const MAX_PARALLEL_WORKERS: usize = 8;

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(msg) = payload.downcast_ref::<&str>() {
        (*msg).to_owned()
    } else if let Some(msg) = payload.downcast_ref::<String>() {
        msg.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

/// Evaluate `items` in parallel across a bounded scoped worker pool (<= 8 workers),
/// returning outputs in exact input order and deterministically reporting the
/// lowest-index failure when multiple items fail concurrently.
///
/// # Errors
/// Propagates cancellation, worker panics as [`LabError::Internal`], or the
/// lowest-index item failure.
pub fn ordered_parallel_try_map<T, R, F>(
    items: &[T],
    cancelled: &(dyn Fn() -> bool + Sync),
    f: F,
) -> Result<Vec<R>, LabError>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> Result<R, LabError> + Sync,
{
    let len = items.len();
    if len == 0 {
        return Ok(Vec::new());
    }
    let available = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let workers = available.min(MAX_PARALLEL_WORKERS).min(len).max(1);

    let run_one = |index: usize| -> Result<R, LabError> {
        if cancelled() {
            return Err(LabError::Cancelled(
                "parallel execution cancelled at deterministic checkpoint".into(),
            ));
        }
        match catch_unwind(AssertUnwindSafe(|| f(&items[index]))) {
            Ok(result) => result,
            Err(panic) => Err(LabError::Internal(format!(
                "parallel worker panicked at index {index}: {}",
                panic_message(&*panic)
            ))),
        }
    };

    if workers == 1 {
        let mut output = Vec::with_capacity(len);
        for index in 0..len {
            output.push(run_one(index)?);
        }
        return Ok(output);
    }

    let next_index = AtomicUsize::new(0);
    let min_failed = AtomicUsize::new(usize::MAX);
    let mut slots: Vec<Option<Result<R, LabError>>> = (0..len).map(|_| None).collect();

    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut local: Vec<(usize, Result<R, LabError>)> = Vec::new();
                    loop {
                        let index = next_index.fetch_add(1, Ordering::Relaxed);
                        if index >= len || index > min_failed.load(Ordering::Acquire) {
                            break;
                        }
                        let result = run_one(index);
                        if result.is_err() {
                            min_failed.fetch_min(index, Ordering::AcqRel);
                        }
                        local.push((index, result));
                    }
                    local
                })
            })
            .collect();
        for handle in handles {
            if let Ok(local) = handle.join() {
                for (index, result) in local {
                    slots[index] = Some(result);
                }
            }
        }
    });

    let mut output = Vec::with_capacity(len);
    for (index, slot) in slots.into_iter().enumerate() {
        match slot {
            Some(Ok(value)) => output.push(value),
            Some(Err(error)) => return Err(error),
            None => {
                return Err(LabError::Internal(format!(
                    "parallel worker lost result at index {index}"
                )));
            }
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordered_parallel_try_map_preserves_order_and_lowest_index_error_determinism() {
        let items: Vec<usize> = (0..32).collect();
        let squares = ordered_parallel_try_map(&items, &|| false, |value| Ok(value * value))
            .expect("parallel map should succeed");
        assert_eq!(
            squares,
            items.iter().map(|v| v * v).collect::<Vec<_>>(),
            "parallel output order must match input order"
        );

        // Even if index 7 fails immediately and index 3 fails after a brief delay,
        // the lowest failing index (3) must deterministically win.
        let err = ordered_parallel_try_map(&items, &|| false, |value| {
            if *value == 3 {
                std::thread::sleep(std::time::Duration::from_millis(10));
                return Err(LabError::InvalidConfig("fail-at-3".into()));
            }
            if *value == 7 {
                return Err(LabError::DataGap("fail-at-7".into()));
            }
            Ok(*value)
        })
        .expect_err("parallel map should fail");
        assert!(
            matches!(&err, LabError::InvalidConfig(msg) if msg == "fail-at-3"),
            "expected lowest-index failure fail-at-3, got {err:?}"
        );
    }

    #[test]
    fn ordered_parallel_try_map_catches_worker_panics_and_honors_cancellation() {
        let items: Vec<usize> = (0..16).collect();
        let panic_err = ordered_parallel_try_map(&items, &|| false, |value| {
            assert!(*value != 5, "synthetic worker panic");
            Ok(*value)
        })
        .expect_err("worker panic must convert to LabError::Internal");
        assert!(
            matches!(&panic_err, LabError::Internal(msg) if msg.contains("synthetic worker panic")),
            "expected Internal panic error, got {panic_err:?}"
        );

        let cancel_err = ordered_parallel_try_map(&items, &|| true, |value| Ok(*value))
            .expect_err("cancelled map must return LabError::Cancelled");
        assert!(
            matches!(cancel_err, LabError::Cancelled(_)),
            "expected Cancelled, got {cancel_err:?}"
        );
    }
}
