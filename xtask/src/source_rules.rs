//! Source-tree structural checks run by `cargo xtask rules`.
//!
//! These checks are properties of the workspace members' source files, so they
//! run the same way with or without the private Harness bundle.

use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};

/// Governing rule ids for the bounded-channel check (realtime RT-BP-001 and
/// async 04 "Unbounded channels"): every production queue needs a finite capacity.
const BOUNDED_CHANNEL_RULE: &str = "RT-BP-001, async 04";

/// Constructor that asserts provider-absence spans were verified against their
/// stored raw witnesses. It only checks span geometry, so the assertion is only
/// sound in the code that performs that verification.
const TRUSTED_COVERAGE_CONSTRUCTOR: &str = "trust_storage_verified_spans";

/// Production source files, relative to the workspace root, that verify stored
/// provider witnesses and may therefore call `TRUSTED_COVERAGE_CONSTRUCTOR`.
/// Repoint when storage becomes its own crate.
const TRUSTED_COVERAGE_CALLERS: &[&str] = &[
    "crates/lab/src/storage/paper_store/provider_recovery.rs",
    "crates/lab/src/storage/automation_store/candle_gap.rs",
];

/// Fails when production sources of the given workspace members construct an
/// unbounded channel. Test code (see `is_test_path` and `#[cfg(test)]`
/// modules) is exempt.
pub(crate) fn verify_bounded_channels(root: &Path, member_roots: &[PathBuf]) -> Result<(), String> {
    let violations = production_scans(member_roots)?
        .iter()
        .flat_map(|(path, scan)| {
            let display = display_path(root, path);
            scan.unbounded_channels
                .iter()
                .map(move |(line, form)| format!("{display}:{line}: `{form}`"))
        })
        .collect::<Vec<_>>();
    if violations.is_empty() {
        return Ok(());
    }
    Err(format!(
        "unbounded channel construction in production source ({BOUNDED_CHANNEL_RULE}: \
         every production queue needs an explicit finite capacity):\n  {}\n\
         Use a bounded channel. Test-only code belongs in a `#[cfg(test)] mod` block \
         or a `tests.rs` / `*_tests.rs` sibling; other `#[cfg(test)]` items are \
         treated as production by this check.",
        violations.join("\n  ")
    ))
}

/// Fails when a file in `TRUSTED_COVERAGE_CALLERS` is missing, or when
/// production sources outside it name the trusted provider-coverage
/// constructor. Test code is exempt, as above.
pub(crate) fn verify_trusted_coverage_callers(
    root: &Path,
    member_roots: &[PathBuf],
) -> Result<(), String> {
    verify_constructor_callers(root, member_roots, TRUSTED_COVERAGE_CALLERS)
}

fn verify_constructor_callers(
    root: &Path,
    member_roots: &[PathBuf],
    allowed: &[&str],
) -> Result<(), String> {
    let missing = allowed
        .iter()
        .filter(|caller| !root.join(caller).is_file())
        .copied()
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(format!(
            "trusted provider-coverage allow list names files that do not exist:\n  {}\n\
             Repoint `TRUSTED_COVERAGE_CALLERS` to the files that verify provider witnesses.",
            missing.join("\n  ")
        ));
    }
    let violations = production_scans(member_roots)?
        .iter()
        .filter(|(path, _)| {
            let relative = path.strip_prefix(root).unwrap_or(path);
            !allowed.iter().any(|caller| relative.starts_with(caller))
        })
        .flat_map(|(path, scan)| {
            let display = display_path(root, path);
            scan.trusted_coverage_uses
                .iter()
                .map(move |line| format!("{display}:{line}"))
        })
        .collect::<Vec<_>>();
    if violations.is_empty() {
        return Ok(());
    }
    Err(format!(
        "trusted provider-coverage constructor used outside the storage code that \
         verifies provider witnesses:\n  {}\n\
         `VerifiedProviderCoverage::{TRUSTED_COVERAGE_CONSTRUCTOR}` may only be called \
         from {}. Narrow coverage you were given with `restricted_to` instead; test \
         code is exempt.",
        violations.join("\n  "),
        allowed.join(", ")
    ))
}

/// Production sources of the given members with their scans: files that are
/// neither test files by location nor owned by a top-level
/// `#[cfg(test)] mod name;` declaration.
fn production_scans(member_roots: &[PathBuf]) -> Result<Vec<(PathBuf, SourceScan)>, String> {
    let mut scans = Vec::new();
    for member_root in member_roots {
        for path in rust_sources(member_root)? {
            let source = fs::read(&path)
                .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
            let relative = path.strip_prefix(member_root).unwrap_or(&path);
            let is_test_file = is_test_path(relative);
            let scan = scan_source(&path, &source)?;
            scans.push((path, is_test_file, scan));
        }
    }

    let test_roots = scans
        .iter()
        .flat_map(|(_, _, scan)| scan.test_module_roots.iter().cloned())
        .collect::<Vec<_>>();
    Ok(scans
        .into_iter()
        .filter(|(path, is_test_file, _)| {
            !is_test_file
                && !test_roots
                    .iter()
                    .any(|test_root| path.starts_with(test_root))
        })
        .map(|(path, _, scan)| (path, scan))
        .collect())
}

fn display_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

/// Test code by location: a `tests.rs` or `*_tests.rs` file, or any file below
/// a `tests` directory, relative to the workspace member root.
fn is_test_path(relative: &Path) -> bool {
    let named_test_file = relative
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "tests.rs" || name.ends_with("_tests.rs"));
    let below_tests_directory = relative
        .parent()
        .is_some_and(|parent| parent.components().any(|part| part.as_os_str() == "tests"));
    named_test_file || below_tests_directory
}

/// Every `.rs` file below `root`, skipping build output and hidden directories.
fn rust_sources(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut pending = vec![root.to_path_buf()];
    let mut sources = Vec::new();
    while let Some(directory) = pending.pop() {
        let entries = fs::read_dir(&directory)
            .map_err(|error| format!("failed to list {}: {error}", directory.display()))?;
        for entry in entries {
            let entry = entry
                .map_err(|error| format!("failed to list {}: {error}", directory.display()))?;
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|error| format!("failed to inspect {}: {error}", path.display()))?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if file_type.is_dir() {
                if name != "target" && !name.starts_with('.') {
                    pending.push(path);
                }
            } else if file_type.is_file() && name.ends_with(".rs") {
                sources.push(path);
            }
        }
    }
    sources.sort();
    Ok(sources)
}

#[derive(Debug, Default, Eq, PartialEq)]
struct SourceScan {
    /// `(line, form)` of unbounded constructors outside inline `#[cfg(test)]` modules.
    unbounded_channels: Vec<(usize, &'static str)>,
    /// Lines naming the trusted coverage constructor, other than its definition,
    /// outside inline `#[cfg(test)]` modules.
    trusted_coverage_uses: Vec<usize>,
    /// Files and directories owned by a top-level `#[cfg(test)] mod name;`.
    test_module_roots: Vec<PathBuf>,
}

fn scan_source(path: &Path, source: &[u8]) -> Result<SourceScan, String> {
    let code = mask_non_code(source).map_err(|reason| {
        format!(
            "{}: cannot lex Rust source ({reason}); structural rules fail closed",
            path.display()
        )
    })?;
    let modules = cfg_test_modules(&code, source);
    let unbounded_channels = unbounded_constructors(&code)
        .into_iter()
        .filter(|(offset, _)| !modules.inline.iter().any(|region| region.contains(offset)))
        .map(|(offset, form)| (line_of(source, offset), form))
        .collect();
    let trusted_coverage_uses = identifier_uses(&code, TRUSTED_COVERAGE_CONSTRUCTOR)
        .into_iter()
        .filter(|offset| !modules.inline.iter().any(|region| region.contains(offset)))
        .map(|offset| line_of(source, offset))
        .collect();
    let test_module_roots = modules
        .out_of_line
        .iter()
        .flat_map(|declaration| declaration.roots(path))
        .collect();
    Ok(SourceScan {
        unbounded_channels,
        trusted_coverage_uses,
        test_module_roots,
    })
}

fn line_of(source: &[u8], offset: usize) -> usize {
    source[..offset].split(|&byte| byte == b'\n').count()
}

fn is_identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

fn starts_identifier(code: &[u8], index: usize) -> bool {
    index == 0 || !is_identifier_byte(code[index - 1])
}

/// Copy of `source` where comments and the contents of string, byte-string,
/// raw-string and char literals are replaced by spaces (newlines kept), so
/// byte offsets and line numbers stay aligned with the original.
fn mask_non_code(source: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut code = source.to_vec();
    let mut index = 0;
    while index < source.len() {
        let byte = source[index];
        let next = source.get(index + 1).copied();
        let end = if byte == b'/' && next == Some(b'/') {
            source[index..]
                .iter()
                .position(|&byte| byte == b'\n')
                .map_or(source.len(), |offset| index + offset)
        } else if byte == b'/' && next == Some(b'*') {
            block_comment_end(source, index).ok_or("unterminated block comment")?
        } else if byte == b'"' {
            quoted_end(source, index).ok_or("unterminated string literal")?
        } else if byte == b'\'' {
            if let Some(end) = char_literal_end(source, index) {
                end
            } else {
                index += 1;
                continue;
            }
        } else if is_identifier_byte(byte) {
            if starts_identifier(source, index)
                && let Some(quote) = raw_string_quote(source, index)
            {
                raw_string_end(source, index, quote).ok_or("unterminated raw string literal")?
            } else {
                index = source[index..]
                    .iter()
                    .position(|&byte| !is_identifier_byte(byte))
                    .map_or(source.len(), |offset| index + offset);
                continue;
            }
        } else {
            index += 1;
            continue;
        };
        for byte in &mut code[index..end] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
        index = end;
    }
    Ok(code)
}

fn block_comment_end(source: &[u8], start: usize) -> Option<usize> {
    let mut depth = 0_usize;
    let mut index = start;
    while index + 1 < source.len() {
        match (source[index], source[index + 1]) {
            (b'/', b'*') => {
                depth += 1;
                index += 2;
            }
            (b'*', b'/') => {
                depth -= 1;
                index += 2;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => index += 1,
        }
    }
    None
}

fn quoted_end(source: &[u8], start: usize) -> Option<usize> {
    let mut index = start + 1;
    while index < source.len() {
        match source[index] {
            b'\\' => index += 2,
            b'"' => return Some(index + 1),
            _ => index += 1,
        }
    }
    None
}

/// End of a char/byte literal starting at `'`, or `None` for a lifetime or label.
fn char_literal_end(source: &[u8], start: usize) -> Option<usize> {
    let first = *source.get(start + 1)?;
    if first == b'\\' {
        let closing = source
            .get(start + 3..)?
            .iter()
            .position(|&byte| byte == b'\'')?;
        return Some(start + 3 + closing + 1);
    }
    let width = match first {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        _ => 4,
    };
    (source.get(start + 1 + width) == Some(&b'\'')).then_some(start + 2 + width)
}

/// Index of the opening quote when a raw (byte/C) string starts at `start`.
fn raw_string_quote(source: &[u8], start: usize) -> Option<usize> {
    let after_prefix = match (source[start], source.get(start + 1)) {
        (b'r', _) => start + 1,
        (b'b' | b'c', Some(b'r')) => start + 2,
        _ => return None,
    };
    let hashes = source[after_prefix..]
        .iter()
        .take_while(|&&byte| byte == b'#')
        .count();
    (source.get(after_prefix + hashes) == Some(&b'"')).then_some(after_prefix + hashes)
}

fn raw_string_end(source: &[u8], start: usize, quote: usize) -> Option<usize> {
    let hashes = source[start..quote]
        .iter()
        .rev()
        .take_while(|&&byte| byte == b'#')
        .count();
    let mut index = quote + 1;
    while index < source.len() {
        if source[index] == b'"'
            && source
                .get(index + 1..index + 1 + hashes)
                .is_some_and(|tail| tail.iter().all(|&byte| byte == b'#'))
        {
            return Some(index + 1 + hashes);
        }
        index += 1;
    }
    None
}

/// One token of masked code: an identifier, `::`, or a single punctuation byte.
/// Whitespace and newlines separate tokens and are otherwise irrelevant.
#[derive(Clone, Copy, Debug)]
struct Token<'a> {
    offset: usize,
    text: &'a [u8],
}

fn tokenize(code: &[u8]) -> Vec<Token<'_>> {
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < code.len() {
        let start = index;
        if is_identifier_byte(code[index]) {
            while index < code.len() && is_identifier_byte(code[index]) {
                index += 1;
            }
        } else if code[index..].starts_with(b"::") {
            index += 2;
        } else if code[index].is_ascii_whitespace() {
            index += 1;
            continue;
        } else {
            index += 1;
        }
        tokens.push(Token {
            offset: start,
            text: &code[start..index],
        });
    }
    tokens
}

fn token_is(tokens: &[Token<'_>], index: usize, text: &[u8]) -> bool {
    tokens.get(index).is_some_and(|token| token.text == text)
}

/// `(offset, form)` of unbounded channel constructors in masked code: calls to
/// `unbounded_channel`, `path::unbounded` and std's argument-less
/// `mpsc::channel()`, plus `use` items that import one of them (so later bare
/// or aliased calls are covered).
fn unbounded_constructors(code: &[u8]) -> Vec<(usize, &'static str)> {
    let tokens = tokenize(code);
    let mut found = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        let path_segment = index > 0 && token_is(&tokens, index - 1, b"::");
        let form = match token.text {
            b"use" => {
                found.extend(unbounded_imports(&tokens, index + 1));
                None
            }
            b"unbounded_channel" if call_arguments(&tokens, index + 1).is_some() => {
                Some("unbounded_channel")
            }
            b"unbounded" if path_segment && call_arguments(&tokens, index + 1).is_some() => {
                Some("::unbounded")
            }
            b"channel"
                if path_segment
                    && index > 1
                    && token_is(&tokens, index - 2, b"mpsc")
                    && call_arguments(&tokens, index + 1).is_some_and(|range| range.is_empty()) =>
            {
                Some("mpsc::channel()")
            }
            _ => None,
        };
        if let Some(form) = form {
            found.push((token.offset, form));
        }
    }
    found
}

/// Offsets in masked code where the identifier `name` is a whole token, other
/// than in its own `fn name` definition. Calls, paths passed as values and
/// re-exports all count, so a check built on this fails closed.
fn identifier_uses(code: &[u8], name: &str) -> Vec<usize> {
    let tokens = tokenize(code);
    tokens
        .iter()
        .enumerate()
        .filter(|&(index, token)| {
            token.text == name.as_bytes() && !(index > 0 && token_is(&tokens, index - 1, b"fn"))
        })
        .map(|(_, token)| token.offset)
        .collect()
}

/// Token range of the arguments of a call starting at `index`, allowing a turbofish.
fn call_arguments(tokens: &[Token<'_>], index: usize) -> Option<Range<usize>> {
    let mut index = index;
    if token_is(tokens, index, b"::") && token_is(tokens, index + 1, b"<") {
        index = generic_arguments_end(tokens, index + 1)?;
    }
    if !token_is(tokens, index, b"(") {
        return None;
    }
    let mut depth = 0_usize;
    for (close, token) in tokens.iter().enumerate().skip(index) {
        match token.text {
            b"(" => depth += 1,
            b")" => {
                depth -= 1;
                if depth == 0 {
                    return Some(index + 1..close);
                }
            }
            _ => {}
        }
    }
    None
}

/// Index after the `>` closing the generic arguments opened at `open`.
fn generic_arguments_end(tokens: &[Token<'_>], open: usize) -> Option<usize> {
    let mut depth = 0_usize;
    for (index, token) in tokens.iter().enumerate().skip(open) {
        match token.text {
            b"<" => depth += 1,
            b">" if index > 0
                && tokens[index - 1].text == b"-"
                && tokens[index - 1].offset + 1 == token.offset => {}
            b">" => {
                depth -= 1;
                if depth == 0 {
                    return Some(index + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// Imports in the use tree starting at `index` whose leaf is an unbounded
/// constructor: `unbounded`, `unbounded_channel`, or `channel` (or `*`)
/// directly under `std::sync::mpsc`. Aliases and groups are followed.
fn unbounded_imports(tokens: &[Token<'_>], index: usize) -> Vec<(usize, &'static str)> {
    let mut leaves = Vec::new();
    let mut position = index;
    use_tree(tokens, &mut position, &[], &mut leaves);
    leaves
        .into_iter()
        .filter_map(|(path, offset)| {
            let (leaf, parent) = path.split_last()?;
            let std_mpsc = parent == [&b"std"[..], b"sync", b"mpsc"];
            match *leaf {
                b"unbounded_channel" => Some((offset, "use …::unbounded_channel")),
                b"unbounded" => Some((offset, "use …::unbounded")),
                b"channel" | b"*" if std_mpsc => Some((offset, "use std::sync::mpsc::channel")),
                _ => None,
            }
        })
        .collect()
}

/// Flattens one use tree into `(path, offset of the leaf)` pairs.
fn use_tree<'a>(
    tokens: &[Token<'a>],
    position: &mut usize,
    prefix: &[&'a [u8]],
    leaves: &mut Vec<(Vec<&'a [u8]>, usize)>,
) {
    let mut path = prefix.to_vec();
    if token_is(tokens, *position, b"::") {
        *position += 1;
    }
    while let Some(token) = tokens.get(*position) {
        if token.text == b"{" {
            *position += 1;
            while *position < tokens.len() && !token_is(tokens, *position, b"}") {
                use_tree(tokens, position, &path, leaves);
                if token_is(tokens, *position, b",") {
                    *position += 1;
                } else if !token_is(tokens, *position, b"}") {
                    return;
                }
            }
            *position += 1;
            return;
        }
        if token.text != b"*" && !token.text.first().copied().is_some_and(is_identifier_byte) {
            return;
        }
        path.push(token.text);
        *position += 1;
        if token_is(tokens, *position, b"::") {
            *position += 1;
            continue;
        }
        leaves.push((path, token.offset));
        if token_is(tokens, *position, b"as") {
            *position += 2;
        }
        return;
    }
}

fn skip_whitespace(code: &[u8], index: usize) -> usize {
    code[index..]
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .map_or(code.len(), |offset| index + offset)
}

/// Index of the delimiter closing the one at `open`, in masked code.
fn matching_delimiter(code: &[u8], open: usize, opening: u8, closing: u8) -> Option<usize> {
    let mut depth = 0_usize;
    for (index, &byte) in code.iter().enumerate().skip(open) {
        if byte == opening {
            depth += 1;
        } else if byte == closing {
            depth -= 1;
            if depth == 0 {
                return Some(index);
            }
        }
    }
    None
}

#[derive(Debug, Default)]
struct CfgTestModules {
    /// Byte ranges of `#[cfg(test)] mod name { … }` bodies.
    inline: Vec<Range<usize>>,
    /// Top-level `#[cfg(test)] mod name;` declarations.
    out_of_line: Vec<OutOfLineModule>,
}

#[derive(Debug)]
struct OutOfLineModule {
    name: String,
    path_attribute: Option<String>,
}

impl OutOfLineModule {
    /// The module file (and its child directory) the declaration in `file` loads.
    fn roots(&self, file: &Path) -> Vec<PathBuf> {
        let parent = file.parent().unwrap_or_else(|| Path::new(""));
        if let Some(path) = &self.path_attribute {
            return vec![parent.join(path)];
        }
        let is_directory_owner = file
            .file_name()
            .is_some_and(|name| name == "mod.rs" || name == "lib.rs" || name == "main.rs");
        let directory = if is_directory_owner {
            parent.to_path_buf()
        } else {
            parent.join(file.file_stem().unwrap_or_default())
        };
        vec![
            directory.join(format!("{}.rs", self.name)),
            directory.join(&self.name),
        ]
    }
}

/// Modules gated by exactly `#[cfg(test)]`, possibly followed by more outer
/// attributes and a visibility. Other `#[cfg(test)]` items are not recognized,
/// so code inside them is checked as production (fail closed).
fn cfg_test_modules(code: &[u8], source: &[u8]) -> CfgTestModules {
    const MARKER: &[u8] = b"#[cfg(test)]";
    let mut modules = CfgTestModules::default();
    let mut search = 0;
    while let Some(offset) = find(code, MARKER, search) {
        search = offset + MARKER.len();
        let mut index = skip_whitespace(code, search);
        let mut path_attribute = None;
        while code[index..].starts_with(b"#[") {
            let Some(close) = matching_delimiter(code, index + 1, b'[', b']') else {
                return modules;
            };
            if code[index + 2..close].starts_with(b"path") {
                path_attribute = string_literal(&source[index..close]);
            }
            index = skip_whitespace(code, close + 1);
        }
        if code[index..].starts_with(b"pub")
            && !code.get(index + 3).is_some_and(|&b| is_identifier_byte(b))
        {
            index = skip_whitespace(code, index + 3);
            if code.get(index) == Some(&b'(') {
                let Some(close) = matching_delimiter(code, index, b'(', b')') else {
                    return modules;
                };
                index = skip_whitespace(code, close + 1);
            }
        }
        if !code[index..].starts_with(b"mod")
            || !code.get(index + 3).is_some_and(u8::is_ascii_whitespace)
        {
            continue;
        }
        let name_start = skip_whitespace(code, index + 3);
        let name_end = code[name_start..]
            .iter()
            .position(|&byte| !is_identifier_byte(byte))
            .map_or(code.len(), |length| name_start + length);
        let after_name = skip_whitespace(code, name_end);
        match code.get(after_name) {
            Some(b'{') => {
                if let Some(close) = matching_delimiter(code, after_name, b'{', b'}') {
                    modules.inline.push(after_name..close + 1);
                }
            }
            Some(b';') if brace_depth(&code[..offset]) == 0 => {
                modules.out_of_line.push(OutOfLineModule {
                    name: String::from_utf8_lossy(&code[name_start..name_end]).into_owned(),
                    path_attribute,
                });
            }
            _ => {}
        }
    }
    modules
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack
        .get(from..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|offset| from + offset)
}

fn brace_depth(code: &[u8]) -> isize {
    code.iter().fold(0, |depth, &byte| match byte {
        b'{' => depth + 1,
        b'}' => depth - 1,
        _ => depth,
    })
}

fn string_literal(attribute: &[u8]) -> Option<String> {
    let open = attribute.iter().position(|&byte| byte == b'"')?;
    let length = attribute[open + 1..]
        .iter()
        .position(|&byte| byte == b'"')?;
    Some(String::from_utf8_lossy(&attribute[open + 1..open + 1 + length]).into_owned())
}

#[cfg(test)]
mod tests;
