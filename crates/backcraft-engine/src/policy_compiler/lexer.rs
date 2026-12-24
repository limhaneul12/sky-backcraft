//! Bounded expression tokenizer for the compact policy DSL.

use super::{MAX_EXPRESSION_BYTES, MAX_EXPRESSION_TOKENS};
use backcraft_contracts::LabError;

// ============================================================================
// Expression tokenizer
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Token {
    Number(f64),
    Ident(String),
    LParen,
    RParen,
    Comma,
    Plus,
    Minus,
    Star,
    Slash,
    Gt,
    Gte,
    Lt,
    Lte,
    EqEq,
    AndAnd,
    OrOr,
    Bang,
}

pub(super) fn tokenize(input: &str, context: &str) -> Result<Vec<Token>, LabError> {
    if input.len() > MAX_EXPRESSION_BYTES {
        return Err(LabError::ResourceLimit(format!(
            "{context}: expression exceeds {MAX_EXPRESSION_BYTES} bytes"
        )));
    }
    let bytes = input.as_bytes();
    let mut idx = 0_usize;
    let mut tokens = Vec::new();

    while idx < bytes.len() {
        let byte = bytes[idx];
        if byte.is_ascii_whitespace() {
            idx += 1;
            continue;
        }
        let next = bytes.get(idx + 1).copied();
        let token = match (byte, next) {
            (b'(', _) => {
                idx += 1;
                Token::LParen
            }
            (b')', _) => {
                idx += 1;
                Token::RParen
            }
            (b',', _) => {
                idx += 1;
                Token::Comma
            }
            (b'+', _) => {
                idx += 1;
                Token::Plus
            }
            (b'-', _) => {
                idx += 1;
                Token::Minus
            }
            (b'*', _) => {
                idx += 1;
                Token::Star
            }
            (b'/', _) => {
                idx += 1;
                Token::Slash
            }
            (b'>', Some(b'=')) => {
                idx += 2;
                Token::Gte
            }
            (b'>', _) => {
                idx += 1;
                Token::Gt
            }
            (b'<', Some(b'=')) => {
                idx += 2;
                Token::Lte
            }
            (b'<', _) => {
                idx += 1;
                Token::Lt
            }
            (b'=', Some(b'=')) => {
                idx += 2;
                Token::EqEq
            }
            (b'&', Some(b'&')) => {
                idx += 2;
                Token::AndAnd
            }
            (b'|', Some(b'|')) => {
                idx += 2;
                Token::OrOr
            }
            (b'!', _) => {
                idx += 1;
                Token::Bang
            }
            (b, _) if b.is_ascii_digit() => lex_number(input, &mut idx, context)?,
            (b, _) if b.is_ascii_alphabetic() || b == b'_' => lex_ident(input, &mut idx),
            _ => {
                return Err(LabError::InvalidConfig(format!(
                    "{context}: unexpected character '{}' at byte {idx}",
                    input[idx..].chars().next().unwrap_or('?')
                )));
            }
        };

        tokens.push(token);
        if tokens.len() > MAX_EXPRESSION_TOKENS {
            return Err(LabError::ResourceLimit(format!(
                "{context}: expression exceeds {MAX_EXPRESSION_TOKENS} tokens"
            )));
        }
    }

    if tokens.is_empty() {
        return Err(LabError::InvalidConfig(format!(
            "{context}: expression must not be empty"
        )));
    }
    Ok(tokens)
}

fn lex_number(input: &str, idx: &mut usize, context: &str) -> Result<Token, LabError> {
    let bytes = input.as_bytes();
    let start = *idx;
    while *idx < bytes.len() && bytes[*idx].is_ascii_digit() {
        *idx += 1;
    }
    if *idx < bytes.len() && bytes[*idx] == b'.' {
        *idx += 1;
        let frac_start = *idx;
        while *idx < bytes.len() && bytes[*idx].is_ascii_digit() {
            *idx += 1;
        }
        if *idx == frac_start {
            return Err(LabError::InvalidConfig(format!(
                "{context}: malformed decimal literal '{}'",
                &input[start..*idx]
            )));
        }
    }
    if *idx < bytes.len() && matches!(bytes[*idx], b'e' | b'E') {
        *idx += 1;
        if *idx < bytes.len() && matches!(bytes[*idx], b'+' | b'-') {
            *idx += 1;
        }
        let exp_start = *idx;
        while *idx < bytes.len() && bytes[*idx].is_ascii_digit() {
            *idx += 1;
        }
        if *idx == exp_start {
            return Err(LabError::InvalidConfig(format!(
                "{context}: malformed exponent in numeric literal '{}'",
                &input[start..*idx]
            )));
        }
    }
    if *idx < bytes.len()
        && (bytes[*idx].is_ascii_alphabetic() || bytes[*idx] == b'_' || bytes[*idx] == b'.')
    {
        return Err(LabError::InvalidConfig(format!(
            "{context}: invalid numeric literal starting at '{}'",
            &input[start..=*idx]
        )));
    }
    let slice = &input[start..*idx];
    let value = slice.parse::<f64>().map_err(|_| {
        LabError::InvalidConfig(format!("{context}: invalid numeric literal '{slice}'"))
    })?;
    if !value.is_finite() {
        return Err(LabError::InvalidConfig(format!(
            "{context}: numeric literal '{slice}' must be finite"
        )));
    }
    Ok(Token::Number(value))
}

fn lex_ident(input: &str, idx: &mut usize) -> Token {
    let bytes = input.as_bytes();
    let start = *idx;
    while *idx < bytes.len() && (bytes[*idx].is_ascii_alphanumeric() || bytes[*idx] == b'_') {
        *idx += 1;
    }
    Token::Ident(input[start..*idx].to_owned())
}
