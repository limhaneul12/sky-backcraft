//! Pure exact-Decimal decoders for Upbit public REST market catalog
//! (`GET /v1/market/all?isDetails=true`) and orderbook instruments
//! (`GET /v1/orderbook/instruments?markets=...`).
//!
//! All economic decimals deserialize directly to exact `Decimal` wrappers
//! without passing through `f64`.

use backcraft_contracts::{
    AssetQuantity, LabError, MAX_INSTRUMENT_QUERY_MARKETS, MarketCautionFlags, MarketId, PriceKrw,
    QuoteAmount, SignedAmount, UpbitInstrumentRule, UpbitKrwMarketEntry, UpbitTickerSnapshot,
    UtcTimestamp, decimal_from_json_number,
};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors Upbit market_event.caution's five independent wire boolean flags"
)]
#[derive(Debug, Default, Deserialize)]
struct UpbitMarketCautionWire {
    #[serde(default, rename = "PRICE_FLUCTUATIONS", alias = "price_fluctuations")]
    price_fluctuations: bool,
    #[serde(
        default,
        rename = "TRADING_VOLUME_SOARING",
        alias = "trading_volume_soaring"
    )]
    trading_volume_soaring: bool,
    #[serde(
        default,
        rename = "DEPOSIT_AMOUNT_SOARING",
        alias = "deposit_amount_soaring"
    )]
    deposit_amount_soaring: bool,
    #[serde(
        default,
        rename = "GLOBAL_PRICE_DIFFERENCES",
        alias = "global_price_differences"
    )]
    global_price_differences: bool,
    #[serde(
        default,
        rename = "CONCENTRATION_OF_SMALL_ACCOUNTS",
        alias = "concentration_of_small_accounts"
    )]
    concentration_of_small_accounts: bool,
}

#[derive(Debug, Default, Deserialize)]
struct UpbitMarketEventWire {
    #[serde(default)]
    warning: bool,
    #[serde(default)]
    caution: Option<UpbitMarketCautionWire>,
}

#[derive(Debug, Deserialize)]
struct UpbitMarketDetailWire {
    market: String,
    korean_name: String,
    english_name: String,
    #[serde(default)]
    market_warning: Option<String>,
    #[serde(default)]
    market_event: Option<UpbitMarketEventWire>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum StringOrNumber {
    String(String),
    Number(serde_json::Number),
}

impl StringOrNumber {
    fn into_price_krw(self) -> Result<PriceKrw, LabError> {
        match self {
            Self::String(text) => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    return Err(LabError::ContractParse(
                        "orderbook instrument tick_size must not be empty".into(),
                    ));
                }
                serde_json::from_value::<PriceKrw>(serde_json::Value::String(trimmed.to_owned()))
                    .map_err(|error| {
                        LabError::ContractParse(format!("orderbook instrument tick_size: {error}"))
                    })
            }
            Self::Number(number) => PriceKrw::from_json_number(&number),
        }
    }

    fn into_level_string(self) -> Result<String, LabError> {
        let text = match self {
            Self::String(raw) => raw.trim().to_owned(),
            Self::Number(number) => number.to_string(),
        };
        if text.is_empty() {
            return Err(LabError::ContractParse(
                "orderbook instrument supported_levels entry must not be empty".into(),
            ));
        }
        Ok(text)
    }
}

#[derive(Debug, Deserialize)]
struct UpbitInstrumentWire {
    market: String,
    quote_currency: String,
    tick_size: StringOrNumber,
    #[serde(default)]
    supported_levels: Vec<StringOrNumber>,
}

/// Decode `GET /v1/market/all?isDetails=true` into deterministically sorted
/// `KRW-*` [`UpbitKrwMarketEntry`] records.
///
/// Non-`KRW` spot markets (such as `BTC-*` or `USDT-*`) are ignored.
///
/// # Errors
///
/// [`LabError::ContractParse`] on malformed JSON, invalid `KRW-*` market codes,
/// or duplicate `KRW-*` entries.
pub fn parse_krw_market_catalog_details(body: &[u8]) -> Result<Vec<UpbitKrwMarketEntry>, LabError> {
    let wire: Vec<UpbitMarketDetailWire> = serde_json::from_slice(body)?;
    let mut by_code = BTreeMap::<String, UpbitKrwMarketEntry>::new();

    for entry in wire {
        let is_krw_prefix = entry
            .market
            .get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("KRW-"));
        if !is_krw_prefix {
            continue;
        }
        let market = MarketId::parse_upbit(&entry.market).map_err(|error| {
            LabError::ContractParse(format!("catalog KRW market {}: {error}", entry.market))
        })?;
        let code = market.code();
        if by_code.contains_key(&code) {
            return Err(LabError::ContractParse(format!(
                "duplicate KRW market in Upbit catalog response: {code}"
            )));
        }

        let event_warning = entry
            .market_event
            .as_ref()
            .is_some_and(|event| event.warning);
        let legacy_warning = entry
            .market_warning
            .as_deref()
            .is_some_and(|flag| flag.eq_ignore_ascii_case("CAUTION"));
        let caution = entry
            .market_event
            .and_then(|event| event.caution)
            .map_or_else(MarketCautionFlags::default, |wire_caution| {
                MarketCautionFlags {
                    price_fluctuations: wire_caution.price_fluctuations,
                    trading_volume_soaring: wire_caution.trading_volume_soaring,
                    deposit_amount_soaring: wire_caution.deposit_amount_soaring,
                    global_price_differences: wire_caution.global_price_differences,
                    concentration_of_small_accounts: wire_caution.concentration_of_small_accounts,
                }
            });

        by_code.insert(
            code,
            UpbitKrwMarketEntry {
                market,
                korean_name: entry.korean_name,
                english_name: entry.english_name,
                investment_warning: event_warning || legacy_warning,
                caution,
                tick_size_krw: None,
                supported_levels: Vec::new(),
            },
        );
    }

    Ok(by_code.into_values().collect())
}

/// Decode `GET /v1/orderbook/instruments?markets=...` into exact-Decimal
/// [`UpbitInstrumentRule`] records.
///
/// # Errors
///
/// - [`LabError::InvalidConfig`] when `expected_markets` is empty, exceeds 30
///   markets, or contains duplicate market codes.
/// - [`LabError::ContractParse`] on malformed JSON, non-`KRW` `quote_currency`,
///   unexpected/duplicate/omitted markets, or invalid/non-positive `tick_size`.
pub fn decode_orderbook_instruments(
    body: &[u8],
    expected_markets: &[MarketId],
) -> Result<Vec<UpbitInstrumentRule>, LabError> {
    if expected_markets.is_empty() || expected_markets.len() > MAX_INSTRUMENT_QUERY_MARKETS {
        return Err(LabError::InvalidConfig(format!(
            "orderbook instruments market count must be in 1..={MAX_INSTRUMENT_QUERY_MARKETS}, got {}",
            expected_markets.len()
        )));
    }
    let mut expected_codes = BTreeSet::new();
    for market in expected_markets {
        let code = market.code();
        if !expected_codes.insert(code.clone()) {
            return Err(LabError::InvalidConfig(format!(
                "duplicate market in orderbook instruments request: {code}"
            )));
        }
    }

    let wire: Vec<UpbitInstrumentWire> = serde_json::from_slice(body)?;
    if wire.len() > expected_markets.len() || wire.len() > MAX_INSTRUMENT_QUERY_MARKETS {
        return Err(LabError::ContractParse(format!(
            "Upbit returned {} orderbook instruments for {} requested markets",
            wire.len(),
            expected_markets.len()
        )));
    }

    let mut seen = BTreeSet::new();
    let mut rules = Vec::with_capacity(wire.len());
    for entry in wire {
        if entry.quote_currency != "KRW" {
            return Err(LabError::ContractParse(format!(
                "orderbook instrument {} quote_currency must be KRW, got {}",
                entry.market, entry.quote_currency
            )));
        }
        let market = MarketId::parse_upbit(&entry.market).map_err(|error| {
            LabError::ContractParse(format!(
                "orderbook instrument market {}: {error}",
                entry.market
            ))
        })?;
        let code = market.code();
        if !expected_codes.contains(&code) {
            return Err(LabError::ContractParse(format!(
                "orderbook instrument market {code} was not requested"
            )));
        }
        if !seen.insert(code.clone()) {
            return Err(LabError::ContractParse(format!(
                "duplicate orderbook instrument market in Upbit response: {code}"
            )));
        }
        let tick_size_krw = entry.tick_size.into_price_krw()?;
        let supported_levels = entry
            .supported_levels
            .into_iter()
            .map(StringOrNumber::into_level_string)
            .collect::<Result<Vec<_>, LabError>>()?;

        rules.push(UpbitInstrumentRule {
            market,
            quote_currency: entry.quote_currency,
            tick_size_krw,
            supported_levels,
        });
    }

    if seen.len() != expected_codes.len() {
        let missing: Vec<&str> = expected_codes
            .iter()
            .filter(|code| !seen.contains(*code))
            .map(String::as_str)
            .collect();
        return Err(LabError::ContractParse(format!(
            "Upbit orderbook instruments response omitted requested market(s): {}",
            missing.join(", ")
        )));
    }

    Ok(rules)
}

#[derive(Debug, Deserialize)]
struct UpbitTickerWire {
    market: String,
    trade_price: StringOrNumber,
    high_price: StringOrNumber,
    low_price: StringOrNumber,
    signed_change_rate: StringOrNumber,
    acc_trade_price_24h: StringOrNumber,
    acc_trade_volume_24h: StringOrNumber,
}

impl StringOrNumber {
    fn into_decimal(self, field: &str) -> Result<rust_decimal::Decimal, LabError> {
        match self {
            Self::String(text) => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    return Err(LabError::ContractParse(format!(
                        "ticker {field} must not be empty"
                    )));
                }
                trimmed
                    .parse::<rust_decimal::Decimal>()
                    .map_err(|error| LabError::ContractParse(format!("ticker {field}: {error}")))
            }
            Self::Number(number) => decimal_from_json_number(&number)
                .map_err(|error| LabError::ContractParse(format!("ticker {field}: {error}"))),
        }
    }
}

/// Decode Upbit `GET /v1/ticker?markets=...` into exact-Decimal snapshots.
///
/// Rejects malformed JSON, non-KRW markets, duplicate market entries,
/// non-positive prices, `high_price < low_price`, or negative 24h turnover/volume.
///
/// # Errors
/// [`LabError::ContractParse`] on any schema or economic invariant violation.
pub fn decode_krw_tickers(
    body: &[u8],
    observed_at_utc: UtcTimestamp,
) -> Result<Vec<UpbitTickerSnapshot>, LabError> {
    let raw: Vec<UpbitTickerWire> = serde_json::from_slice(body)?;
    let mut seen = BTreeSet::new();
    let mut snapshots = Vec::with_capacity(raw.len());
    for entry in raw {
        let market = MarketId::parse_upbit(&entry.market).map_err(|error| {
            LabError::ContractParse(format!("ticker market {}: {error}", entry.market))
        })?;
        let code = market.code();
        if !seen.insert(code.clone()) {
            return Err(LabError::ContractParse(format!(
                "duplicate ticker market in Upbit response: {code}"
            )));
        }
        let trade_price_krw = PriceKrw::new(entry.trade_price.into_decimal("trade_price")?)
            .map_err(|error| {
                LabError::ContractParse(format!("ticker {code} trade_price: {error}"))
            })?;
        let high_price_krw =
            PriceKrw::new(entry.high_price.into_decimal("high_price")?).map_err(|error| {
                LabError::ContractParse(format!("ticker {code} high_price: {error}"))
            })?;
        let low_price_krw =
            PriceKrw::new(entry.low_price.into_decimal("low_price")?).map_err(|error| {
                LabError::ContractParse(format!("ticker {code} low_price: {error}"))
            })?;
        if high_price_krw.get() < low_price_krw.get() {
            return Err(LabError::ContractParse(format!(
                "ticker {code} has high_price {} < low_price {}",
                high_price_krw.get(),
                low_price_krw.get()
            )));
        }
        let signed_change_rate = SignedAmount::new(
            entry
                .signed_change_rate
                .into_decimal("signed_change_rate")?,
        )
        .map_err(|error| {
            LabError::ContractParse(format!("ticker {code} signed_change_rate: {error}"))
        })?;
        let acc_trade_price_24h_krw = QuoteAmount::new(
            entry
                .acc_trade_price_24h
                .into_decimal("acc_trade_price_24h")?,
        )
        .map_err(|error| {
            LabError::ContractParse(format!("ticker {code} acc_trade_price_24h: {error}"))
        })?;
        let acc_trade_volume_24h = AssetQuantity::new(
            entry
                .acc_trade_volume_24h
                .into_decimal("acc_trade_volume_24h")?,
        )
        .map_err(|error| {
            LabError::ContractParse(format!("ticker {code} acc_trade_volume_24h: {error}"))
        })?;
        snapshots.push(UpbitTickerSnapshot {
            market,
            trade_price_krw,
            high_price_krw,
            low_price_krw,
            signed_change_rate,
            acc_trade_price_24h_krw,
            acc_trade_volume_24h,
            observed_at_utc,
        });
    }
    snapshots.sort_by_key(|snapshot| snapshot.market.code());
    Ok(snapshots)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;
    use std::str::FromStr;

    #[test]
    fn parse_krw_catalog_ignores_non_krw_sorts_and_decodes_warnings_and_cautions()
    -> Result<(), LabError> {
        let raw = r#"[
            {
                "market": "BTC-ETH",
                "korean_name": "이더리움",
                "english_name": "Ethereum",
                "market_warning": "NONE"
            },
            {
                "market": "USDT-BTC",
                "korean_name": "비트코인",
                "english_name": "Bitcoin"
            },
            {
                "market": "KRW-SOL",
                "korean_name": "솔라나",
                "english_name": "Solana",
                "market_event": {
                    "warning": false,
                    "caution": {
                        "PRICE_FLUCTUATIONS": true,
                        "TRADING_VOLUME_SOARING": false,
                        "DEPOSIT_AMOUNT_SOARING": false,
                        "GLOBAL_PRICE_DIFFERENCES": true,
                        "CONCENTRATION_OF_SMALL_ACCOUNTS": false
                    }
                }
            },
            {
                "market": "KRW-BTC",
                "korean_name": "비트코인",
                "english_name": "Bitcoin",
                "market_warning": "NONE",
                "market_event": {
                    "warning": false,
                    "caution": {}
                }
            },
            {
                "market": "KRW-PEPE",
                "korean_name": "페페",
                "english_name": "Pepe",
                "market_warning": "CAUTION",
                "market_event": {
                    "warning": false,
                    "caution": {
                        "concentration_of_small_accounts": true
                    }
                }
            },
            {
                "market": "KRW-WARN",
                "korean_name": "주의코인",
                "english_name": "WarnCoin",
                "market_event": {
                    "warning": true
                }
            }
        ]"#;
        let items = parse_krw_market_catalog_details(raw.as_bytes())?;
        let codes: Vec<String> = items.iter().map(|entry| entry.market.code()).collect();
        assert_eq!(codes, vec!["KRW-BTC", "KRW-PEPE", "KRW-SOL", "KRW-WARN"]);

        assert!(!items[0].investment_warning);
        assert!(!items[0].caution.any_active());

        // Legacy market_warning == "CAUTION" sets investment_warning = true.
        assert!(items[1].investment_warning);
        assert!(items[1].caution.concentration_of_small_accounts);

        // SCREAMING_SNAKE_CASE Upbit caution flags decode cleanly.
        assert!(!items[2].investment_warning);
        assert!(items[2].caution.price_fluctuations);
        assert!(items[2].caution.global_price_differences);
        assert!(!items[2].caution.trading_volume_soaring);

        // market_event.warning == true sets investment_warning = true.
        assert!(items[3].investment_warning);

        // Duplicate KRW market fails closed.
        let duplicate = r#"[
            {"market": "KRW-BTC", "korean_name": "비트코인", "english_name": "Bitcoin"},
            {"market": "KRW-BTC", "korean_name": "비트코인", "english_name": "Bitcoin"}
        ]"#;
        assert!(parse_krw_market_catalog_details(duplicate.as_bytes()).is_err());
        Ok(())
    }

    #[test]
    fn decode_orderbook_instruments_parses_string_and_numeric_ticks_fail_closed()
    -> Result<(), LabError> {
        let sol = MarketId::parse_upbit("KRW-SOL")?;
        let pepe = MarketId::parse_upbit("KRW-PEPE")?;
        let raw = br#"[
            {
                "market": "KRW-SOL",
                "quote_currency": "KRW",
                "tick_size": "100",
                "supported_levels": ["0", 1000, "10000"]
            },
            {
                "market": "KRW-PEPE",
                "quote_currency": "KRW",
                "tick_size": 0.0001,
                "supported_levels": [0, 0.001]
            }
        ]"#;
        let rules = decode_orderbook_instruments(raw, &[sol.clone(), pepe.clone()])?;
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].market, sol);
        assert_eq!(rules[0].tick_size_krw.get(), Decimal::from_str("100")?);
        assert_eq!(rules[0].supported_levels, vec!["0", "1000", "10000"]);
        assert_eq!(rules[1].market, pepe);
        assert_eq!(rules[1].tick_size_krw.get(), Decimal::from_str("0.0001")?);
        assert_eq!(rules[1].supported_levels, vec!["0", "0.001"]);

        // Reject non-KRW quote_currency.
        let non_krw = br#"[{"market": "KRW-SOL", "quote_currency": "BTC", "tick_size": "100"}]"#;
        assert!(decode_orderbook_instruments(non_krw, std::slice::from_ref(&sol)).is_err());

        // Reject non-positive tick_size.
        let zero_tick = br#"[{"market": "KRW-SOL", "quote_currency": "KRW", "tick_size": "0"}]"#;
        assert!(decode_orderbook_instruments(zero_tick, std::slice::from_ref(&sol)).is_err());

        // Reject missing expected market.
        let partial = br#"[{"market": "KRW-SOL", "quote_currency": "KRW", "tick_size": "100"}]"#;
        assert!(decode_orderbook_instruments(partial, &[sol, pepe]).is_err());
        Ok(())
    }

    #[test]
    fn decode_krw_tickers_parses_exact_decimals_and_fails_closed_on_invalid_bounds()
    -> Result<(), LabError> {
        let now = UtcTimestamp::parse_rfc3339("2026-10-01T00:00:00Z")?;
        let raw = br#"[
            {
                "market": "KRW-ETH",
                "trade_price": 4500000,
                "high_price": 4600000,
                "low_price": 4400000,
                "signed_change_rate": -0.0125,
                "acc_trade_price_24h": 150000000000.5,
                "acc_trade_volume_24h": 33333.12345678
            },
            {
                "market": "KRW-BTC",
                "trade_price": "100000000",
                "high_price": "105000000",
                "low_price": "98000000",
                "signed_change_rate": "0.035",
                "acc_trade_price_24h": "500000000000",
                "acc_trade_volume_24h": "5000"
            }
        ]"#;
        let tickers = decode_krw_tickers(raw, now)?;
        assert_eq!(tickers.len(), 2);
        assert_eq!(tickers[0].market.code(), "KRW-BTC");
        assert_eq!(tickers[0].trade_price_krw.get(), Decimal::from(100_000_000));
        assert_eq!(tickers[1].market.code(), "KRW-ETH");
        assert_eq!(
            tickers[1].signed_change_rate.get(),
            Decimal::from_str("-0.0125")?
        );

        // Inverted high < low fails closed.
        let inverted = br#"[{
            "market": "KRW-BTC",
            "trade_price": 100,
            "high_price": 90,
            "low_price": 100,
            "signed_change_rate": 0,
            "acc_trade_price_24h": 1000,
            "acc_trade_volume_24h": 10
        }]"#;
        assert!(decode_krw_tickers(inverted, now).is_err());

        // Negative turnover fails closed.
        let neg_turnover = br#"[{
            "market": "KRW-BTC",
            "trade_price": 100,
            "high_price": 110,
            "low_price": 90,
            "signed_change_rate": 0,
            "acc_trade_price_24h": -1,
            "acc_trade_volume_24h": 10
        }]"#;
        assert!(decode_krw_tickers(neg_turnover, now).is_err());
        Ok(())
    }
}
