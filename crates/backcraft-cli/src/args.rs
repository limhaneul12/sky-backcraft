//! Command-line option validation and bounded JSON/TOML request input.

use backcraft_cli::contracts::{LabError, ProbeCount};
use std::collections::HashSet;
use std::path::PathBuf;

pub(crate) fn read_config<T: serde::de::DeserializeOwned>(path: &str) -> Result<T, LabError> {
    let file = std::fs::File::open(path)
        .map_err(|error| LabError::InvalidConfig(format!("read configuration: {error}")))?;
    let bytes = read_bounded_configuration(file)?;
    if std::path::Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("toml"))
    {
        let text = std::str::from_utf8(&bytes)
            .map_err(|error| LabError::InvalidConfig(format!("configuration UTF-8: {error}")))?;
        toml::from_str(text)
            .map_err(|error| LabError::InvalidConfig(format!("configuration: {error}")))
    } else {
        serde_json::from_slice(&bytes).map_err(Into::into)
    }
}

/// Shared 256 KiB request bound for configuration files and stdin requests.
pub(crate) fn read_bounded_configuration(reader: impl std::io::Read) -> Result<Vec<u8>, LabError> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    reader
        .take(262_145)
        .read_to_end(&mut bytes)
        .map_err(|error| LabError::InvalidConfig(format!("read configuration: {error}")))?;
    if bytes.len() > 262_144 {
        return Err(LabError::ResourceLimit(
            "configuration exceeds 256 KiB".into(),
        ));
    }
    Ok(bytes)
}

pub(crate) fn data_root(args: &[String]) -> PathBuf {
    PathBuf::from(flag_value(args, "--data-root").unwrap_or_else(|| "data".into()))
}

pub(crate) fn validate_args(
    args: &[String],
    value_flags: &[&str],
    switches: &[&str],
    repeatable_value_flags: &[&str],
) -> Result<(), LabError> {
    let mut seen = HashSet::new();
    let mut index = 0;
    while let Some(argument) = args.get(index) {
        let is_value_flag = value_flags.contains(&argument.as_str());
        let is_repeatable = repeatable_value_flags.contains(&argument.as_str());
        let is_switch = switches.contains(&argument.as_str());

        if !is_value_flag && !is_repeatable && !is_switch {
            return Err(LabError::InvalidConfig(format!(
                "unknown option or positional argument: {argument}"
            )));
        }
        if !is_repeatable && !seen.insert(argument.as_str()) {
            return Err(LabError::InvalidConfig(format!(
                "duplicate option: {argument}"
            )));
        }
        if is_switch {
            index += 1;
            continue;
        }

        let Some(value) = args.get(index + 1) else {
            return Err(LabError::InvalidConfig(format!(
                "missing value for {argument}"
            )));
        };
        if value.starts_with("--") {
            return Err(LabError::InvalidConfig(format!(
                "missing value for {argument}"
            )));
        }
        index += 2;
    }
    Ok(())
}

pub(crate) fn flag_value(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|argument| argument == name)
        .and_then(|index| args.get(index + 1))
        .cloned()
}

pub(crate) fn flag_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|argument| argument == name)
}

/// Upbit candle `count` accepts 1..=200; the probe requests one extra wire
/// candle for the completed-only filter, so callers get 1..=199.
pub(crate) fn parse_count(args: &[String]) -> Result<ProbeCount, LabError> {
    let count = match flag_value(args, "--count") {
        Some(raw) => raw
            .parse::<u32>()
            .map_err(|error| LabError::InvalidConfig(format!("--count: {error}")))?,
        None => return Ok(ProbeCount::default()),
    };
    ProbeCount::try_from(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::strings;

    #[test]
    fn cli_rejects_malformed_options_and_only_repeats_allow_host() {
        let malformed = [
            strings(&["--out"]),
            strings(&["--out", "one", "--out", "two"]),
            strings(&["--unknown"]),
            strings(&["stray"]),
        ];
        for args in &malformed {
            assert!(validate_args(args, &["--out"], &[], &[]).is_err());
        }

        let hosts = strings(&["--allow-host", "one", "--allow-host", "two"]);
        assert!(validate_args(&hosts, &[], &[], &["--allow-host"]).is_ok());
    }
}
