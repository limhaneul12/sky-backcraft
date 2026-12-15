//! Upbit `KRW` market catalog and orderbook instrument contracts.
//!
//! Covers all listed Upbit `KRW-*` spot markets (metadata, Korean/English names,
//! investment warning and caution flags) and exact-Decimal orderbook tick/level
//! instrument rules without introducing any I/O or runtime dependencies.

use crate::{LabError, MarketDataOrigin, MarketId, PriceKrw, UtcTimestamp};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Default maximum catalog entries returned when `limit` is omitted.
pub const DEFAULT_MARKET_CATALOG_LIMIT: u32 = 250;
/// Hard upper bound on `MarketCatalogQuery::limit`.
pub const MAX_MARKET_CATALOG_LIMIT: u32 = 500;
/// Maximum markets queried in one `/v1/orderbook/instruments` request.
pub const MAX_INSTRUMENT_QUERY_MARKETS: usize = 30;
/// Maximum character count accepted for `MarketCatalogQuery::search`.
pub const MAX_MARKET_CATALOG_SEARCH_LEN: usize = 64;

/// Granular Upbit market-caution flags reported under `market_event.caution`.
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors Upbit market_event.caution's five independent wire boolean flags"
)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MarketCautionFlags {
    #[serde(default)]
    pub price_fluctuations: bool,
    #[serde(default)]
    pub trading_volume_soaring: bool,
    #[serde(default)]
    pub deposit_amount_soaring: bool,
    #[serde(default)]
    pub global_price_differences: bool,
    #[serde(default)]
    pub concentration_of_small_accounts: bool,
}

impl MarketCautionFlags {
    /// Returns `true` when at least one exchange caution flag is active.
    #[must_use]
    pub const fn any_active(&self) -> bool {
        self.price_fluctuations
            || self.trading_volume_soaring
            || self.deposit_amount_soaring
            || self.global_price_differences
            || self.concentration_of_small_accounts
    }
}

/// One listed Upbit `KRW-*` spot market entry with warning/caution metadata
/// and optional orderbook instrument enrichment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpbitKrwMarketEntry {
    pub market: MarketId,
    pub korean_name: String,
    pub english_name: String,
    pub investment_warning: bool,
    pub caution: MarketCautionFlags,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tick_size_krw: Option<PriceKrw>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_levels: Vec<String>,
}

/// Exact-Decimal orderbook instrument rule decoded from
/// `GET /v1/orderbook/instruments`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpbitInstrumentRule {
    pub market: MarketId,
    pub quote_currency: String,
    pub tick_size_krw: PriceKrw,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_levels: Vec<String>,
}

const fn default_catalog_limit() -> u32 {
    DEFAULT_MARKET_CATALOG_LIMIT
}

/// Read-only query filter over the full Upbit `KRW-*` spot market catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MarketCatalogQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markets: Vec<MarketId>,
    #[serde(default)]
    pub exclude_investment_warnings: bool,
    #[serde(default)]
    pub include_instruments: bool,
    #[serde(default = "default_catalog_limit")]
    pub limit: u32,
}

impl Default for MarketCatalogQuery {
    fn default() -> Self {
        Self {
            search: None,
            markets: Vec::new(),
            exclude_investment_warnings: false,
            include_instruments: false,
            limit: default_catalog_limit(),
        }
    }
}

impl MarketCatalogQuery {
    /// Validate bounds and instrument-enrichment cardinality fail-closed.
    ///
    /// # Errors
    ///
    /// [`LabError::InvalidConfig`] when `limit` is outside `1..=500`, `markets`
    /// exceeds 30 or contains duplicates, `search` exceeds 64 characters, or
    /// `include_instruments` would require more than one 30-market request.
    pub fn validate(&self) -> Result<(), LabError> {
        if !(1..=MAX_MARKET_CATALOG_LIMIT).contains(&self.limit) {
            return Err(LabError::InvalidConfig(format!(
                "market catalog limit must be in 1..={MAX_MARKET_CATALOG_LIMIT}, got {}",
                self.limit
            )));
        }
        if self.markets.len() > MAX_INSTRUMENT_QUERY_MARKETS {
            return Err(LabError::InvalidConfig(format!(
                "market catalog markets filter exceeds {MAX_INSTRUMENT_QUERY_MARKETS}, got {}",
                self.markets.len()
            )));
        }
        let mut unique = BTreeSet::new();
        for market in &self.markets {
            let code = market.code();
            if !unique.insert(code.clone()) {
                return Err(LabError::InvalidConfig(format!(
                    "duplicate market in market catalog query: {code}"
                )));
            }
        }
        if let Some(search) = &self.search
            && search.chars().count() > MAX_MARKET_CATALOG_SEARCH_LEN
        {
            return Err(LabError::InvalidConfig(format!(
                "market catalog search exceeds {MAX_MARKET_CATALOG_SEARCH_LEN} characters"
            )));
        }
        let max_instruments_u32 = u32::try_from(MAX_INSTRUMENT_QUERY_MARKETS).unwrap_or(30);
        if self.include_instruments && self.markets.is_empty() && self.limit > max_instruments_u32 {
            return Err(LabError::InvalidConfig(format!(
                "include_instruments requires explicit markets (<= {MAX_INSTRUMENT_QUERY_MARKETS}) or limit <= {MAX_INSTRUMENT_QUERY_MARKETS}"
            )));
        }
        Ok(())
    }

    /// Evaluate whether `entry` matches `markets`, `exclude_investment_warnings`,
    /// and case-insensitive `search` criteria.
    #[must_use]
    pub fn matches_entry(&self, entry: &UpbitKrwMarketEntry) -> bool {
        if !self.markets.is_empty() && !self.markets.contains(&entry.market) {
            return false;
        }
        if self.exclude_investment_warnings && entry.investment_warning {
            return false;
        }
        if let Some(needle) = self
            .search
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            let needle_lower = needle.to_lowercase();
            let market_code = entry.market.code().to_lowercase();
            let base_code = entry.market.base.code().to_lowercase();
            let korean = entry.korean_name.to_lowercase();
            let english = entry.english_name.to_lowercase();
            return market_code.contains(&needle_lower)
                || base_code.contains(&needle_lower)
                || korean.contains(&needle_lower)
                || english.contains(&needle_lower);
        }
        true
    }
}

/// Snapshot envelope returned by the market catalog query surface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MarketCatalogSnapshot {
    pub observed_at_utc: UtcTimestamp,
    pub total_krw_markets: u32,
    pub warning_market_count: u32,
    pub items: Vec<UpbitKrwMarketEntry>,
    pub origin: MarketDataOrigin,
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;
    use std::str::FromStr;

    fn sample_entry(
        code: &str,
        ko: &str,
        en: &str,
        warning: bool,
    ) -> Result<UpbitKrwMarketEntry, LabError> {
        Ok(UpbitKrwMarketEntry {
            market: MarketId::parse_upbit(code)?,
            korean_name: ko.to_owned(),
            english_name: en.to_owned(),
            investment_warning: warning,
            caution: MarketCautionFlags {
                price_fluctuations: warning,
                ..MarketCautionFlags::default()
            },
            tick_size_krw: Some(PriceKrw::new(Decimal::from_str("100")?)?),
            supported_levels: vec!["0".into(), "1000".into()],
        })
    }

    #[test]
    fn query_defaults_validation_and_instrument_bounds_fail_closed() -> Result<(), LabError> {
        let default_query: MarketCatalogQuery = serde_json::from_str("{}")?;
        assert_eq!(default_query.limit, DEFAULT_MARKET_CATALOG_LIMIT);
        assert!(!default_query.exclude_investment_warnings);
        assert!(!default_query.include_instruments);
        default_query.validate()?;

        // Limit bounds: 0 and 501 rejected.
        assert!(
            MarketCatalogQuery {
                limit: 0,
                ..MarketCatalogQuery::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            MarketCatalogQuery {
                limit: 501,
                ..MarketCatalogQuery::default()
            }
            .validate()
            .is_err()
        );

        // Search length > 64 chars rejected.
        assert!(
            MarketCatalogQuery {
                search: Some("a".repeat(65)),
                ..MarketCatalogQuery::default()
            }
            .validate()
            .is_err()
        );

        // Duplicate markets and > 30 markets rejected.
        let sol = MarketId::parse_upbit("KRW-SOL")?;
        assert!(
            MarketCatalogQuery {
                markets: vec![sol.clone(), sol.clone()],
                ..MarketCatalogQuery::default()
            }
            .validate()
            .is_err()
        );
        let too_many_markets = (1..=31)
            .map(|i| MarketId::parse_upbit(&format!("KRW-M{i}")))
            .collect::<Result<Vec<_>, LabError>>()?;
        assert!(
            MarketCatalogQuery {
                markets: too_many_markets,
                ..MarketCatalogQuery::default()
            }
            .validate()
            .is_err()
        );

        // include_instruments requires explicit markets OR limit <= 30.
        assert!(
            MarketCatalogQuery {
                include_instruments: true,
                limit: 31,
                ..MarketCatalogQuery::default()
            }
            .validate()
            .is_err()
        );
        MarketCatalogQuery {
            include_instruments: true,
            limit: 30,
            ..MarketCatalogQuery::default()
        }
        .validate()?;
        MarketCatalogQuery {
            include_instruments: true,
            markets: vec![sol],
            limit: 250,
            ..MarketCatalogQuery::default()
        }
        .validate()?;

        let _q_schema = schemars::schema_for!(MarketCatalogQuery);
        let _s_schema = schemars::schema_for!(MarketCatalogSnapshot);
        Ok(())
    }

    #[test]
    fn matches_entry_filters_by_market_warning_and_multilingual_search() -> Result<(), LabError> {
        let sol = sample_entry("KRW-SOL", "솔라나", "Solana", false)?;
        let warned = sample_entry("KRW-WARN", "주의코인", "WarnCoin", true)?;
        assert!(warned.caution.any_active());
        assert!(!sol.caution.any_active());

        let by_ko = MarketCatalogQuery {
            search: Some("  솔라 ".into()),
            ..MarketCatalogQuery::default()
        };
        assert!(by_ko.matches_entry(&sol));
        assert!(!by_ko.matches_entry(&warned));

        let by_en = MarketCatalogQuery {
            search: Some("sOlAnA".into()),
            ..MarketCatalogQuery::default()
        };
        assert!(by_en.matches_entry(&sol));

        let by_code = MarketCatalogQuery {
            search: Some("krw-sol".into()),
            ..MarketCatalogQuery::default()
        };
        assert!(by_code.matches_entry(&sol));

        let no_warnings = MarketCatalogQuery {
            exclude_investment_warnings: true,
            ..MarketCatalogQuery::default()
        };
        assert!(no_warnings.matches_entry(&sol));
        assert!(!no_warnings.matches_entry(&warned));

        let pinned = MarketCatalogQuery {
            markets: vec![MarketId::parse_upbit("KRW-WARN")?],
            ..MarketCatalogQuery::default()
        };
        assert!(!pinned.matches_entry(&sol));
        assert!(pinned.matches_entry(&warned));
        Ok(())
    }
}
