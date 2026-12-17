//! The amounts a `live_status` tool answer names: appended to `cause_ko` as plain sentences and
//! listed in `amounts`. Each amount is chosen by the session's own fields, not by which sentence
//! the ladder picked, so a guard that the ladder reports under another state still gets its
//! numbers. A missing field omits its amount and is never shown as zero. The desktop bundle does
//! not call this.

use super::super::condition_format::group_numeric_text;
use crate::contracts::{
    AssetQuantity, AutomationAccountRiskProjection, AutomationCapitalAllocationProjection,
    AutomationEffectiveLossProjection, AutomationExternalAccountFlowProjection,
    AutomationLossReferenceBasis, LiveHoldingsFacts, LiveStatusAmount,
    LiveStatusAmountKind as Kind, QuoteAmount, SignedAmount,
};
use rust_decimal::{Decimal, RoundingStrategy};

#[derive(Default)]
pub(super) struct Amounts {
    pub(super) values: Vec<LiveStatusAmount>,
    pub(super) sentences: Vec<String>,
}

impl Amounts {
    fn push(&mut self, kind: Kind, label: impl Into<String>, value: Decimal, unit: &str) {
        if let Ok(value) = SignedAmount::new(value) {
            self.values.push(LiveStatusAmount {
                kind,
                label_ko: label.into(),
                value,
                unit: unit.to_owned(),
            });
        }
    }
}

/// The amounts of the session's account risk and holdings, in the order the sentences read.
pub(super) fn collect_amounts(
    risk: Option<&AutomationAccountRiskProjection>,
    holdings: Option<&LiveHoldingsFacts>,
) -> Amounts {
    let mut out = Amounts::default();
    if let Some(risk) = risk {
        if let Some(flow) = risk.external_account_flow.as_ref() {
            flow_amounts(flow, &mut out);
        }
        // Either loss guard (daily or since activation) blocking new risk.
        if risk
            .effective_loss
            .block_reasons
            .iter()
            .any(|code| code.ends_with("LOSS_LIMIT_REACHED"))
        {
            loss_amounts(&risk.effective_loss, &mut out);
        }
        open_order_amounts(risk, &mut out);
        if let Some(capital) = risk.capital_allocation.as_deref()
            && (!capital.currently_valid_for_new_risk || capital.strategy_loss_limit_reached)
        {
            capital_amounts(capital, &mut out);
        }
    }
    if let Some(facts) = holdings {
        holding_amounts(facts, &mut out);
    }
    out
}

/// An unexplained account flow, observed minus expected, and the last automatic deposit.
fn flow_amounts(flow: &AutomationExternalAccountFlowProjection, out: &mut Amounts) {
    if let Some(unexplained) = flow.unexplained.as_ref() {
        let with_coins = !unexplained.asset_deltas.is_empty();
        let mut parts = Vec::new();
        if let Some(delta) = unexplained.delta_krw.map(SignedAmount::get)
            && !delta.is_zero()
        {
            // With coins in the difference a KRW drop may be a coin bought by hand, not a withdrawal.
            let word = match (with_coins, delta > Decimal::ZERO) {
                (true, _) => "원화",
                (false, true) => "입금",
                (false, false) => "출금",
            };
            parts.push(format!("{word} {}", krw(delta, true)));
            out.push(
                Kind::AccountFlowDifferenceKrw,
                "장부와 다른 원화",
                delta,
                "KRW",
            );
        }
        for asset in &unexplained.asset_deltas {
            let delta = asset.delta.get();
            parts.push(format!("{} {}", asset.currency, quantity(delta, true)));
            out.push(
                Kind::AccountFlowDifferenceAsset,
                format!("장부와 다른 {}", asset.currency),
                delta,
                &asset.currency,
            );
        }
        if !parts.is_empty() {
            out.sentences
                .push(format!("장부와의 차이는 {}입니다", parts.join(", ")));
        }
    }
    if let Some(auto) = flow.last_auto_acknowledgement.as_ref() {
        let amount = auto.amount_krw.get();
        out.sentences.push(format!(
            "서버가 마지막으로 자동 인정한 입금은 {}입니다",
            krw(amount, true)
        ));
        out.push(
            Kind::LastAutoAcknowledgedDepositKrw,
            "마지막 자동 인정 입금",
            amount,
            "KRW",
        );
    }
}

/// KRW the exchange holds for open orders; a sell order locks coin, not KRW, so zero says nothing.
fn open_order_amounts(risk: &AutomationAccountRiskProjection, out: &mut Amounts) {
    let count = risk.risk.open_order_count;
    let Some(locked) = risk
        .balance
        .quote_exchange_locked
        .map(QuoteAmount::get)
        .filter(|value| count > 0 && *value > Decimal::ZERO)
    else {
        return;
    };
    out.sentences.push(format!(
        "미체결 주문 {count}건에 묶인 원화는 {}입니다",
        krw(locked, false)
    ));
    out.push(
        Kind::OpenOrderLockedKrw,
        "미체결 주문에 묶인 원화",
        locked,
        "KRW",
    );
}

/// The strategy's allocation while it does not admit new risk, and what of it a buy could use.
fn capital_amounts(capital: &AutomationCapitalAllocationProjection, out: &mut Amounts) {
    let allocated = capital.allocation.allocated_amount_krw.get();
    out.push(Kind::CapitalAllocatedKrw, "배정된 자본", allocated, "KRW");
    let available = capital
        .segregation
        .strategy_cash
        .as_ref()
        .and_then(|cash| cash.effective_available_for_buy_krw)
        .map(QuoteAmount::get);
    let tail = available.map_or_else(String::new, |value| {
        out.push(
            Kind::CapitalAvailableForBuyKrw,
            "매수에 쓸 수 있는 금액",
            value,
            "KRW",
        );
        format!("이고 그중 매수에 쓸 수 있는 금액은 {}", krw(value, false))
    });
    out.sentences.push(format!(
        "이 전략에 배정된 자본은 {}{tail}입니다",
        krw(allocated, false)
    ));
    out.sentences.push(
        if capital.currently_valid_for_new_risk {
            "이 전략의 손실 한도에 도달해 새로 사지 않습니다"
        } else {
            "자본 배정이 지금 유효하지 않아 새로 사지 않습니다"
        }
        .to_owned(),
    );
}

/// Used, limit and remaining of the loss guard the gate reports; nothing while either is unread.
fn loss_amounts(loss: &AutomationEffectiveLossProjection, out: &mut Amounts) {
    let scope = match loss.basis {
        AutomationLossReferenceBasis::UtcDayBaseline => "일일 손실",
        AutomationLossReferenceBasis::LiveActivationObserved => "실투자 시작 이후 손실",
        AutomationLossReferenceBasis::Unavailable => return,
    };
    let (Some(used), Some(limit)) = (loss.used_krw, loss.limit_krw) else {
        return;
    };
    let (used, limit) = (used.get(), limit.get());
    let Some(remaining) = limit
        .checked_sub(used)
        .map(|value| value.max(Decimal::ZERO))
    else {
        return;
    };
    out.sentences.push(format!(
        "{scope}은 한도 {} 중 {}을 썼고 남은 한도는 {}입니다",
        krw(limit, false),
        krw(used, false),
        krw(remaining, false)
    ));
    out.push(Kind::LossUsedKrw, format!("{scope} 사용"), used, "KRW");
    out.push(Kind::LossLimitKrw, format!("{scope} 한도"), limit, "KRW");
    out.push(
        Kind::LossRemainingKrw,
        format!("{scope} 남은 한도"),
        remaining,
        "KRW",
    );
}

/// The two holding numbers side by side, never subtracted; said only when one is above zero.
fn holding_amounts(facts: &LiveHoldingsFacts, out: &mut Amounts) {
    let account = facts.account_total_quantity.map(AssetQuantity::get);
    let bought = facts.strategy_bought_quantity.map(AssetQuantity::get);
    if !account
        .into_iter()
        .chain(bought)
        .any(|value| value > Decimal::ZERO)
    {
        return;
    }
    let symbol = facts.symbol.as_str();
    let first = account.map_or_else(
        || "실제 보유 수량은 확인하지 못했고".to_owned(),
        |value| format!("실제 보유 수량은 {} {symbol}이고", quantity(value, false)),
    );
    let second = bought.map_or_else(
        || "AI가 산 수량은 확인하지 못했습니다".to_owned(),
        |value| format!("AI가 산 수량은 {} {symbol}입니다", quantity(value, false)),
    );
    out.sentences.push(format!("{first} {second}"));
    if let Some(value) = account {
        out.push(
            Kind::AccountHoldingQuantity,
            "실제 보유 수량",
            value,
            symbol,
        );
    }
    if let Some(value) = bought {
        out.push(Kind::StrategyBoughtQuantity, "AI가 산 수량", value, symbol);
    }
}

fn sign(value: Decimal, signed: bool) -> &'static str {
    match (signed, value.cmp(&Decimal::ZERO)) {
        (true, std::cmp::Ordering::Greater) => "+",
        (_, std::cmp::Ordering::Less) => "-",
        _ => "",
    }
}

/// Whole won with thousands separators, as the readiness cells print it.
fn krw(value: Decimal, signed: bool) -> String {
    let rounded = value
        .abs()
        .round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero);
    format!(
        "{}{}원",
        sign(value, signed),
        group_numeric_text(&rounded.to_string())
    )
}

fn quantity(value: Decimal, signed: bool) -> String {
    format!("{}{}", sign(value, signed), value.abs().normalize())
}
