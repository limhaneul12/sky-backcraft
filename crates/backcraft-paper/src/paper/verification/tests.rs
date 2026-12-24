use super::passive_fill_matches_limit;
use backcraft_contracts::{PriceKrw, Side, SimulatedOrderType};
use rust_decimal::Decimal;

fn dec(value: &str) -> Decimal {
    value.parse().expect("literal decimal")
}

#[test]
fn passive_limit_requires_buy_side_and_exact_requested_price() {
    let limit = PriceKrw::new(dec("100")).expect("limit price");
    let above_limit = PriceKrw::new(dec("100.01")).expect("fill price");
    assert!(passive_fill_matches_limit(
        SimulatedOrderType::PassiveBuyLimit,
        Side::Buy,
        Some(limit),
        Side::Buy,
        limit,
    ));
    assert!(!passive_fill_matches_limit(
        SimulatedOrderType::PassiveBuyLimit,
        Side::Buy,
        Some(limit),
        Side::Buy,
        above_limit,
    ));
    assert!(!passive_fill_matches_limit(
        SimulatedOrderType::PassiveBuyLimit,
        Side::Sell,
        Some(limit),
        Side::Sell,
        limit,
    ));
}
