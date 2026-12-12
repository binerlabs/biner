use super::{Audit, SECRETS, Severity};
use crate::{
    build::BuildHost,
    operation::{self, Deadline},
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, Metadata, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
};

const MAX_FILES: usize = 10_000;
const MAX_ENTRIES: usize = 20_000;
const MAX_DEPTH: usize = 48;
const MAX_FILE: u64 = 8 * 1024 * 1024;
const MAX_BYTES: u64 = 128 * 1024 * 1024;
const INPUT: &str = "Use bounded, readable regular files in owner-controlled project paths, without symlinks or hard links.";

fn private_component(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.starts_with('.')
        || n.contains(".local.")
        || matches!(
            n.as_str(),
            "vendor"
                | "vendors"
                | "pods"
                | "carthage"
                | "sourcepackages"
                | "node_modules"
                | "deriveddata"
                | "build"
                | "dist"
                | "xcuserdata"
                | "app-store"
                | "credentials"
                | "credentials.json"
                | "service-account.json"
                | "secrets"
                | "secrets.json"
                | "review.json"
                | "review-report.json"
                | "private-review.json"
                | "review-notes"
                | "visual-review.json"
                | "candidate.json"
                | "bound-candidate.json"
        )
        || [
            ".p8",
            ".p12",
            ".pem",
            ".key",
            ".mobileprovision",
            ".xcuserstate",
            ".keystore",
            ".jks",
        ]
        .iter()
        .any(|suffix| n.ends_with(suffix))
}

fn allowed<'a>(root: &Path, path: &'a Path) -> Option<&'a Path> {
    let tail = path.strip_prefix(root).ok()?;
    let text = tail.to_str()?;
    (!text.is_empty()
        && text.len() <= 1024
        && !text.chars().any(char::is_control)
        && !recognizable(text)
        && tail.components().count() <= MAX_DEPTH
        && tail.components().all(|c| match c {
            Component::Normal(n) => n.to_str().is_some_and(|n| !private_component(n)),
            _ => false,
        }))
    .then_some(tail)
}

pub(super) fn safe_relative(root: &Path, path: &Path) -> Option<PathBuf> {
    allowed(root, path).map(Path::to_owned)
}

pub(super) struct Files<'a> {
    pub root: &'a Path,
    host: &'a BuildHost,
    d: Deadline,
    inspected: BTreeMap<PathBuf, (bool, Metadata)>,
    walked: BTreeSet<(PathBuf, bool)>,
    entries: usize,
    bytes: u64,
    pub privacy_resources: BTreeSet<PathBuf>,
    pub resources_complete: bool,
}

impl<'a> Files<'a> {
    pub fn new(root: &'a Path, host: &'a BuildHost, d: Deadline) -> Self {
        Self {
            root,
            host,
            d,
            inspected: BTreeMap::new(),
            walked: BTreeSet::new(),
            entries: 0,
            bytes: 0,
            privacy_resources: BTreeSet::new(),
            resources_complete: true,
        }
    }

    pub fn inspected(&self) -> usize {
        self.inspected.len()
    }

    fn meta(&self, path: &Path, dir: bool) -> io::Result<Metadata> {
        let tail = allowed(self.root, path).ok_or_else(|| io::Error::other("not an audit path"))?;
        if path.as_os_str() != self.root.join(tail).as_os_str() {
            return Err(io::Error::other("not an exact audit path"));
        }
        let base = self.root.symlink_metadata()?;
        let found = operation::owned_path(self.root, path, dir)?;
        if !base.is_dir()
            || base.uid() != unsafe { libc::geteuid() }
            || base.mode() & 0o022 != 0
            || found.dev() != base.dev()
        {
            return Err(io::Error::other("unsafe audit input"));
        }
        Ok(found)
    }

    fn available(&self, check: &'static str, path: &Path, audit: &mut Audit<'_>) -> bool {
        if self.d.left().is_ok() {
            return true;
        }
        audit.unavailable(
            check,
            "audit_deadline",
            Some(path),
            "Allow more time to complete the bounded local checks.",
        );
        false
    }

    pub fn exists(&self, path: &Path, check: &'static str, audit: &mut Audit<'_>) -> bool {
        if !self.available(check, path, audit) {
            return false;
        }
        match self.meta(path, false) {
            Ok(_) => true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(_) => {
                audit.unavailable(check, "unsafe_audit_file", Some(path), INPUT);
                false
            }
        }
    }

    fn bytes(&mut self, path: &Path) -> io::Result<(Vec<u8>, Metadata)> {
        let expected = self.meta(path, false)?;
        if (!self.inspected.contains_key(path) && self.inspected.len() == MAX_FILES)
            || expected.len() > MAX_FILE
            || self.bytes > MAX_BYTES - expected.len()
        {
            return Err(io::Error::other("audit input limit"));
        }
        let input = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        if !same(&expected, &input.metadata()?) {
            return Err(io::Error::other("audit input changed"));
        }
        let mut data = Vec::with_capacity(expected.len() as usize);
        input.take(expected.len() + 1).read_to_end(&mut data)?;
        self.bytes += data.len() as u64;
        if data.len() as u64 != expected.len() || !same(&expected, &self.meta(path, false)?) {
            return Err(io::Error::other("audit input changed"));
        }
        Ok((data, expected))
    }

    fn inspect(
        &mut self,
        path: &Path,
        check: &'static str,
        audit: &mut Audit<'_>,
    ) -> Option<(Vec<u8>, Option<Value>)> {
        if !self.available(check, path, audit) {
            return None;
        }
        let (bytes, metadata) = match self.bytes(path) {
            Ok(data) => data,
            Err(e) => {
                let code = if e.kind() == io::ErrorKind::NotFound {
                    "audit_file_missing"
                } else {
                    "audit_file_unverified"
                };
                audit.unavailable(check, code, Some(path), INPUT);
                return None;
            }
        };
        let mut plist = None;
        if let Some((_, previous)) = self.inspected.get(path) {
            if !same(previous, &metadata) {
                audit.unavailable(check, "audit_file_unverified", Some(path), INPUT);
                return None;
            }
        } else {
            let mut readable = false;
            if bytes.starts_with(b"bplist00") {
                plist = self.parse_plist(path, &metadata, check, audit);
                if let Some(data) = &plist {
                    plist_secrets(data, &mut |code| {
                        report_secret(audit, path, None, code);
                    });
                } else {
                    audit.unavailable(
                        SECRETS,
                        "audit_binary_plist_unverified",
                        Some(path),
                        "Use a readable property list for the local credential check.",
                    );
                }
            } else {
                match decode(&bytes) {
                    Ok(Some(text)) => {
                        readable = true;
                        if !secrets(&text, path, self.d, |line, code| {
                            report_secret(audit, path, Some(line), code);
                        }) {
                            self.available(SECRETS, path, audit);
                        }
                    }
                    Ok(None) if !expected_text(path) => (),
                    _ => audit.unavailable(
                        SECRETS,
                        "audit_text_unverified",
                        Some(path),
                        "Use UTF-8 or BOM-marked UTF-16 for audited text files.",
                    ),
                }
            }
            self.inspected.insert(path.to_owned(), (readable, metadata));
        }
        Some((bytes, plist))
    }

    pub fn read(
        &mut self,
        path: &Path,
        check: &'static str,
        audit: &mut Audit<'_>,
    ) -> Option<Vec<u8>> {
        self.inspect(path, check, audit).map(|(bytes, _)| bytes)
    }

    pub fn scan(&mut self, path: &Path, text_only: bool, audit: &mut Audit<'_>) -> bool {
        if !self.inspected.contains_key(path) && self.inspect(path, SECRETS, audit).is_none() {
            return false;
        }
        if text_only
            && !self
                .inspected
                .get(path)
                .is_some_and(|(readable, _)| *readable)
        {
            audit.unavailable(
                SECRETS,
                "audit_text_unverified",
                Some(path),
                "Declare only readable text files in qa.audit.files.",
            );
            return false;
        }
        true
    }

    pub fn plist(
        &mut self,
        path: &Path,
        check: &'static str,
        audit: &mut Audit<'_>,
    ) -> Option<Value> {
        let decoded = if self.inspected.contains_key(path) {
            let (_, expected) = self.inspected.get(path)?;
            self.parse_plist(path, expected, check, audit)?
        } else {
            let (bytes, decoded) = self.inspect(path, check, audit)?;
            if bytes.starts_with(b"bplist00") {
                decoded?
            } else {
                let (_, expected) = self.inspected.get(path)?;
                self.parse_plist(path, expected, check, audit)?
            }
        };
        if decoded.is_object() {
            Some(decoded)
        } else {
            audit.error(
                check,
                "audit_plist_invalid",
                Some(path),
                "Use a parseable property-list dictionary for this audit input.",
            );
            None
        }
    }

    fn parse_plist(
        &self,
        path: &Path,
        expected: &Metadata,
        check: &'static str,
        audit: &mut Audit<'_>,
    ) -> Option<Value> {
        if !self.available(check, path, audit) {
            return None;
        }
        if !self.meta(path, false).is_ok_and(|m| same(&m, expected)) {
            audit.unavailable(check, "audit_plist_unverified", Some(path), INPUT);
            return None;
        }
        let data = self.host.plist(path);
        if !self.available(check, path, audit) {
            return None;
        }
        if !self.meta(path, false).is_ok_and(|m| same(&m, expected)) {
            audit.unavailable(check, "audit_plist_unverified", Some(path), INPUT);
            return None;
        }
        if data.is_none() && check != SECRETS {
            audit.error(
                check,
                "audit_plist_invalid",
                Some(path),
                "Use a parseable property-list dictionary for this audit input.",
            );
        }
        data
    }

    pub fn members(&mut self, paths: &[PathBuf], resources: bool, audit: &mut Audit<'_>) {
        let mut paths = paths.iter().collect::<Vec<_>>();
        paths.sort_unstable();
        for path in paths {
            if !self.visit(path, resources, audit) && resources {
                self.resources_complete = false;
            }
        }
    }

    fn visit(&mut self, path: &Path, resources: bool, audit: &mut Audit<'_>) -> bool {
        if !self.available(SECRETS, path, audit) {
            return false;
        }
        if self.entries >= MAX_ENTRIES {
            audit.unavailable(
                SECRETS,
                "audit_entry_limit",
                None,
                "Reduce the number of files and folders in the audit scope.",
            );
            return false;
        }
        self.entries += 1;
        let Some(tail) = allowed(self.root, path) else {
            audit.unavailable(SECRETS, "excluded_app_input", None, "Remove private, generated, vendor, unsafe or unreadable paths from the audited app target inputs.");
            return false;
        };
        if tail.components().count() >= MAX_DEPTH && self.meta(path, true).is_ok() {
            audit.unavailable(
                SECRETS,
                "audit_depth_limit",
                Some(path),
                "Limit audited source and resource folders to 48 levels.",
            );
            return false;
        }
        if let Ok(before) = self.meta(path, true) {
            if !self.walked.insert((path.to_owned(), resources)) {
                return true;
            }
            let names = fs::read_dir(path).and_then(|entries| {
                entries
                    .take(MAX_ENTRIES - self.entries + 1)
                    .map(|entry| entry.map(|e| e.file_name()))
                    .collect::<io::Result<Vec<_>>>()
            });
            let Ok(mut names) = names else {
                audit.unavailable(SECRETS, "audit_directory_unverified", Some(path), INPUT);
                return false;
            };
            if names.len() > MAX_ENTRIES - self.entries {
                self.entries = MAX_ENTRIES;
                audit.unavailable(
                    SECRETS,
                    "audit_entry_limit",
                    Some(path),
                    "Reduce the number of files and folders in the audit scope.",
                );
                return false;
            }
            names.sort_unstable();
            let mut complete = true;
            for name in names {
                if name.to_str().is_some_and(private_component) {
                    self.entries = (self.entries + 1).min(MAX_ENTRIES);
                    audit.unavailable(SECRETS, "excluded_app_input", None, "Remove private, generated, vendor, unsafe or unreadable paths from the audited app target inputs.");
                    complete = false;
                    continue;
                }
                complete &= self.visit(&path.join(name), resources, audit);
            }
            if !self
                .meta(path, true)
                .is_ok_and(|after| same(&before, &after))
            {
                audit.unavailable(SECRETS, "audit_directory_unverified", Some(path), INPUT);
                complete = false;
            }
            return complete;
        }
        if resources && path.extension().is_some_and(|e| e == "xcprivacy") {
            if self.meta(path, false).is_err() {
                audit.unavailable(SECRETS, "audit_file_unverified", Some(path), INPUT);
                return false;
            }
            self.privacy_resources.insert(path.to_owned());
            // The privacy check reads this file and scans it for credentials.
            return true;
        }
        self.scan(path, false, audit)
    }
}

fn report_secret(audit: &mut Audit<'_>, path: &Path, line: Option<usize>, code: &'static str) {
    audit.issue(
        SECRETS,
        Severity::Error,
        code,
        Some(path),
        line,
        "Remove embedded credentials from app inputs and rotate any credential that was exposed.",
    );
}

fn plist_secrets(data: &Value, finding: &mut impl FnMut(&'static str)) {
    match data {
        Value::Object(entries) => {
            for (key, value) in entries {
                if key.len() <= 128
                    && secret_key(key)
                    && value
                        .as_str()
                        .is_some_and(|v| credential_value(key, v.trim(), false))
                {
                    finding("literal_secret_assignment");
                }
                plist_secrets(value, finding);
            }
        }
        Value::Array(values) => {
            for value in values {
                plist_secrets(value, finding);
            }
        }
        Value::String(value) => {
            if private_key(value) {
                finding("literal_private_key");
            }
            if bearer(value) {
                finding("literal_bearer");
            }
            if recognizable(value) {
                finding("literal_token_prefix");
            }
        }
        _ => (),
    }
}

fn same(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev()
        && a.ino() == b.ino()
        && a.len() == b.len()
        && a.mode() == b.mode()
        && a.uid() == b.uid()
        && a.nlink() == b.nlink()
        && a.mtime() == b.mtime()
        && a.mtime_nsec() == b.mtime_nsec()
        && a.ctime() == b.ctime()
        && a.ctime_nsec() == b.ctime_nsec()
}

fn expected_text(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        matches!(
            e,
            "swift"
                | "m"
                | "mm"
                | "c"
                | "h"
                | "cc"
                | "cpp"
                | "hpp"
                | "metal"
                | "html"
                | "js"
                | "ts"
                | "css"
                | "astro"
                | "txt"
                | "toml"
                | "json"
                | "yaml"
                | "yml"
                | "pbxproj"
                | "xcscheme"
                | "xcworkspacedata"
                | "xcconfig"
                | "xcprivacy"
                | "entitlements"
                | "plist"
                | "strings"
                | "xcstrings"
                | "xml"
        )
    })
}

fn decode(bytes: &[u8]) -> Result<Option<std::borrow::Cow<'_, str>>, ()> {
    use std::borrow::Cow;
    if let Some((tail, be)) = bytes
        .strip_prefix(b"\xfe\xff")
        .map(|s| (s, true))
        .or_else(|| bytes.strip_prefix(b"\xff\xfe").map(|s| (s, false)))
    {
        let (pairs, remainder) = tail.as_chunks::<2>();
        if !remainder.is_empty() {
            return Err(());
        }
        let units = pairs.iter().map(|&pair| {
            if be {
                u16::from_be_bytes(pair)
            } else {
                u16::from_le_bytes(pair)
            }
        });
        return char::decode_utf16(units)
            .collect::<Result<String, _>>()
            .map(|s| Some(Cow::Owned(s)))
            .map_err(|_| ());
    }
    if bytes.contains(&0) {
        return Ok(None);
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => Ok(Some(Cow::Borrowed(s.trim_start_matches('\u{feff}')))),
        Err(_) => Ok(None),
    }
}

fn recognizable(text: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .any(|value| {
            [
                "ghp_",
                "github_pat_",
                "gho_",
                "ghu_",
                "ghs_",
                "ghr_",
                "xoxb-",
                "xoxp-",
                "sk_live_",
                "rk_live_",
                "phx_",
                "sntrys_",
                "sk-ant-",
                "sk-proj-",
            ]
            .iter()
            .any(|prefix| value.strip_prefix(*prefix).is_some_and(|v| v.len() >= 12))
                || value.len() == 20
                    && ["AKIA", "ASIA"]
                        .iter()
                        .any(|prefix| value.starts_with(*prefix))
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        })
}

fn secret_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    let compact = key.replace(['-', '_', '.'], "");
    [
        "secret",
        "password",
        "passwd",
        "token",
        "apikey",
        "clientkey",
        "privatekey",
    ]
    .iter()
    .any(|suffix| compact.ends_with(*suffix))
}

fn credential_value(key: &str, value: &str, bare: bool) -> bool {
    // These exact fields are the documented public client SDK identifiers.
    let public_prefix = match key {
        "POSTHOG_API_KEY" => Some("phc_"),
        "REVENUECAT_API_KEY" => Some("appl_"),
        _ => None,
    };
    let public = public_prefix
        .and_then(|prefix| value.strip_prefix(prefix))
        .is_some_and(|tail| {
            !tail.is_empty()
                && tail
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        });
    !public && literal_value(value, bare)
}

fn literal(key: &str, value: &str, allow_bare: bool) -> bool {
    let mut v = value.trim_start();
    let raw = v.trim_start_matches('#');
    if raw.starts_with('"') {
        v = raw;
    }
    if let Some(q) = v.chars().next().filter(|q| matches!(q, '\'' | '"' | '`')) {
        return v[1..]
            .split_once(q)
            .is_some_and(|(inner, _)| credential_value(key, inner.trim(), false));
    }
    allow_bare
        && credential_value(
            key,
            v.split(|c: char| c.is_ascii_whitespace() || matches!(c, ',' | ';' | '}' | ']'))
                .next()
                .unwrap_or_default(),
            true,
        )
}

fn literal_value(v: &str, bare: bool) -> bool {
    if v.is_empty()
        || ["$(", "${", "\\(", "\\#("]
            .iter()
            .any(|x| v.starts_with(*x))
    {
        return false;
    }
    !bare
        || !(matches!(
            v,
            "nil" | "null" | "none" | "None" | "false" | "true" | "~" | "|" | ">"
        ) || v.starts_with(['$', '<', '[', '{'])
            || [
                "process.env.",
                "ProcessInfo.",
                "Bundle.",
                "Environment.",
                "getenv(",
                "os.environ",
                "env(",
                "secrets.",
            ]
            .iter()
            .any(|x| v.starts_with(*x)))
}

enum Assignment {
    Literal,
    Multiline(&'static str),
}

fn assignment_key(part: &str) -> Option<&str> {
    let part = part.trim_end().trim_end_matches(['\'', '"']);
    let at = part
        .rfind(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-' | '.'))
        .map_or(0, |j| j + part[j..].chars().next().unwrap().len_utf8());
    let key = &part[at..];
    (key.len() <= 128 && secret_key(key)).then_some(key)
}

fn assignment(line: &str, config: bool) -> Option<Assignment> {
    line.match_indices(['=', ':']).find_map(|(i, sep)| {
        if sep == "="
            && (line[..i].ends_with(['=', '!', '<', '>']) || line[i + 1..].starts_with('='))
        {
            return None;
        }
        let lhs = line[..i].trim_end().trim_end_matches(['\'', '"']);
        let lhs = lhs
            .strip_suffix(']')
            .and_then(|prefix| prefix.split_once('['))
            .filter(|(_, selector)| selector.contains('='))
            .map_or(lhs, |(key, _)| key);
        let key = assignment_key(lhs).or_else(|| {
            if sep == ":" || config {
                return None;
            }
            let mut start = lhs.len().saturating_sub(256);
            while !lhs.is_char_boundary(start) {
                start += 1;
            }
            let (name, kind) = lhs[start..].rsplit_once(':')?;
            kind.trim()
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_?.!<>[] ".contains(&b))
                .then(|| assignment_key(name))?
        })?;
        let value = line[i + 1..].trim_start();
        let opening = value.trim_start_matches('#');
        if let Some((delimiter, tail)) = ["\"\"\"", "'''"]
            .into_iter()
            .find_map(|q| opening.strip_prefix(q).map(|tail| (q, tail)))
        {
            return match tail.split_once(delimiter) {
                Some((v, _)) => {
                    credential_value(key, v.trim(), false).then_some(Assignment::Literal)
                }
                None => Some(Assignment::Multiline(delimiter)),
            };
        }
        literal(key, value, config).then_some(Assignment::Literal)
    })
}

fn private_key(s: &str) -> bool {
    s.split_once("-----BEGIN ")
        .and_then(|(_, tail)| tail.split_once("-----"))
        .is_some_and(|(label, _)| label.ends_with("PRIVATE KEY"))
}

fn bearer(s: &str) -> bool {
    let mut words = s
        .split(|c: char| {
            c.is_ascii_whitespace() || matches!(c, '\'' | '"' | '(' | ')' | ',' | ';' | '{' | '}')
        })
        .filter(|s| !s.is_empty());
    while let Some(word) = words.next() {
        if word.eq_ignore_ascii_case("bearer")
            && words.next().is_some_and(|v| {
                v.len() >= 8
                    && v.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-+/=".contains(&b))
                    && literal_value(v, true)
            })
        {
            return true;
        }
    }
    false
}

#[derive(Default)]
struct Comments {
    block: Option<&'static str>,
    scratch: String,
}

impl Comments {
    fn active<'a>(&'a mut self, line: &'a str, hash: bool) -> &'a str {
        let mut from = 0;
        let mut i = 0;
        let mut quote = 0;
        let bytes = line.as_bytes();
        self.scratch.clear();
        while i < bytes.len() {
            if let Some(end) = self.block {
                let Some(next) = line[i..].find(end) else {
                    return &self.scratch;
                };
                i += next + end.len();
                from = i;
                self.block = None;
                continue;
            }
            let b = bytes[i];
            if quote != 0 {
                if b == quote {
                    quote = 0;
                } else if b == b'\\' && i + 1 < bytes.len() {
                    i += 1;
                }
            } else if b"\"'`".contains(&b) {
                quote = b;
            } else if (bytes[i..].starts_with(b"//") && (i == 0 || bytes[i - 1] != b':'))
                || hash
                    && (b == b'#' || b == b';')
                    && (i == 0 || bytes[i - 1].is_ascii_whitespace())
            {
                if from == 0 {
                    return &line[..i];
                }
                self.scratch.push_str(&line[from..i]);
                return &self.scratch;
            } else if bytes[i..].starts_with(b"/*") || bytes[i..].starts_with(b"<!--") {
                self.scratch.push_str(&line[from..i]);
                self.scratch.push(' ');
                if b == b'/' {
                    self.block = Some("*/");
                    i += 2;
                } else {
                    self.block = Some("-->");
                    i += 4;
                }
                continue;
            }
            i += 1;
        }
        if from != 0 || self.block.is_some() {
            if self.block.is_none() {
                self.scratch.push_str(&line[from..]);
            }
            &self.scratch
        } else {
            line
        }
    }
}

fn plist_assignment(line: &str, pending: &mut bool) -> bool {
    let mut remaining = line;
    if let Some((prefix, _)) = remaining.split_once("<key>") {
        if *pending && plist_literal(prefix) {
            *pending = false;
            return true;
        }
    } else if *pending && plist_literal(remaining) {
        *pending = false;
        return true;
    }
    while let Some((_, suffix)) = remaining.split_once("<key>") {
        let Some((key, rest)) = suffix.split_once("</key>") else {
            break;
        };
        *pending = key.len() <= 128 && secret_key(key.trim());
        if *pending && plist_literal(rest.split_once("<key>").map_or(rest, |(before, _)| before)) {
            *pending = false;
            return true;
        }
        remaining = rest;
    }
    // An empty or non-string value consumes the pending dictionary key.
    if remaining.contains("<string")
        || remaining.contains("<data")
        || remaining.contains("<dict")
        || remaining.contains("<array")
        || remaining.contains("<true")
        || remaining.contains("<false")
        || remaining.contains("<integer")
        || remaining.contains("</dict")
    {
        *pending = false;
    }
    false
}

fn plist_literal(line: &str) -> bool {
    ["string", "data"].into_iter().any(|tag| {
        let (open, close) = if tag == "string" {
            ("<string>", "</string>")
        } else {
            ("<data>", "</data>")
        };
        line.split_once(open)
            .and_then(|(_, rest)| rest.split_once(close))
            .is_some_and(|(v, _)| literal_value(v.trim(), false))
    })
}

fn secrets(
    text: &str,
    path: &Path,
    d: Deadline,
    mut finding: impl FnMut(usize, &'static str),
) -> bool {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    let hash = matches!(
        extension,
        "toml" | "yaml" | "yml" | "sh" | "ini" | "conf" | "txt"
    );
    let config = hash
        || matches!(
            extension,
            "json" | "xcstrings" | "xcconfig" | "pbxproj" | "strings"
        );
    let xml = matches!(extension, "plist" | "xcprivacy" | "entitlements");
    let mut comments = Comments::default();
    let mut multiline: Option<(&str, bool)> = None;
    let mut pending_plist_key = false;
    for (line, s) in text.lines().enumerate() {
        if line % 256 == 0 && d.left().is_err() {
            return false;
        }
        let active = if let Some((close, reported)) = multiline {
            let (value, rest) = s
                .split_once(close)
                .map_or((s, None), |(value, rest)| (value, Some(rest)));
            let found = !reported && literal_value(value.trim(), false);
            if found {
                finding(line + 1, "literal_secret_assignment");
            }
            multiline = rest.is_none().then_some((close, reported || found));
            match rest {
                Some(rest) => comments.active(rest, hash),
                None => "",
            }
        } else {
            comments.active(s, hash)
        };
        if private_key(active) {
            finding(line + 1, "literal_private_key");
        }
        if bearer(active) {
            finding(line + 1, "literal_bearer");
        }
        if recognizable(active) {
            finding(line + 1, "literal_token_prefix");
        }
        match assignment(active, config) {
            Some(Assignment::Literal) => finding(line + 1, "literal_secret_assignment"),
            Some(Assignment::Multiline(close)) => {
                let found = active
                    .split_once(close)
                    .is_some_and(|(_, tail)| literal_value(tail.trim(), false));
                if found {
                    finding(line + 1, "literal_secret_assignment");
                }
                multiline = Some((close, found));
            }
            None if xml && plist_assignment(active, &mut pending_plist_key) => {
                finding(line + 1, "literal_secret_assignment");
            }
            None => (),
        }
    }
    d.left().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn text_scan_distinguishes_comments_variables_and_literal_credentials() {
        let d = Deadline(Instant::now() + Duration::from_secs(2));
        let mut rows = Vec::new();
        assert!(secrets(
            concat!(
                "// let token = \"ignored-comment-text\"\n",
                "/* let token = \"ignored-block-text\"\n",
                "*/ let token = \"\\(config.token)\"\n",
                "let token: String = \"fixture-assignment\"\n",
                "let header = \"Bearer example-fixture-token\"\n",
                "let pem = \"-----BEGIN EC PRIVATE KEY-----\"\n",
                "let one = \"ghp_abcdefghijklmno\"\n",
                "let endpoint = \"https://example.invalid\"; let apiKey = \"fixture-key\"\n",
            ),
            Path::new("Example.swift"),
            d,
            |line, rule| rows.push((line, rule))
        ));
        assert_eq!(
            rows,
            [
                (4, "literal_secret_assignment"),
                (5, "literal_bearer"),
                (6, "literal_private_key"),
                (7, "literal_token_prefix"),
                (8, "literal_secret_assignment")
            ]
        );
        assert!(assignment("API_KEY = $(PROVIDER_KEY)", true).is_none());
        assert!(assignment("PASSWORD = \"\"", true).is_none());
        assert!(assignment("POSTHOG_API_KEY = phc_ClientFixture", true).is_none());
        assert!(assignment("REVENUECAT_API_KEY = 'appl_ClientFixture'", true).is_none());
        assert!(matches!(
            assignment("POSTHOG_API_KEY = phx_ManagementFixture", true),
            Some(Assignment::Literal)
        ));
        assert!(matches!(
            assignment("API_TOKEN[sdk=iphoneos*] = fixture-value", true),
            Some(Assignment::Literal)
        ));
        assert!(matches!(
            assignment(r#"'clientSecret': test-value"#, true),
            Some(Assignment::Literal)
        ));
    }

    #[test]
    fn scans_multiline_literal_and_plist_values_at_the_value_line() {
        let d = Deadline(Instant::now() + Duration::from_secs(2));
        let mut rows = Vec::new();
        assert!(secrets(
            "let sessionToken = \"\"\"\nfixture-value\n\"\"\"\nlet token = #\"raw-value\"#\n",
            Path::new("Example.swift"),
            d,
            |line, code| rows.push((line, code))
        ));
        assert_eq!(
            rows,
            [
                (2, "literal_secret_assignment"),
                (4, "literal_secret_assignment")
            ]
        );
        rows.clear();
        assert!(secrets(
            "<dict><key>secret</key>\n<string>secret-fixture</string>\n<key>apiToken</key><string>$(TOKEN)</string>\n</dict>",
            Path::new("Info.plist"),
            d,
            |line, code| rows.push((line, code))
        ));
        assert_eq!(rows, [(2, "literal_secret_assignment")]);
    }

    #[test]
    fn selected_resource_walk_does_not_read_links_or_private_inputs() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let resources = root.join("Resources");
        fs::create_dir(&resources).unwrap();
        fs::write(resources.join("PrivacyInfo.xcprivacy"), "<plist/>").unwrap();
        fs::write(resources.join("asset.txt"), "api_key = fixture-value").unwrap();
        fs::write(
            resources.join(".env.production"),
            "API_KEY=ignored-fixture-text",
        )
        .unwrap();
        symlink(
            root.join("Resources/PrivacyInfo.xcprivacy"),
            resources.join("Other.xcprivacy"),
        )
        .unwrap();
        let mut audit = Audit::new(&root);
        let host = BuildHost::system().unwrap();
        let mut files = Files::new(
            &root,
            &host,
            Deadline(Instant::now() + Duration::from_secs(2)),
        );
        files.members(&[resources], true, &mut audit);
        assert_eq!(
            files.privacy_resources,
            BTreeSet::from([root.join("Resources/PrivacyInfo.xcprivacy")])
        );
        assert!(!files.resources_complete);
        let findings = audit
            .fields
            .findings
            .iter()
            .map(|row| (row.code, row.path.as_deref()))
            .collect::<Vec<_>>();
        assert_eq!(
            findings,
            [
                ("excluded_app_input", None),
                (
                    "audit_file_unverified",
                    Some(Path::new("Resources/Other.xcprivacy"))
                ),
                (
                    "literal_secret_assignment",
                    Some(Path::new("Resources/asset.txt"))
                )
            ]
        );
    }
}
