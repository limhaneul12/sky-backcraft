use super::{ClientError, Duration, Instant};
use reqwest::header::HeaderMap;

const ORDER_SPACING: Duration = Duration::from_millis(150);
const READ_SPACING: Duration = Duration::from_millis(65);
const ORDER_HEADROOM_WINDOW: Duration = Duration::from_secs(1);

/// Request priority for Upbit private API pacing.
///
/// Risk-reducing sells (`Ask`) and order cancellations (`DELETE /v1/order`)
/// must never wait behind burst read polls or new entry buys (`Bid`), and
/// reserve the final per-second order burst slot (`remaining-req: sec=1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RequestPriority {
    /// Risk-reducing `Ask` market/limit sells and order cancellations.
    ProtectiveExit,
    /// Risk-increasing `Bid` entry orders.
    NormalOrder,
    /// Account balance, order chance, and order readback `GET` queries.
    Read,
}

/// One conservative budget shared by every clone of the private client.
/// HTTP effects are never retried by this transport.
pub(super) struct RateLimitState {
    next_exit_at: Instant,
    next_normal_order_at: Instant,
    next_read_at: Instant,
    blocked_until: Option<Instant>,
    last_order_sec_remaining: Option<(u32, Instant)>,
    suspended: bool,
    limit_failures: u32,
}

impl RateLimitState {
    pub(super) fn new() -> Self {
        let now = Instant::now();
        Self {
            next_exit_at: now,
            next_normal_order_at: now,
            next_read_at: now,
            blocked_until: None,
            last_order_sec_remaining: None,
            suspended: false,
            limit_failures: 0,
        }
    }

    pub(super) fn reserve(
        &mut self,
        priority: RequestPriority,
        pending_exits: u32,
        now: Instant,
    ) -> Result<Instant, ClientError> {
        self.check_block(now)?;
        match priority {
            RequestPriority::Read => {
                // Upbit default/read group allows up to 30 req/s; keep read pacing
                // independent of the stricter 8 req/s order group.
                let next = self.next_read_at.max(now);
                self.next_read_at = next + READ_SPACING;
                Ok(next)
            }
            RequestPriority::ProtectiveExit => {
                // Protective exits and cancellations jump ahead of queued Bid entries
                // and remain below Upbit's 8 req/s order group limit.
                let next = self.next_exit_at.max(now);
                let after = next + ORDER_SPACING;
                self.next_exit_at = after;
                self.next_normal_order_at = self.next_normal_order_at.max(after);
                Ok(next)
            }
            RequestPriority::NormalOrder => {
                let mut floor = self.next_normal_order_at.max(self.next_exit_at).max(now);
                if pending_exits > 0 {
                    let exit_window = ORDER_SPACING.saturating_mul(pending_exits.min(8));
                    floor = floor.max(self.next_exit_at.max(now) + exit_window);
                }
                if let Some((sec, observed_at)) = self.last_order_sec_remaining
                    && sec <= 1
                {
                    let headroom_reset = observed_at + ORDER_HEADROOM_WINDOW;
                    if now < headroom_reset {
                        floor = floor.max(headroom_reset);
                    }
                }
                let after = floor + ORDER_SPACING;
                self.next_normal_order_at = after;
                if pending_exits == 0 && floor == now {
                    self.next_exit_at = self.next_exit_at.max(after);
                }
                Ok(floor)
            }
        }
    }

    pub(super) fn check_block(&self, now: Instant) -> Result<(), ClientError> {
        if self.suspended {
            return Err(ClientError::ProviderBlocked);
        }
        if let Some(until) = self.blocked_until.filter(|until| *until > now) {
            return Err(ClientError::RateLimited {
                retry_after_seconds: until.duration_since(now).as_secs().saturating_add(1),
            });
        }
        Ok(())
    }

    pub(super) fn observe(&mut self, status: u16, headers: &HeaderMap, now: Instant) {
        let retry = headers
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|seconds| (1..=86_400).contains(seconds));
        if status == 418 {
            // No documented block duration means no automatic retry permission.
            if let Some(seconds) = retry {
                self.extend_block(now + Duration::from_secs(seconds));
            } else {
                self.suspended = true;
            }
        } else if status == 429 {
            self.limit_failures = self.limit_failures.saturating_add(1).min(6);
            let seconds = retry.unwrap_or_else(|| 1_u64 << (self.limit_failures - 1));
            self.extend_block(now + Duration::from_secs(seconds));
        } else if (200..300).contains(&status) {
            self.limit_failures = 0;
        }
        if let Some(value) = headers.get("remaining-req") {
            let parsed = value.to_str().ok().and_then(parse_remaining_req);
            // A present malformed budget is not interpreted as unlimited.
            if parsed.is_none_or(|budget| budget.sec == 0) {
                self.extend_block(now + Duration::from_secs(1));
            } else if let Some(budget) = parsed
                && budget.is_order_group
            {
                self.last_order_sec_remaining = Some((budget.sec, now));
            }
        }
    }

    fn extend_block(&mut self, until: Instant) {
        self.blocked_until = Some(self.blocked_until.map_or(until, |old| old.max(until)));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RemainingBudget {
    is_order_group: bool,
    sec: u32,
}

fn parse_remaining_req(value: &str) -> Option<RemainingBudget> {
    let mut seconds = None;
    let mut is_order_group = false;
    for part in value.split(';') {
        let (key, value) = part.trim().split_once('=')?;
        match key.trim() {
            "group" => {
                is_order_group = value.trim().starts_with("order");
            }
            "sec" => {
                if seconds.is_some() {
                    return None;
                }
                seconds = Some(value.trim().parse().ok()?);
            }
            _ => {}
        }
    }
    Some(RemainingBudget {
        is_order_group,
        sec: seconds?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exhausted_budget_and_provider_block_stop_followup_requests() {
        let now = Instant::now();
        let mut state = RateLimitState::new();
        let mut headers = HeaderMap::new();
        headers.insert(
            "remaining-req",
            "group=default; min=1800; sec=0".parse().unwrap(),
        );
        state.observe(200, &headers, now);
        assert!(matches!(
            state.reserve(RequestPriority::ProtectiveExit, 0, now),
            Err(ClientError::RateLimited { .. })
        ));
        assert!(
            state
                .reserve(
                    RequestPriority::ProtectiveExit,
                    0,
                    now + Duration::from_secs(2)
                )
                .is_ok()
        );
        state.observe(418, &HeaderMap::new(), now);
        assert!(matches!(
            state.reserve(
                RequestPriority::ProtectiveExit,
                0,
                now + Duration::from_secs(100)
            ),
            Err(ClientError::ProviderBlocked)
        ));
    }

    #[test]
    fn rate_limit_cooldown_honors_retry_after_without_retrying_effects() {
        let now = Instant::now();
        let mut state = RateLimitState::new();
        let mut headers = HeaderMap::new();
        headers.insert(reqwest::header::RETRY_AFTER, "10".parse().unwrap());
        state.observe(429, &headers, now);
        assert!(
            state
                .reserve(
                    RequestPriority::NormalOrder,
                    0,
                    now + Duration::from_secs(9)
                )
                .is_err()
        );
        assert!(
            state
                .reserve(
                    RequestPriority::NormalOrder,
                    0,
                    now + Duration::from_secs(11)
                )
                .is_ok()
        );
        assert_eq!(
            parse_remaining_req("group=order; min=0; sec=3"),
            Some(RemainingBudget {
                is_order_group: true,
                sec: 3,
            })
        );
        assert_eq!(parse_remaining_req("group=order; sec=3; sec=4"), None);
    }

    #[test]
    fn reads_never_delay_protective_exits_and_exits_preempt_bids() {
        let mut state = RateLimitState::new();
        let now = Instant::now();

        // Simulate 10 top-of-hour read polls firing at once.
        for _ in 0..10 {
            let _ = state.reserve(RequestPriority::Read, 0, now).unwrap();
        }
        // A protective exit still acquires the immediate slot without waiting behind reads.
        let exit_slot = state
            .reserve(RequestPriority::ProtectiveExit, 1, now)
            .unwrap();
        assert_eq!(exit_slot, now);

        // Queue several Bid entries, then fire an urgent ProtectiveExit while they are queued.
        let bid_one = state.reserve(RequestPriority::NormalOrder, 0, now).unwrap();
        let bid_two = state.reserve(RequestPriority::NormalOrder, 0, now).unwrap();
        let bid_three = state.reserve(RequestPriority::NormalOrder, 0, now).unwrap();
        assert!(bid_one < bid_two && bid_two < bid_three);

        let urgent_exit = state
            .reserve(RequestPriority::ProtectiveExit, 1, now)
            .unwrap();
        assert!(
            urgent_exit <= bid_two,
            "protective exit ({urgent_exit:?}) must jump ahead of queued bids ({bid_three:?})"
        );

        // When pending_exits > 0, new Bid entries defer behind the exit window.
        let deferred_bid = state.reserve(RequestPriority::NormalOrder, 2, now).unwrap();
        assert!(deferred_bid >= urgent_exit + ORDER_SPACING * 2);
    }

    #[test]
    fn low_order_headroom_reserves_last_slot_for_protective_exits() {
        let mut state = RateLimitState::new();
        let now = Instant::now();
        let mut headers = HeaderMap::new();
        headers.insert(
            "remaining-req",
            "group=order; min=199; sec=1".parse().unwrap(),
        );
        state.observe(200, &headers, now);

        // Normal Bid defers until the next 1-second window.
        let bid_slot = state.reserve(RequestPriority::NormalOrder, 0, now).unwrap();
        assert!(bid_slot >= now + ORDER_HEADROOM_WINDOW);

        // ProtectiveExit still executes immediately using the reserved last slot.
        let exit_slot = state
            .reserve(RequestPriority::ProtectiveExit, 1, now)
            .unwrap();
        assert_eq!(exit_slot, now);
    }
}
