//! Exact-decimal JSON codec and the decimal unit newtypes.

use crate::LabError;
use rust_decimal::Decimal;
use std::fmt;

/// Exact decimal from a JSON number literal. With `serde_json`
/// `arbitrary_precision` the literal round-trips byte-exact, so `Upbit`
/// numbers never pass through `f64`.
///
/// # Errors
///
/// [`LabError::ContractParse`] when the literal is not a finite decimal.
pub fn decimal_from_json_number(value: &serde_json::Number) -> Result<Decimal, LabError> {
    parse_decimal_exact(value.as_str())
        .map_err(|error| LabError::ContractParse(format!("decimal from json number: {error}")))
}

fn parse_decimal_exact(text: &str) -> Result<Decimal, rust_decimal::Error> {
    if let Some((mantissa, _)) = text.split_once(['e', 'E']) {
        // from_scientific checks exponent/scale but uses rounding FromStr for
        // its mantissa; validate that component exactly before delegating.
        Decimal::from_str_exact(mantissa)?;
        Decimal::from_scientific(text)
    } else {
        Decimal::from_str_exact(text)
    }
}

/// Decimal text read from a JSON string or an integer/decimal literal. Output stays a
/// string; the literal form exists because MCP clients coerce `"45000"` to a number.
/// With `arbitrary_precision` a literal keeps its digits, so no `f64` is involved.
struct DecimalText(String);

impl<'de> serde::Deserialize<'de> for DecimalText {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TextVisitor;

        impl<'de> serde::de::Visitor<'de> for TextVisitor {
            type Value = DecimalText;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a decimal string or a decimal number literal")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<DecimalText, E> {
                Ok(DecimalText(value.to_owned()))
            }

            fn visit_string<E: serde::de::Error>(self, value: String) -> Result<DecimalText, E> {
                Ok(DecimalText(value))
            }

            fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<DecimalText, E> {
                Ok(DecimalText(value.to_string()))
            }

            fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<DecimalText, E> {
                Ok(DecimalText(value.to_string()))
            }

            // A fraction that survives `f64` (`0.5`) arrives here; its shortest round-trip
            // text is the literal that was sent.
            fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<DecimalText, E> {
                serde_json::Number::from_f64(value)
                    .map(|number| DecimalText(number.to_string()))
                    .ok_or_else(|| E::custom("decimal must be finite"))
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<DecimalText, A::Error> {
                let number = <serde_json::Number as serde::Deserialize>::deserialize(
                    serde::de::value::MapAccessDeserializer::new(map),
                )?;
                Ok(DecimalText(number.to_string()))
            }
        }

        deserializer.deserialize_any(TextVisitor)
    }
}

/// Defines a unit newtype over `Decimal` that serializes as an exact decimal
/// string and validates through its constructor on deserialization.
macro_rules! decimal_unit {
    ($name:ident, $doc:expr, $validate:expr) => {
        #[doc = $doc]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, schemars::JsonSchema)]
        #[schemars(with = "String")]
        pub struct $name(Decimal);

        impl $name {
            /// Construct from an exact decimal, enforcing the unit range.
            ///
            /// # Errors
            ///
            /// [`LabError::ContractParse`] when the value violates the unit
            /// contract.
            pub fn new(value: Decimal) -> Result<Self, LabError> {
                #[allow(clippy::redundant_closure_call)]
                let validated: Decimal = ($validate)(value)?;
                Ok(Self(validated))
            }

            /// Construct from a JSON number literal without `f64` loss.
            ///
            /// # Errors
            ///
            /// [`LabError::ContractParse`] when the literal is not a valid
            /// decimal or violates the unit contract.
            pub fn from_json_number(value: &serde_json::Number) -> Result<Self, LabError> {
                Self::new(decimal_from_json_number(value)?)
            }

            /// Exact decimal value.
            #[must_use]
            pub fn get(self) -> Decimal {
                self.0
            }
        }

        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.0.to_string())
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let DecimalText(text) = DecimalText::deserialize(deserializer)?;
                let value = parse_decimal_exact(&text).map_err(serde::de::Error::custom)?;
                Self::new(value).map_err(serde::de::Error::custom)
            }
        }
    };
}

decimal_unit!(
    PriceKrw,
    "Price in `KRW` quote currency. Strictly positive.",
    |value: Decimal| if value <= Decimal::ZERO {
        Err(LabError::ContractParse(format!(
            "price must be > 0, got {value}"
        )))
    } else {
        Ok(value)
    }
);

decimal_unit!(
    AssetQuantity,
    "Base asset quantity. Non-negative.",
    |value: Decimal| if value < Decimal::ZERO {
        Err(LabError::ContractParse(format!(
            "quantity must be >= 0, got {value}"
        )))
    } else {
        Ok(value)
    }
);

decimal_unit!(
    QuoteAmount,
    "`KRW` quote amount (cash, notional, fees). Non-negative.",
    |value: Decimal| if value < Decimal::ZERO {
        Err(LabError::ContractParse(format!(
            "quote amount must be >= 0, got {value}"
        )))
    } else {
        Ok(value)
    }
);

decimal_unit!(
    Weight,
    "Portfolio target weight in `[0, 1]`. Long/cash only.",
    |value: Decimal| if value < Decimal::ZERO || value > Decimal::ONE {
        Err(LabError::ContractParse(format!(
            "weight must be in [0, 1], got {value}"
        )))
    } else {
        Ok(value)
    }
);

impl Weight {
    /// Exact zero portfolio weight.
    pub const ZERO: Self = Self(Decimal::ZERO);
}

decimal_unit!(
    SignedAmount,
    "Signed exact decimal amount used for profit/loss and residuals.",
    |value: Decimal| Ok::<Decimal, LabError>(value)
);

decimal_unit!(
    BasisPoints,
    "Nonnegative rate in basis points; one basis point is 1/10000.",
    |value: Decimal| if value < Decimal::ZERO {
        Err(LabError::InvalidConfig(
            "basis points must be nonnegative".into(),
        ))
    } else {
        Ok(value)
    }
);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Asset, CandleInterval, MarketId, ProbeCount};

    /// MCP clients send `45000` for a string-typed amount: the literal keeps its exact digits
    /// and still passes through the unit contract.
    #[test]
    fn decimal_units_read_number_literals_exactly() {
        // `from_value` is the MCP path: an internally tagged enum buffers the literal.
        let parse =
            |text: &str| serde_json::from_value::<QuoteAmount>(serde_json::from_str(text).unwrap());
        assert_eq!(parse("0.10000000").unwrap().get().to_string(), "0.10000000");
        assert_eq!(parse("0.5").unwrap().get().to_string(), "0.5");
        assert_eq!(parse("45000").unwrap().get().to_string(), "45000");
        assert!(parse("-1").is_err());
    }

    /// F02 acceptance: out-of-contract inputs are rejected, never coerced.
    #[test]
    fn contract_rejections() {
        // Any listed Upbit KRW symbol is representable (catalog validates
        // existence at collection admission); shape is still enforced.
        assert_eq!(
            MarketId::parse_upbit("KRW-DOGE").unwrap().code(),
            "KRW-DOGE"
        );
        assert_eq!(
            MarketId::parse_upbit("KRW-1INCH").unwrap().code(),
            "KRW-1INCH"
        );
        assert!(MarketId::parse_upbit("BTC-KRW").is_err());
        assert!(MarketId::parse_upbit("KRW-BTC-X").is_err());
        assert!(MarketId::parse_upbit("KRW-").is_err());
        assert!(MarketId::parse_upbit("krw-btc").is_err());
        assert!(Asset::new("sol").is_err());
        assert!(Asset::new("DO GE").is_err());
        assert!(CandleInterval::parse_code("1s").is_err());
        assert!(CandleInterval::parse_code("1ms").is_err());
        assert!(PriceKrw::new(Decimal::ZERO).is_err());
        assert!(AssetQuantity::new(Decimal::from(-1)).is_err());
        assert!(Weight::new(Decimal::from(2)).is_err());
        for count in [0, 200, 500, u32::MAX] {
            assert!(ProbeCount::try_from(count).is_err());
        }
        assert_eq!(ProbeCount::try_from(199).unwrap().get(), 199);
        // Exact decimal-string round trip preserves wire digits.
        let price = PriceKrw::new("113539000.00000000".parse().unwrap()).unwrap();
        assert_eq!(
            serde_json::to_string(&price).unwrap(),
            "\"113539000.00000000\""
        );
        // Precision outside Decimal's range must fail instead of rounding.
        let excessive = "0.12345678901234567890123456789";
        let number = serde_json::from_str::<serde_json::Number>(excessive).unwrap();
        assert!(decimal_from_json_number(&number).is_err());
        let text = format!("\"{excessive}\"");
        assert!(serde_json::from_str::<AssetQuantity>(&text).is_err());
        assert!(parse_decimal_exact("2.5e-28").is_err());
        assert_eq!(
            parse_decimal_exact("1.25e-3").unwrap().to_string(),
            "0.00125"
        );
    }
}
