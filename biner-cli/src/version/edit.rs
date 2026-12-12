use super::{BUILD, VERSION, Values, declarations, valid};
use crate::operation::Outcome;
use serde::Deserialize;
use std::ops::Range;
use toml::Spanned;

pub(super) fn validate(xc: &str, manifest: &str, values: &Values) -> Outcome {
    xc_spans(xc, values).ok_or_else(declarations)?;
    toml_spans(manifest, values).ok_or_else(declarations)?;
    Ok(())
}

pub(super) fn xcconfig(text: &str, before: &Values, after: &Values) -> Outcome<String> {
    let (version, build) = xc_spans(text, before).ok_or_else(declarations)?;
    let proposal = replace(text, (version, &after.version), (build, &after.build));
    xc_spans(&proposal, after).ok_or_else(declarations)?;
    Ok(proposal)
}

// Comment boundaries must be understood before collecting spans. The writer
// accepts only the literal forms it can replace without touching other bytes.
fn xc_spans(text: &str, values: &Values) -> Option<(Range<usize>, Range<usize>)> {
    let mut version = None;
    let mut build = None;
    let mut block = false;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let mut live = None;
        let mut rest = line;
        while !rest.is_empty() {
            if block {
                let Some(end) = rest.find("*/") else { break };
                rest = &rest[end + 2..];
                block = false;
                continue;
            }
            let split = comment_start(rest.as_bytes());
            let part = rest[..split].trim();
            if !part.is_empty() {
                if live.is_some() {
                    return None;
                }
                live = Some(part);
            }
            if rest[split..].starts_with("/*") {
                rest = &rest[split + 2..];
                block = true;
            } else {
                break;
            }
        }
        if let Some(live) = live {
            for (key, expected, slot) in [
                (VERSION, &values.version, &mut version),
                (BUILD, &values.build, &mut build),
            ] {
                if let Some(rhs) = live.strip_prefix(key)
                    && !rhs.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                {
                    let number = rhs.trim_start().strip_prefix('=')?.trim();
                    if slot.is_some() || number != expected || !valid(number) {
                        return None;
                    }
                    let start = offset + (number.as_ptr() as usize - line.as_ptr() as usize);
                    *slot = Some(start..start + number.len());
                }
            }
        }
        offset += line.len();
    }
    (!block).then_some((version?, build?))
}

fn comment_start(line: &[u8]) -> usize {
    let mut quoted = false;
    let mut escaped = false;
    for (i, &c) in line.iter().enumerate() {
        if quoted && escaped {
            escaped = false;
        } else if quoted && c == b'\\' {
            escaped = true;
        } else if c == b'"' {
            quoted = !quoted;
        } else if !quoted && c == b'/' && matches!(line.get(i + 1), Some(b'/' | b'*')) {
            return i;
        }
    }
    line.len()
}

#[derive(Deserialize)]
struct Automation {
    release: Release,
}

#[derive(Deserialize)]
struct Release {
    version: Spanned<String>,
    build_number: Spanned<String>,
}

pub(super) fn automation(text: &str, before: &Values, after: &Values) -> Outcome<String> {
    let original = crate::plan::Spec::parse(text)?;
    if original.release.version.as_deref() != Some(&before.version)
        || original.release.build_number.as_deref() != Some(&before.build)
    {
        return Err(declarations());
    }
    let (version, build) = toml_spans(text, before).ok_or_else(declarations)?;
    let proposal = replace(text, (version, &after.version), (build, &after.build));
    toml_spans(&proposal, after).ok_or_else(declarations)?;
    crate::plan::Spec::parse(&proposal)?;
    let mut expected: toml::Table = toml::from_str(text).map_err(|_| declarations())?;
    let release = expected
        .get_mut("release")
        .and_then(toml::Value::as_table_mut)
        .ok_or_else(declarations)?;
    release.insert("version".into(), toml::Value::String(after.version.clone()));
    release.insert(
        "build_number".into(),
        toml::Value::String(after.build.clone()),
    );
    if toml::from_str::<toml::Table>(&proposal).map_err(|_| declarations())? != expected {
        return Err(declarations());
    }
    Ok(proposal)
}

fn toml_spans(text: &str, values: &Values) -> Option<(Range<usize>, Range<usize>)> {
    let Automation { release } = toml::from_str(text).ok()?;
    let version = toml_value_span(text, &release.version, "version", &values.version)?;
    let build = toml_value_span(text, &release.build_number, "build_number", &values.build)?;
    let first = version.start.min(build.start);
    let last = version.end.max(build.end);
    let mut header = None;
    let mut start = 0;
    for line in text[..last].split_inclusive('\n') {
        if let Some(name) = line.trim_start().strip_prefix('[') {
            header = name.split_once(']').and_then(|(name, suffix)| {
                let suffix = suffix.trim_start();
                (simple_name(name.trim(), "release")
                    && (suffix.is_empty() || suffix.starts_with('#')))
                .then_some(start)
            });
        }
        start += line.len();
    }
    header.filter(|h| *h < first).map(|_| (version, build))
}

fn simple_name(raw: &str, name: &str) -> bool {
    raw == name
        || ['\'', '"']
            .into_iter()
            .any(|q| raw.strip_prefix(q).and_then(|s| s.strip_suffix(q)) == Some(name))
}

fn toml_value_span(
    text: &str,
    value: &Spanned<String>,
    key: &str,
    expected: &str,
) -> Option<Range<usize>> {
    let span = value.span();
    let raw = text.get(span.clone())?;
    let prefix = text[..span.start].rsplit('\n').next()?.trim();
    let name = prefix.strip_suffix('=')?.trim_end();
    let suffix = text[span.end..].split('\n').next()?.trim_start();
    if value.get_ref() != expected
        || !simple_name(name, key)
        || !(suffix.is_empty() || suffix.starts_with('#'))
    {
        return None;
    }
    let quote = raw.chars().next()?;
    if !matches!(quote, '\'' | '"') || raw.strip_prefix(quote)?.strip_suffix(quote)? != expected {
        return None;
    }
    Some(span.start + 1..span.end - 1)
}

fn replace(text: &str, a: (Range<usize>, &str), b: (Range<usize>, &str)) -> String {
    let (a, b) = if a.0.start <= b.0.start {
        (a, b)
    } else {
        (b, a)
    };
    let mut output =
        String::with_capacity(text.len() - a.0.len() - b.0.len() + a.1.len() + b.1.len());
    output.push_str(&text[..a.0.start]);
    output.push_str(a.1);
    output.push_str(&text[a.0.end..b.0.start]);
    output.push_str(b.1);
    output.push_str(&text[b.0.end..]);
    output
}
