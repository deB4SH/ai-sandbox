use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};

/// One entry of a secrets file: an environment variable name and its value.
#[derive(Debug, PartialEq, Eq)]
pub struct Secret {
    pub name: String,
    pub value: String,
}

/// Parse dotenv-style secrets-file content.
///
/// Accepted per line: `KEY=VALUE`, optionally prefixed with `export ` and
/// with the value optionally wrapped in matching single or double quotes.
/// Blank lines and `#` comments are skipped; trailing CRs (CRLF files) and
/// leading indentation are tolerated. Anything else is an error carrying the
/// 1-based line number so users can fix the file immediately.
pub fn parse(content: &str) -> Result<Vec<Secret>> {
    let mut secrets = Vec::new();
    for (idx, raw) in content.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((name, value)) = line.split_once('=') else {
            bail!("line {}: expected KEY=VALUE, got {:?}", idx + 1, line);
        };
        let name = name.trim();
        if !is_valid_env_name(name) {
            bail!(
                "line {}: invalid environment variable name {:?}",
                idx + 1,
                name
            );
        }
        secrets.push(Secret {
            name: name.to_string(),
            value: unquote(value.trim()),
        });
    }
    Ok(secrets)
}

fn is_valid_env_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Strip one layer of matching surrounding quotes; a lone or mismatched
/// quote character is kept verbatim.
fn unquote(value: &str) -> String {
    let bytes = value.as_bytes();
    if bytes.len() >= 2 {
        let (first, last) = (bytes[0], bytes[bytes.len() - 1]);
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return value[1..value.len() - 1].to_string();
        }
    }
    value.to_string()
}

/// Read and parse a secrets file; errors name the file and the offending line.
pub fn load(path: &Path) -> Result<Vec<Secret>> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("failed to read secrets file {}", path.display()))?;
    parse(&content).with_context(|| format!("in secrets file {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_handles_common_dotenv_forms() {
        let content = "\
# a comment
MY_KEY=value

  export QUOTED=\"hello world\"
SINGLE='raw $value'
EMPTY=
TRAILING_CR=win\r
";
        assert_eq!(
            parse(content).expect("parse"),
            vec![
                Secret {
                    name: "MY_KEY".into(),
                    value: "value".into()
                },
                Secret {
                    name: "QUOTED".into(),
                    value: "hello world".into()
                },
                Secret {
                    name: "SINGLE".into(),
                    value: "raw $value".into()
                },
                Secret {
                    name: "EMPTY".into(),
                    value: String::new()
                },
                Secret {
                    name: "TRAILING_CR".into(),
                    value: "win".into()
                },
            ]
        );
    }

    #[test]
    fn parse_reports_bad_lines_with_numbers() {
        let err = parse("OK=1\nthis is not an assignment\n").unwrap_err();
        assert!(err.to_string().contains("line 2"), "{err}");

        let err = parse("OK=1\n9LINES=bad\n").unwrap_err();
        assert!(err.to_string().contains("line 2"), "{err}");

        let err = parse("WITH-DASH=bad\n").unwrap_err();
        assert!(err.to_string().contains("line 1"), "{err}");
    }

    #[test]
    fn unquote_only_strips_matching_pairs() {
        assert_eq!(unquote("\"x\""), "x");
        assert_eq!(unquote("'x'"), "x");
        assert_eq!(unquote("\"x'"), "\"x'"); // mismatched
        assert_eq!(unquote("\""), "\""); // lone quote kept
        assert_eq!(unquote("plain"), "plain");
    }
}
