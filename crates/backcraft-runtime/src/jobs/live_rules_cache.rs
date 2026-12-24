//! Bounded per-account, per-market verified live exchange rule cache.

use super::JobService;
use crate::contracts::{MarketId, UtcTimestamp};
use std::collections::BTreeMap;

const MAX_LIVE_MARKET_RULES_CACHE: usize = 64;

#[derive(Clone)]
pub(crate) enum LiveMarketRulesState {
    Verified(Box<backcraft_engine::automation::VerifiedMarketRules>),
    Invalidated { observed_at_utc: UtcTimestamp },
}

#[derive(Clone)]
pub(super) struct LiveMarketRulesCacheEntry {
    pub(super) state: Option<LiveMarketRulesState>,
    pub(super) last_attempt_at: UtcTimestamp,
}

fn insert_live_market_rules_entry(
    cache: &mut BTreeMap<(String, MarketId), LiveMarketRulesCacheEntry>,
    key: (String, MarketId),
    entry: LiveMarketRulesCacheEntry,
) {
    if !cache.contains_key(&key)
        && cache.len() >= MAX_LIVE_MARKET_RULES_CACHE
        && let Some(oldest) = cache
            .iter()
            .min_by_key(|(_, existing)| existing.last_attempt_at)
            .map(|(existing_key, _)| existing_key.clone())
    {
        cache.remove(&oldest);
    }
    cache.insert(key, entry);
}

impl JobService {
    pub(super) fn live_market_rules_state(
        &self,
        account_identity: &str,
        market: &crate::contracts::MarketId,
    ) -> Option<LiveMarketRulesState> {
        let guard = self.inner.live_market_rules.lock().ok()?;
        guard
            .get(&(account_identity.to_owned(), market.clone()))
            .and_then(|entry| entry.state.clone())
    }

    pub(super) fn record_live_market_rules(
        &self,
        account_identity: &str,
        market: &crate::contracts::MarketId,
        rules: backcraft_engine::automation::VerifiedMarketRules,
    ) {
        let Ok(mut guard) = self.inner.live_market_rules.lock() else {
            return;
        };
        let observed_at = rules.observed_at_utc;
        insert_live_market_rules_entry(
            &mut guard,
            (account_identity.to_owned(), market.clone()),
            LiveMarketRulesCacheEntry {
                state: Some(LiveMarketRulesState::Verified(Box::new(rules))),
                last_attempt_at: observed_at,
            },
        );
    }

    pub(super) fn invalidate_live_market_rules(
        &self,
        account_identity: &str,
        market: &crate::contracts::MarketId,
        observed_at_utc: UtcTimestamp,
    ) {
        let Ok(mut guard) = self.inner.live_market_rules.lock() else {
            return;
        };
        insert_live_market_rules_entry(
            &mut guard,
            (account_identity.to_owned(), market.clone()),
            LiveMarketRulesCacheEntry {
                state: Some(LiveMarketRulesState::Invalidated { observed_at_utc }),
                last_attempt_at: observed_at_utc,
            },
        );
    }

    pub(super) fn record_live_market_rules_attempt(
        &self,
        account_identity: &str,
        market: &crate::contracts::MarketId,
        attempted_at: UtcTimestamp,
    ) {
        let Ok(mut guard) = self.inner.live_market_rules.lock() else {
            return;
        };
        let key = (account_identity.to_owned(), market.clone());
        if let Some(entry) = guard.get_mut(&key) {
            entry.last_attempt_at = attempted_at;
        } else {
            insert_live_market_rules_entry(
                &mut guard,
                key,
                LiveMarketRulesCacheEntry {
                    state: None,
                    last_attempt_at: attempted_at,
                },
            );
        }
    }

    pub(super) fn should_refresh_live_market_rules(
        &self,
        account_identity: &str,
        market: &crate::contracts::MarketId,
        max_balance_age_seconds: u32,
        now: UtcTimestamp,
    ) -> bool {
        let Ok(guard) = self.inner.live_market_rules.lock() else {
            return false;
        };
        let Some(entry) = guard.get(&(account_identity.to_owned(), market.clone())) else {
            return true;
        };
        let refresh_after = i64::from(max_balance_age_seconds / 2).max(1);
        let retry_cooldown = (refresh_after / 2).clamp(1, 10);
        if entry.last_attempt_at <= now
            && (now.0 - entry.last_attempt_at.0).num_seconds() < retry_cooldown
        {
            return false;
        }
        match &entry.state {
            Some(LiveMarketRulesState::Verified(rules)) => {
                rules.observed_at_utc > now
                    || (now.0 - rules.observed_at_utc.0).num_seconds() >= refresh_after
            }
            Some(LiveMarketRulesState::Invalidated { .. }) | None => true,
        }
    }
}
