//! Bounded recursive-descent parser from tokens to numeric, boolean and target
//! expressions.

use super::MAX_RECURSION_DEPTH;
use super::lexer::{Token, tokenize};
use backcraft_contracts::{
    BoolExpr, CompareOp, LabError, NumericExpr, PolicyTarget, PositionState,
};
use std::collections::BTreeSet;

// ============================================================================
// Bounded recursive-descent parser
// ============================================================================

pub(super) fn parse_target_expression(
    input: &str,
    indicators: &BTreeSet<String>,
    states: &BTreeSet<String>,
    context: &str,
) -> Result<PolicyTarget, LabError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(LabError::InvalidConfig(format!(
            "{context}: target expression must not be empty"
        )));
    }
    if trimmed.eq_ignore_ascii_case("hold") {
        return Ok(PolicyTarget::Hold);
    }
    let value = parse_numeric_expression(trimmed, indicators, states, context)?;
    Ok(PolicyTarget::Weight { value })
}

pub(super) fn parse_numeric_expression(
    input: &str,
    indicators: &BTreeSet<String>,
    states: &BTreeSet<String>,
    context: &str,
) -> Result<NumericExpr, LabError> {
    let tokens = tokenize(input, context)?;
    let mut parser = ExprParser {
        tokens: &tokens,
        pos: 0,
        indicators,
        states,
        context,
    };
    let expr = parser.parse_num_expr(1)?;
    parser.expect_eof()?;
    Ok(expr)
}

pub(super) fn parse_bool_expression(
    input: &str,
    indicators: &BTreeSet<String>,
    states: &BTreeSet<String>,
    context: &str,
) -> Result<BoolExpr, LabError> {
    let tokens = tokenize(input, context)?;
    let mut parser = ExprParser {
        tokens: &tokens,
        pos: 0,
        indicators,
        states,
        context,
    };
    let expr = parser.parse_bool_expr(1)?;
    parser.expect_eof()?;
    Ok(expr)
}

struct ExprParser<'a> {
    tokens: &'a [Token],
    pos: usize,
    indicators: &'a BTreeSet<String>,
    states: &'a BTreeSet<String>,
    context: &'a str,
}

impl ExprParser<'_> {
    fn check_depth(&self, depth: usize) -> Result<(), LabError> {
        if depth > MAX_RECURSION_DEPTH {
            return Err(LabError::ResourceLimit(format!(
                "{}: expression recursion depth exceeds {MAX_RECURSION_DEPTH}",
                self.context
            )));
        }
        Ok(())
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn peek_at(&self, offset: usize) -> Option<&Token> {
        self.tokens.get(self.pos + offset)
    }

    fn advance(&mut self) -> Option<&Token> {
        let token = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(token)
    }

    fn expect_token(&mut self, expected: &Token, label: &str) -> Result<(), LabError> {
        if self.peek() == Some(expected) {
            self.pos += 1;
            Ok(())
        } else {
            Err(LabError::InvalidConfig(format!(
                "{}: expected {label} at token index {}",
                self.context, self.pos
            )))
        }
    }

    fn expect_eof(&self) -> Result<(), LabError> {
        if self.pos == self.tokens.len() {
            Ok(())
        } else {
            Err(LabError::InvalidConfig(format!(
                "{}: unexpected trailing token {:?} at index {}",
                self.context,
                self.tokens.get(self.pos),
                self.pos
            )))
        }
    }

    fn consume_or_op(&mut self) -> bool {
        match self.peek() {
            Some(Token::OrOr) => {
                self.pos += 1;
                true
            }
            Some(Token::Ident(word)) if word.eq_ignore_ascii_case("or") => {
                self.pos += 1;
                true
            }
            _ => false,
        }
    }

    fn consume_and_op(&mut self) -> bool {
        match self.peek() {
            Some(Token::AndAnd) => {
                self.pos += 1;
                true
            }
            Some(Token::Ident(word)) if word.eq_ignore_ascii_case("and") => {
                self.pos += 1;
                true
            }
            _ => false,
        }
    }

    fn consume_not_op(&mut self) -> bool {
        match self.peek() {
            Some(Token::Bang) => {
                self.pos += 1;
                true
            }
            Some(Token::Ident(word)) if word.eq_ignore_ascii_case("not") => {
                self.pos += 1;
                true
            }
            _ => false,
        }
    }

    fn consume_compare_op(&mut self) -> Option<CompareOp> {
        let op = match self.peek()? {
            Token::Gt => CompareOp::Gt,
            Token::Gte => CompareOp::Gte,
            Token::Lt => CompareOp::Lt,
            Token::Lte => CompareOp::Lte,
            Token::EqEq => CompareOp::Eq,
            _ => return None,
        };
        self.pos += 1;
        Some(op)
    }

    fn parse_bool_expr(&mut self, depth: usize) -> Result<BoolExpr, LabError> {
        self.check_depth(depth)?;
        self.parse_bool_or(depth)
    }

    fn parse_bool_or(&mut self, depth: usize) -> Result<BoolExpr, LabError> {
        self.check_depth(depth)?;
        let first = self.parse_bool_and(depth)?;
        if !self.consume_or_op() {
            return Ok(first);
        }
        let mut conditions = Vec::new();
        push_flattened_or(&mut conditions, first);
        loop {
            let next = self.parse_bool_and(depth)?;
            push_flattened_or(&mut conditions, next);
            if !self.consume_or_op() {
                break;
            }
        }
        Ok(BoolExpr::Or { conditions })
    }

    fn parse_bool_and(&mut self, depth: usize) -> Result<BoolExpr, LabError> {
        self.check_depth(depth)?;
        let first = self.parse_bool_not(depth)?;
        if !self.consume_and_op() {
            return Ok(first);
        }
        let mut conditions = Vec::new();
        push_flattened_and(&mut conditions, first);
        loop {
            let next = self.parse_bool_not(depth)?;
            push_flattened_and(&mut conditions, next);
            if !self.consume_and_op() {
                break;
            }
        }
        Ok(BoolExpr::And { conditions })
    }

    fn parse_bool_not(&mut self, depth: usize) -> Result<BoolExpr, LabError> {
        self.check_depth(depth)?;
        if self.consume_not_op() {
            let inner = self.parse_bool_not(depth + 1)?;
            return Ok(BoolExpr::Not {
                condition: Box::new(inner),
            });
        }
        self.parse_bool_primary(depth)
    }

    fn parse_bool_primary(&mut self, depth: usize) -> Result<BoolExpr, LabError> {
        self.check_depth(depth)?;

        if self.peek() == Some(&Token::LParen) && self.is_parenthesized_bool() {
            self.pos += 1;
            let expr = self.parse_bool_expr(depth + 1)?;
            self.expect_token(&Token::RParen, "')'")?;
            return Ok(expr);
        }

        if let Some(Token::Ident(ident)) = self.peek().cloned() {
            let lower = ident.to_ascii_lowercase();
            match lower.as_str() {
                "in_position" | "is_long" => {
                    self.pos += 1;
                    return Ok(BoolExpr::PositionIs {
                        state: PositionState::Long,
                    });
                }
                "is_cash" => {
                    self.pos += 1;
                    return Ok(BoolExpr::PositionIs {
                        state: PositionState::Cash,
                    });
                }
                "position" => {
                    return self.parse_position_predicate();
                }
                "crosses_above" | "cross_above" => {
                    self.pos += 1;
                    let (left, right) = self.parse_two_numeric_args(depth + 1)?;
                    return Ok(BoolExpr::CrossesAbove { left, right });
                }
                "crosses_below" | "cross_below" => {
                    self.pos += 1;
                    let (left, right) = self.parse_two_numeric_args(depth + 1)?;
                    return Ok(BoolExpr::CrossesBelow { left, right });
                }
                _ => {}
            }
        }

        let left = self.parse_num_expr(depth + 1)?;
        let Some(comparison) = self.consume_compare_op() else {
            return Err(LabError::InvalidConfig(format!(
                "{}: expected comparison operator (>, >=, <, <=, ==) at token index {}",
                self.context, self.pos
            )));
        };
        let right = self.parse_num_expr(depth + 1)?;
        Ok(BoolExpr::Compare {
            comparison,
            left,
            right,
        })
    }

    fn parse_position_predicate(&mut self) -> Result<BoolExpr, LabError> {
        self.pos += 1; // consume `position`
        self.expect_token(&Token::EqEq, "'==' after 'position'")?;
        let Some(Token::Ident(state_ident)) = self.advance().cloned() else {
            return Err(LabError::InvalidConfig(format!(
                "{}: expected LONG or CASH after 'position =='",
                self.context
            )));
        };
        let state = match state_ident.to_ascii_uppercase().as_str() {
            "LONG" => PositionState::Long,
            "CASH" => PositionState::Cash,
            other => {
                return Err(LabError::InvalidConfig(format!(
                    "{}: unsupported position state '{other}' (expected LONG or CASH)",
                    self.context
                )));
            }
        };
        Ok(BoolExpr::PositionIs { state })
    }

    /// Determine in O(n) without backtracking whether the `(...)` group starting
    /// at `self.pos` is a parenthesized boolean expression (as opposed to a
    /// parenthesized numeric expression forming the LHS of a comparison).
    fn is_parenthesized_bool(&self) -> bool {
        let Some(close_idx) = matching_rparen(self.tokens, self.pos) else {
            return false;
        };
        let mut start = self.pos + 1;
        let mut end = close_idx;
        while start < end
            && self.tokens.get(start) == Some(&Token::LParen)
            && matching_rparen(self.tokens, start) == Some(end - 1)
        {
            start += 1;
            end -= 1;
        }
        let mut paren_depth = 0_usize;
        for token in &self.tokens[start..end] {
            match token {
                Token::LParen => paren_depth += 1,
                Token::RParen => paren_depth = paren_depth.saturating_sub(1),
                _ if paren_depth == 0 && is_top_level_bool_token(token) => return true,
                _ => {}
            }
        }
        false
    }

    fn parse_num_expr(&mut self, depth: usize) -> Result<NumericExpr, LabError> {
        self.check_depth(depth)?;
        self.parse_add_expr(depth)
    }

    fn parse_add_expr(&mut self, depth: usize) -> Result<NumericExpr, LabError> {
        self.check_depth(depth)?;
        let mut expr = self.parse_mul_expr(depth)?;
        while let Some(token) = self.peek() {
            match token {
                Token::Plus => {
                    self.pos += 1;
                    let right = self.parse_mul_expr(depth)?;
                    expr = NumericExpr::Add {
                        left: Box::new(expr),
                        right: Box::new(right),
                    };
                }
                Token::Minus => {
                    self.pos += 1;
                    let right = self.parse_mul_expr(depth)?;
                    expr = NumericExpr::Sub {
                        left: Box::new(expr),
                        right: Box::new(right),
                    };
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_mul_expr(&mut self, depth: usize) -> Result<NumericExpr, LabError> {
        self.check_depth(depth)?;
        let mut expr = self.parse_unary_expr(depth)?;
        while let Some(token) = self.peek() {
            match token {
                Token::Star => {
                    self.pos += 1;
                    let right = self.parse_unary_expr(depth)?;
                    expr = NumericExpr::Mul {
                        left: Box::new(expr),
                        right: Box::new(right),
                    };
                }
                Token::Slash => {
                    self.pos += 1;
                    let right = self.parse_unary_expr(depth)?;
                    expr = NumericExpr::Div {
                        left: Box::new(expr),
                        right: Box::new(right),
                    };
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_unary_expr(&mut self, depth: usize) -> Result<NumericExpr, LabError> {
        self.check_depth(depth)?;
        match self.peek() {
            Some(Token::Minus) => {
                self.pos += 1;
                let inner = self.parse_unary_expr(depth + 1)?;
                match inner {
                    NumericExpr::Constant { value } => {
                        let negated = if value == 0.0 { 0.0 } else { -value };
                        Ok(NumericExpr::Constant { value: negated })
                    }
                    other => Ok(NumericExpr::Sub {
                        left: Box::new(NumericExpr::Constant { value: 0.0 }),
                        right: Box::new(other),
                    }),
                }
            }
            Some(Token::Plus) => {
                self.pos += 1;
                self.parse_unary_expr(depth + 1)
            }
            _ => self.parse_primary_num(depth),
        }
    }

    fn parse_primary_num(&mut self, depth: usize) -> Result<NumericExpr, LabError> {
        self.check_depth(depth)?;
        match self.peek().cloned() {
            Some(Token::Number(value)) => {
                self.pos += 1;
                Ok(NumericExpr::Constant { value })
            }
            Some(Token::LParen) => {
                self.pos += 1;
                let expr = self.parse_num_expr(depth + 1)?;
                self.expect_token(&Token::RParen, "')'")?;
                Ok(expr)
            }
            Some(Token::Ident(ident)) => {
                if self.peek_at(1) == Some(&Token::LParen) {
                    self.pos += 1;
                    self.parse_numeric_call(&ident, depth + 1)
                } else {
                    self.pos += 1;
                    self.resolve_numeric_identifier(&ident)
                }
            }
            other => Err(LabError::InvalidConfig(format!(
                "{}: expected numeric operand, found {:?} at token index {}",
                self.context, other, self.pos
            ))),
        }
    }

    fn parse_numeric_call(&mut self, name: &str, depth: usize) -> Result<NumericExpr, LabError> {
        self.check_depth(depth)?;
        match name.to_ascii_lowercase().as_str() {
            "min" => {
                let (left, right) = self.parse_two_numeric_args(depth)?;
                Ok(NumericExpr::Min {
                    left: Box::new(left),
                    right: Box::new(right),
                })
            }
            "max" => {
                let (left, right) = self.parse_two_numeric_args(depth)?;
                Ok(NumericExpr::Max {
                    left: Box::new(left),
                    right: Box::new(right),
                })
            }
            "abs" => {
                self.expect_token(&Token::LParen, "'('")?;
                let value = self.parse_num_expr(depth)?;
                self.expect_token(&Token::RParen, "')'")?;
                Ok(NumericExpr::Abs {
                    value: Box::new(value),
                })
            }
            "clamp" => {
                self.expect_token(&Token::LParen, "'('")?;
                let value = self.parse_num_expr(depth)?;
                self.expect_token(&Token::Comma, "','")?;
                let min = self.parse_num_expr(depth)?;
                self.expect_token(&Token::Comma, "','")?;
                let max = self.parse_num_expr(depth)?;
                self.expect_token(&Token::RParen, "')'")?;
                Ok(NumericExpr::Clamp {
                    value: Box::new(value),
                    min: Box::new(min),
                    max: Box::new(max),
                })
            }
            "if" => {
                self.expect_token(&Token::LParen, "'('")?;
                let condition = self.parse_bool_expr(depth)?;
                self.expect_token(&Token::Comma, "','")?;
                let then_value = self.parse_num_expr(depth)?;
                self.expect_token(&Token::Comma, "','")?;
                let else_value = self.parse_num_expr(depth)?;
                self.expect_token(&Token::RParen, "')'")?;
                Ok(NumericExpr::If {
                    condition: Box::new(condition),
                    then_value: Box::new(then_value),
                    else_value: Box::new(else_value),
                })
            }
            _ => Err(LabError::InvalidConfig(format!(
                "{}: unknown numeric function '{name}'",
                self.context
            ))),
        }
    }

    fn parse_two_numeric_args(
        &mut self,
        depth: usize,
    ) -> Result<(NumericExpr, NumericExpr), LabError> {
        self.expect_token(&Token::LParen, "'('")?;
        let left = self.parse_num_expr(depth)?;
        self.expect_token(&Token::Comma, "','")?;
        let right = self.parse_num_expr(depth)?;
        self.expect_token(&Token::RParen, "')'")?;
        Ok((left, right))
    }

    fn resolve_numeric_identifier(&self, ident: &str) -> Result<NumericExpr, LabError> {
        if self.indicators.contains(ident) {
            return Ok(NumericExpr::Indicator {
                id: ident.to_owned(),
            });
        }
        if self.states.contains(ident) {
            return Ok(NumericExpr::State {
                id: ident.to_owned(),
            });
        }
        if let Some(builtin) = parse_builtin_numeric_operand(&ident.to_ascii_lowercase()) {
            return Ok(builtin);
        }
        Err(LabError::InvalidConfig(format!(
            "{}: unknown identifier '{ident}' (declare it in indicators/states or use a supported built-in operand)",
            self.context
        )))
    }
}

fn matching_rparen(tokens: &[Token], open_pos: usize) -> Option<usize> {
    if tokens.get(open_pos) != Some(&Token::LParen) {
        return None;
    }
    let mut depth = 0_usize;
    for (idx, token) in tokens.iter().enumerate().skip(open_pos) {
        match token {
            Token::LParen => depth += 1,
            Token::RParen => {
                depth -= 1;
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

fn is_top_level_bool_token(token: &Token) -> bool {
    match token {
        Token::Gt
        | Token::Gte
        | Token::Lt
        | Token::Lte
        | Token::EqEq
        | Token::AndAnd
        | Token::OrOr
        | Token::Bang => true,
        Token::Ident(word) => matches!(
            word.to_ascii_lowercase().as_str(),
            "and"
                | "or"
                | "not"
                | "position"
                | "in_position"
                | "is_long"
                | "is_cash"
                | "crosses_above"
                | "cross_above"
                | "crosses_below"
                | "cross_below"
        ),
        _ => false,
    }
}

fn push_flattened_and(target: &mut Vec<BoolExpr>, expr: BoolExpr) {
    match expr {
        BoolExpr::And { conditions } => target.extend(conditions),
        other => target.push(other),
    }
}

fn push_flattened_or(target: &mut Vec<BoolExpr>, expr: BoolExpr) {
    match expr {
        BoolExpr::Or { conditions } => target.extend(conditions),
        other => target.push(other),
    }
}

pub(super) fn parse_builtin_numeric_operand(lower: &str) -> Option<NumericExpr> {
    match lower {
        "actual_weight" => Some(NumericExpr::ActualWeight),
        "actual_qty" => Some(NumericExpr::ActualQty),
        "held_bars" => Some(NumericExpr::HeldBars),
        "held_seconds" => Some(NumericExpr::HeldSeconds),
        "entry_price" => Some(NumericExpr::EntryPrice),
        "unrealized_return_bps" => Some(NumericExpr::UnrealizedReturnBps),
        "trailing_drawdown_bps" => Some(NumericExpr::TrailingDrawdownBps),
        "avg_entry_price" => Some(NumericExpr::AvgEntryPrice),
        "avg_cost_price" => Some(NumericExpr::AvgCostPrice),
        "cost_basis_krw" => Some(NumericExpr::CostBasisKrw),
        "allocated_entry_fee_krw" => Some(NumericExpr::AllocatedEntryFeeKrw),
        "total_cost_basis_krw" => Some(NumericExpr::TotalCostBasisKrw),
        "cost_return_bps" => Some(NumericExpr::CostReturnBps),
        "gross_unrealized_pnl_krw" => Some(NumericExpr::GrossUnrealizedPnlKrw),
        "net_unrealized_pnl_krw" => Some(NumericExpr::NetUnrealizedPnlKrw),
        "net_unrealized_return_bps" => Some(NumericExpr::NetUnrealizedReturnBps),
        "liquidation_net_pnl_krw" => Some(NumericExpr::LiquidationNetPnlKrw),
        "liquidation_net_return_bps" => Some(NumericExpr::LiquidationNetReturnBps),
        "round_trip_cost_krw" => Some(NumericExpr::RoundTripCostKrw),
        "round_trip_cost_bps" => Some(NumericExpr::RoundTripCostBps),
        "episode_peak_close" => Some(NumericExpr::EpisodePeakClose),
        "episode_trough_close" => Some(NumericExpr::EpisodeTroughClose),
        "peak_cost_return_bps" => Some(NumericExpr::PeakCostReturnBps),
        "cost_trailing_drawdown_bps" => Some(NumericExpr::CostTrailingDrawdownBps),
        "peak_liquidation_net_pnl_krw" => Some(NumericExpr::PeakLiquidationNetPnlKrw),
        "peak_liquidation_return_bps" => Some(NumericExpr::PeakLiquidationReturnBps),
        "bar_range_bps" => Some(NumericExpr::BarRangeBps),
        "bar_body_bps" => Some(NumericExpr::BarBodyBps),
        "close_location" => Some(NumericExpr::CloseLocation),
        "episode_fill_count" => Some(NumericExpr::EpisodeFillCount),
        "last_fill_price" => Some(NumericExpr::LastFillPrice),
        "seconds_since_last_fill" => Some(NumericExpr::SecondsSinceLastFill),
        "move_since_last_fill_bps" => Some(NumericExpr::MoveSinceLastFillBps),
        "utc_hour" => Some(NumericExpr::UtcHour),
        "utc_minute" => Some(NumericExpr::UtcMinute),
        _ => None,
    }
}
