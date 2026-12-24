//! Indicator expression parser: function name, source series, market and interval
//! qualifiers, and argument validation for every supported indicator kind.

use super::{MAX_EXPRESSION_BYTES, ParsedIndicator};
use backcraft_contracts::{CandleInterval, LabError, MarketId, PolicyIndicatorKind, PolicySeries};

// ============================================================================
// Indicator expression parser
// ============================================================================

pub(super) fn parse_indicator_expr(id: &str, expr: &str) -> Result<ParsedIndicator, LabError> {
    let trimmed = expr.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_EXPRESSION_BYTES {
        return Err(LabError::InvalidConfig(format!(
            "indicator '{id}' expression must be non-empty and <= {MAX_EXPRESSION_BYTES} bytes"
        )));
    }

    let (raw_name, raw_args) = if let Some(open_idx) = trimmed.find('(') {
        if !trimmed.ends_with(')') {
            return Err(LabError::InvalidConfig(format!(
                "indicator '{id}' expression has unmatched '('"
            )));
        }
        let name = trimmed[..open_idx].trim();
        let inner = trimmed[open_idx + 1..trimmed.len() - 1].trim();
        (name, Some(inner))
    } else {
        if trimmed.contains(')') {
            return Err(LabError::InvalidConfig(format!(
                "indicator '{id}' expression has unexpected ')'"
            )));
        }
        (trimmed, None)
    };

    if raw_name.is_empty()
        || !raw_name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(LabError::InvalidConfig(format!(
            "indicator '{id}' has invalid function name '{raw_name}'"
        )));
    }

    let mut positional = Vec::<&str>::new();
    let mut source_interval: Option<CandleInterval> = None;
    let mut source_market: Option<MarketId> = None;
    let mut seen_kwarg = false;

    if let Some(inner) = raw_args
        && !inner.is_empty()
    {
        for raw_arg in inner.split(',') {
            let arg = raw_arg.trim();
            if arg.is_empty() {
                return Err(LabError::InvalidConfig(format!(
                    "indicator '{id}' has an empty argument in '{expr}'"
                )));
            }
            if let Some((raw_key, raw_val)) = arg.split_once('=') {
                seen_kwarg = true;
                let key = raw_key.trim().to_ascii_lowercase();
                let val = strip_matching_quotes(raw_val.trim())?;
                match key.as_str() {
                    "interval" => {
                        if source_interval.is_some() {
                            return Err(LabError::InvalidConfig(format!(
                                "indicator '{id}' specifies duplicate 'interval' argument"
                            )));
                        }
                        source_interval = Some(CandleInterval::parse_code(val)?);
                    }
                    "market" => {
                        if source_market.is_some() {
                            return Err(LabError::InvalidConfig(format!(
                                "indicator '{id}' specifies duplicate 'market' argument"
                            )));
                        }
                        source_market = Some(MarketId::parse_upbit(val)?);
                    }
                    other => {
                        return Err(LabError::InvalidConfig(format!(
                            "indicator '{id}' has unsupported keyword argument '{other}'"
                        )));
                    }
                }
            } else {
                if seen_kwarg {
                    return Err(LabError::InvalidConfig(format!(
                        "indicator '{id}' has positional argument '{arg}' after keyword arguments"
                    )));
                }
                positional.push(arg);
            }
        }
    }

    let kind = build_indicator_kind(id, &raw_name.to_ascii_lowercase(), &positional)?;
    Ok(ParsedIndicator {
        id: id.to_owned(),
        kind,
        source_interval,
        source_market,
    })
}

fn strip_matching_quotes(value: &str) -> Result<&str, LabError> {
    if value.is_empty() {
        return Err(LabError::InvalidConfig(
            "indicator keyword argument value must not be empty".into(),
        ));
    }
    let bytes = value.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        let inner = &value[1..value.len() - 1];
        if inner.is_empty() {
            return Err(LabError::InvalidConfig(
                "indicator keyword argument value must not be empty".into(),
            ));
        }
        Ok(inner)
    } else if bytes[0] == b'"' || bytes[0] == b'\'' {
        Err(LabError::InvalidConfig(format!(
            "unterminated quoted value '{value}'"
        )))
    } else {
        Ok(value)
    }
}

fn build_indicator_kind(
    id: &str,
    func: &str,
    positional: &[&str],
) -> Result<PolicyIndicatorKind, LabError> {
    match func {
        "open" => expect_no_args(id, func, positional).map(|()| PolicyIndicatorKind::Open),
        "high" => expect_no_args(id, func, positional).map(|()| PolicyIndicatorKind::High),
        "low" => expect_no_args(id, func, positional).map(|()| PolicyIndicatorKind::Low),
        "close" => expect_no_args(id, func, positional).map(|()| PolicyIndicatorKind::Close),
        "volume" => expect_no_args(id, func, positional).map(|()| PolicyIndicatorKind::Volume),
        "quote_turnover" => {
            expect_no_args(id, func, positional).map(|()| PolicyIndicatorKind::QuoteTurnover)
        }
        "sma" => parse_series_and_window(id, func, positional, PolicySeries::Close)
            .map(|(series, window)| PolicyIndicatorKind::Sma { window, series }),
        "ema" => parse_series_and_window(id, func, positional, PolicySeries::Close)
            .map(|(series, window)| PolicyIndicatorKind::Ema { window, series }),
        "rsi" => parse_series_and_window(id, func, positional, PolicySeries::Close)
            .map(|(series, window)| PolicyIndicatorKind::Rsi { window, series }),
        "sample_vol" => parse_series_and_window(id, func, positional, PolicySeries::Close)
            .map(|(series, window)| PolicyIndicatorKind::SampleVol { window, series }),
        "annual_vol" => parse_series_and_window(id, func, positional, PolicySeries::Close)
            .map(|(series, window)| PolicyIndicatorKind::AnnualVol { window, series }),
        "prior_high" => parse_series_and_window(id, func, positional, PolicySeries::High)
            .map(|(series, window)| PolicyIndicatorKind::PriorHigh { window, series }),
        "prior_low" => parse_series_and_window(id, func, positional, PolicySeries::Low)
            .map(|(series, window)| PolicyIndicatorKind::PriorLow { window, series }),
        "atr" => parse_no_series_window(id, func, positional)
            .map(|window| PolicyIndicatorKind::Atr { window }),
        "vwap" => parse_no_series_window(id, func, positional)
            .map(|window| PolicyIndicatorKind::Vwap { window }),
        "z_score" => parse_series_and_window(id, func, positional, PolicySeries::Close)
            .map(|(series, window)| PolicyIndicatorKind::ZScore { window, series }),
        "roc" => parse_series_and_window(id, func, positional, PolicySeries::Close)
            .map(|(series, window)| PolicyIndicatorKind::Roc { window, series }),
        "drawdown_from_high" => parse_series_and_window(id, func, positional, PolicySeries::Close)
            .map(|(series, window)| PolicyIndicatorKind::DrawdownFromHigh { window, series }),
        "bollinger_upper" => {
            parse_bollinger_args(id, func, positional).map(|(series, window, multiplier)| {
                PolicyIndicatorKind::BollingerUpper {
                    window,
                    multiplier,
                    series,
                }
            })
        }
        "bollinger_lower" => {
            parse_bollinger_args(id, func, positional).map(|(series, window, multiplier)| {
                PolicyIndicatorKind::BollingerLower {
                    window,
                    multiplier,
                    series,
                }
            })
        }
        "bollinger_bandwidth" => {
            parse_bollinger_args(id, func, positional).map(|(series, window, multiplier)| {
                PolicyIndicatorKind::BollingerBandwidth {
                    window,
                    multiplier,
                    series,
                }
            })
        }
        "bollinger_percent_b" => {
            parse_bollinger_args(id, func, positional).map(|(series, window, multiplier)| {
                PolicyIndicatorKind::BollingerPercentB {
                    window,
                    multiplier,
                    series,
                }
            })
        }
        "macd_line" => {
            parse_macd_two_args(id, func, positional).map(|(series, fast_window, slow_window)| {
                PolicyIndicatorKind::MacdLine {
                    fast_window,
                    slow_window,
                    series,
                }
            })
        }
        "macd_signal" => parse_macd_three_args(id, func, positional).map(
            |(series, fast_window, slow_window, signal_window)| PolicyIndicatorKind::MacdSignal {
                fast_window,
                slow_window,
                signal_window,
                series,
            },
        ),
        "macd_histogram" => parse_macd_three_args(id, func, positional).map(
            |(series, fast_window, slow_window, signal_window)| {
                PolicyIndicatorKind::MacdHistogram {
                    fast_window,
                    slow_window,
                    signal_window,
                    series,
                }
            },
        ),
        other => Err(LabError::InvalidConfig(format!(
            "indicator '{id}' uses unknown indicator function '{other}'"
        ))),
    }
}

fn expect_no_args(id: &str, func: &str, positional: &[&str]) -> Result<(), LabError> {
    if positional.is_empty() {
        Ok(())
    } else {
        Err(LabError::InvalidConfig(format!(
            "indicator '{id}' ({func}) takes no positional arguments, got {}",
            positional.len()
        )))
    }
}

fn parse_series_name(id: &str, func: &str, raw: &str) -> Result<PolicySeries, LabError> {
    match raw.to_ascii_lowercase().as_str() {
        "open" => Ok(PolicySeries::Open),
        "high" => Ok(PolicySeries::High),
        "low" => Ok(PolicySeries::Low),
        "close" => Ok(PolicySeries::Close),
        "volume" => Ok(PolicySeries::Volume),
        "quote_turnover" => Ok(PolicySeries::QuoteTurnover),
        other => Err(LabError::InvalidConfig(format!(
            "indicator '{id}' ({func}) has unsupported series '{other}' (expected open, high, low, close, volume, or quote_turnover)"
        ))),
    }
}

fn parse_optional_series<'a>(
    id: &str,
    func: &str,
    positional: &'a [&'a str],
    default_series: PolicySeries,
    expected_numeric_count: usize,
) -> Result<(PolicySeries, &'a [&'a str]), LabError> {
    if positional.len() == expected_numeric_count {
        return Ok((default_series, positional));
    }
    if positional.len() == expected_numeric_count + 1 {
        let series = parse_series_name(id, func, positional[0])?;
        return Ok((series, &positional[1..]));
    }
    Err(LabError::InvalidConfig(format!(
        "indicator '{id}' ({func}) received {} positional argument(s), expected {}",
        positional.len(),
        expected_numeric_count
    )))
}

fn parse_window_arg(id: &str, func: &str, raw: &str) -> Result<usize, LabError> {
    raw.parse::<usize>().map_err(|_| {
        LabError::InvalidConfig(format!(
            "indicator '{id}' ({func}) expected positive integer window, got '{raw}'"
        ))
    })
}

fn parse_finite_f64_arg(id: &str, func: &str, raw: &str) -> Result<f64, LabError> {
    let parsed = raw.parse::<f64>().map_err(|_| {
        LabError::InvalidConfig(format!(
            "indicator '{id}' ({func}) expected finite float argument, got '{raw}'"
        ))
    })?;
    if !parsed.is_finite() {
        return Err(LabError::InvalidConfig(format!(
            "indicator '{id}' ({func}) argument must be finite, got '{raw}'"
        )));
    }
    Ok(parsed)
}

fn parse_no_series_window(id: &str, func: &str, positional: &[&str]) -> Result<usize, LabError> {
    if positional.len() != 1 {
        return Err(LabError::InvalidConfig(format!(
            "indicator '{id}' ({func}) received {} positional argument(s), expected 1",
            positional.len()
        )));
    }
    parse_window_arg(id, func, positional[0])
}

fn parse_series_and_window(
    id: &str,
    func: &str,
    positional: &[&str],
    default_series: PolicySeries,
) -> Result<(PolicySeries, usize), LabError> {
    let (series, nums) = parse_optional_series(id, func, positional, default_series, 1)?;
    Ok((series, parse_window_arg(id, func, nums[0])?))
}

fn parse_bollinger_args(
    id: &str,
    func: &str,
    positional: &[&str],
) -> Result<(PolicySeries, usize, f64), LabError> {
    let (series, nums) = parse_optional_series(id, func, positional, PolicySeries::Close, 2)?;
    let window = parse_window_arg(id, func, nums[0])?;
    let multiplier = parse_finite_f64_arg(id, func, nums[1])?;
    Ok((series, window, multiplier))
}

fn parse_macd_two_args(
    id: &str,
    func: &str,
    positional: &[&str],
) -> Result<(PolicySeries, usize, usize), LabError> {
    let (series, nums) = parse_optional_series(id, func, positional, PolicySeries::Close, 2)?;
    let fast = parse_window_arg(id, func, nums[0])?;
    let slow = parse_window_arg(id, func, nums[1])?;
    Ok((series, fast, slow))
}

fn parse_macd_three_args(
    id: &str,
    func: &str,
    positional: &[&str],
) -> Result<(PolicySeries, usize, usize, usize), LabError> {
    let (series, nums) = parse_optional_series(id, func, positional, PolicySeries::Close, 3)?;
    let fast = parse_window_arg(id, func, nums[0])?;
    let slow = parse_window_arg(id, func, nums[1])?;
    let signal = parse_window_arg(id, func, nums[2])?;
    Ok((series, fast, slow, signal))
}
