use super::*;
use serde_yaml_ng::Mapping;

pub(crate) type SettingsMap = BTreeMap<String, Value>;
pub(super) const VERSION_KEYS: [&str; 2] = ["MARKETING_VERSION", "CURRENT_PROJECT_VERSION"];
const MAX_FILES: usize = 48;
const MAX_DEPTH: usize = 12;
const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_STATEMENTS: usize = 10_000;
const MAX_INHERITED_BYTES: usize = 64 * 1024;

fn relevant(key: &str) -> bool {
    VERSION_KEYS.contains(&key)
        || matches!(
            key,
            "PRODUCT_BUNDLE_IDENTIFIER"
                | "SDKROOT"
                | "SUPPORTED_PLATFORMS"
                | "IPHONEOS_DEPLOYMENT_TARGET"
                | "INFOPLIST_FILE"
                | "GENERATE_INFOPLIST_FILE"
                | "INFOPLIST_PREPROCESS"
                | "INFOPLIST_EXPAND_BUILD_SETTINGS"
                | "INFOPLIST_KEY_CFBundleIdentifier"
                | "INFOPLIST_KEY_CFBundleVersion"
                | "INFOPLIST_KEY_CFBundleShortVersionString"
                | "CODE_SIGN_ENTITLEMENTS"
                | "SWIFT_ACTIVE_COMPILATION_CONDITIONS"
                | "GCC_PREPROCESSOR_DEFINITIONS"
                | "GCC_PREPROCESSOR_DEFINITIONS_NOT_USED_IN_PRECOMPS"
                | "OTHER_SWIFT_FLAGS"
                | "OTHER_CFLAGS"
                | "OTHER_CPLUSPLUSFLAGS"
                | "ENABLE_TESTABILITY"
                | "GCC_OPTIMIZATION_LEVEL"
                | "SWIFT_OPTIMIZATION_LEVEL"
                | "EXCLUDED_SOURCE_FILE_NAMES"
                | "INCLUDED_SOURCE_FILE_NAMES"
        )
}

pub(super) fn setting<'a>(settings: &'a SettingsMap, key: &str) -> Option<&'a str> {
    settings.get(key)?.as_str()
}

pub(super) struct Reader<'a> {
    root: &'a Path,
    files: BTreeMap<PathBuf, Option<Vec<Statement>>>,
    bytes: usize,
    statements: usize,
}

impl<'a> Reader<'a> {
    pub(super) fn new(root: &'a Path) -> Self {
        Self {
            root,
            files: BTreeMap::new(),
            bytes: 0,
            statements: 0,
        }
    }

    fn load(&mut self, path: &Path) -> Option<()> {
        if !self.files.contains_key(path) {
            if self.files.len() >= MAX_FILES {
                return None;
            }
            let data = (|| {
                let metadata = owned_path(self.root, path, false).ok()?;
                let text = read(path).ok()?;
                if metadata.len() != text.len() as u64 {
                    return None;
                }
                self.bytes = self.bytes.checked_add(text.len())?;
                if self.bytes > MAX_BYTES {
                    return None;
                }
                let remaining = MAX_STATEMENTS.checked_sub(self.statements)?;
                let statements = parse_file(path, self.root, &text, remaining)?;
                self.statements += statements.len();
                Some(statements)
            })();
            self.files.insert(path.to_owned(), data);
        }
        self.files.get(path)?.as_ref().map(|_| ())
    }

    fn trace(&mut self, base: &Path, graph: &mut Trace, depth: usize) {
        if graph.files.len() >= MAX_FILES
            || depth >= MAX_DEPTH
            || !graph.files.insert(base.to_owned())
        {
            graph.complete = false;
            return;
        }
        if self.load(base).is_none() {
            graph.complete = false;
            return;
        }
        // Each branch visits at most once; a repeated include makes evaluation ambiguous.
        let statements = self.files[base].as_ref().unwrap();
        for i in 0..statements.len() {
            match &self.files[base].as_ref().unwrap()[i] {
                Statement::Include(next) => {
                    let next = next.clone();
                    self.trace(&next, graph, depth + 1);
                }
                Statement::Assign(key, value) => {
                    if VERSION_KEYS.contains(&key.as_str()) {
                        graph
                            .versions
                            .push((base.to_owned(), key.clone(), value.clone()));
                    }
                    if key == "PRODUCT_BUNDLE_IDENTIFIER" {
                        graph.bundles.insert(value.clone());
                    }
                    graph.complete &=
                        assign(&mut graph.settings, key, &Value::String(value.clone()));
                }
                Statement::Conditional(key) => graph.complete &= !relevant(key),
            }
        }
    }
}

enum Statement {
    Include(PathBuf),
    Assign(String, String),
    Conditional(String),
}

fn parse_file(file: &Path, root: &Path, text: &str, limit: usize) -> Option<Vec<Statement>> {
    let mut statements = Vec::new();
    let mut block = false;
    for line in text.lines() {
        let Some(line) = uncomment(line, &mut block)? else {
            continue;
        };
        if statements.len() >= limit {
            return None;
        }
        if line.starts_with('#') {
            let (optional, rest) = match line.strip_prefix("#include?") {
                Some(rest) => (true, rest),
                None => (false, line.strip_prefix("#include")?),
            };
            if !rest.starts_with(char::is_whitespace) {
                return None;
            }
            let include = rest.trim().strip_prefix('"')?.strip_suffix('"')?;
            if include.contains(['"', '#', '<', '>']) {
                return None;
            }
            // Xcode skips a missing `#include?` file, so it contributes no settings.
            if optional && optional_include_absent(file.parent()?, include)? {
                continue;
            }
            let path = paths::literal_file(root, file.parent()?, include)?;
            if path.extension()?.to_str()? != "xcconfig" {
                return None;
            }
            statements.push(Statement::Include(path));
            continue;
        }
        if line.contains('\\') {
            return None;
        }
        let key_end = line.find(|c: char| !c.is_ascii_alphanumeric() && c != '_')?;
        let (key, tail) = line.split_at(key_end);
        if !key.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
            return None;
        }
        let tail = tail.trim_start();
        if tail.starts_with('[') {
            // A selector's own '=' is not the assignment delimiter. Never guess which SDK applies.
            let (_, value) = tail.rsplit_once(']')?;
            value.trim_start().strip_prefix('=')?;
            statements.push(Statement::Conditional(key.to_owned()));
            continue;
        }
        let value = tail.strip_prefix('=')?.trim();
        statements.push(Statement::Assign(key.to_owned(), value.to_owned()));
    }
    (!block).then_some(statements)
}

/// `Some(true)` when a literal relative `#include?` target does not exist. Unsafe paths and
/// unreadable entries return `None` so the configuration stays unverified.
fn optional_include_absent(parent: &Path, include: &str) -> Option<bool> {
    let path = Path::new(include);
    if include.is_empty()
        || include.contains(['$', '~', '\\'])
        || path.extension()?.to_str()? != "xcconfig"
        || !path
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
    {
        return None;
    }
    match fs::symlink_metadata(parent.join(path)) {
        Ok(_) => Some(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Some(true),
        Err(_) => None,
    }
}

fn uncomment<'a>(mut rest: &'a str, block: &mut bool) -> Option<Option<&'a str>> {
    let mut live = None;
    while !rest.is_empty() {
        if *block {
            let Some((_, tail)) = rest.split_once("*/") else {
                break;
            };
            rest = tail;
            *block = false;
            continue;
        }
        let end = comment_start(rest)?;
        let part = rest[..end].trim();
        if !part.is_empty() && live.replace(part).is_some() {
            return None;
        }
        let Some(tail) = rest[end..].strip_prefix("/*") else {
            break;
        };
        rest = tail;
        *block = true;
    }
    Some(live)
}

fn comment_start(line: &str) -> Option<usize> {
    let mut quoted = false;
    let bytes = line.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        match b {
            b'"' => quoted = !quoted,
            b'/' if !quoted && matches!(bytes.get(i + 1), Some(b'/' | b'*')) => return Some(i),
            _ => (),
        }
    }
    (!quoted).then_some(line.len())
}

#[derive(Default)]
struct Trace {
    settings: SettingsMap,
    versions: Vec<(PathBuf, String, String)>,
    files: BTreeSet<PathBuf>,
    bundles: BTreeSet<String>,
    complete: bool,
}

fn plain_key(key: &str) -> &str {
    key.split_once('[').map_or(key, |(plain, _)| plain)
}

fn assign(dst: &mut SettingsMap, key: &str, value: &Value) -> bool {
    if plain_key(key) != key {
        return !relevant(plain_key(key));
    }
    let prior = dst.get(key);
    let inherited = prior.map_or_else(|| Ok(None), |prior| inherit(value, prior));
    let complete = inherited.is_ok() || !relevant(key);
    dst.insert(
        key.to_owned(),
        inherited.ok().flatten().unwrap_or_else(|| value.clone()),
    );
    complete
}

fn marker(text: &str) -> Option<(usize, &'static str)> {
    ["$(inherited)", "${inherited}"]
        .into_iter()
        .filter_map(|marker| Some((text.find(marker)?, marker)))
        .min()
}

fn inherit(value: &Value, previous: &Value) -> Result<Option<Value>, ()> {
    match value {
        Value::String(text) => {
            let Some((offset, token)) = marker(text) else {
                return Ok(None);
            };
            let prefix = &text[..offset];
            let suffix = &text[offset + token.len()..];
            if marker(suffix).is_some() {
                return Err(());
            }
            let limit = MAX_INHERITED_BYTES
                .checked_sub(prefix.len() + suffix.len())
                .ok_or(())?;
            let mut result = String::from(prefix);
            match previous {
                Value::String(s) if s.len() <= limit => result.push_str(s),
                Value::Array(items) => {
                    let mut remaining = limit;
                    for (index, item) in items.iter().enumerate() {
                        let s = item.as_str().ok_or(())?;
                        remaining = remaining
                            .checked_sub(s.len() + usize::from(index != 0))
                            .ok_or(())?;
                        if index != 0 {
                            result.push(' ');
                        }
                        result.push_str(s);
                    }
                }
                _ => return Err(()),
            }
            result.push_str(suffix);
            Ok(Some(Value::String(result)))
        }
        Value::Array(items) => {
            let mut markers = items.iter().enumerate().filter_map(|(index, value)| {
                let text = value.as_str()?;
                marker(text).map(|(_, token)| (index, text == token))
            });
            let Some((index, exact)) = markers.next() else {
                return Ok(None);
            };
            if !exact || markers.next().is_some() {
                return Err(());
            }
            let previous = match previous {
                Value::String(_) => std::slice::from_ref(previous),
                Value::Array(items) => items.as_slice(),
                _ => return Err(()),
            };
            let mut remaining = MAX_INHERITED_BYTES;
            for value in items
                .iter()
                .take(index)
                .chain(previous)
                .chain(&items[index + 1..])
            {
                let s = value.as_str().ok_or(())?;
                remaining = remaining.checked_sub(s.len().saturating_add(1)).ok_or(())?;
            }
            let result = items
                .iter()
                .take(index)
                .chain(previous)
                .chain(&items[index + 1..])
                .cloned()
                .collect();
            Ok(Some(Value::Array(result)))
        }
        _ => Ok(None),
    }
}

pub(super) struct Layer<'a> {
    pub(super) raw: &'a Map<String, Value>,
    pub(super) base: Option<PathBuf>,
    trace: Trace,
    complete: bool,
}

impl<'a> Layer<'a> {
    fn load(
        reader: &mut Reader<'_>,
        source_root: Option<&Path>,
        objects: &'a Map<String, Value>,
        config: Option<Option<&'a Value>>,
        empty: &'a Map<String, Value>,
    ) -> Self {
        let mut layer = Self {
            raw: empty,
            base: None,
            trace: Trace {
                complete: true,
                ..Trace::default()
            },
            complete: source_root.is_some(),
        };
        let Some(config) = config.flatten() else {
            layer.complete = false;
            return layer;
        };
        layer.raw = config["buildSettings"].as_object().unwrap();
        if config.get("baseConfigurationReferenceAnchor").is_some()
            || config
                .get("baseConfigurationReferenceRelativePath")
                .is_some()
            || layer
                .raw
                .keys()
                .any(|key| plain_key(key) != key && relevant(plain_key(key)))
        {
            layer.complete = false;
        }
        if let Some(base) = config.get("baseConfigurationReference") {
            layer.base =
                source_root.and_then(|path| paths::base_config(reader.root, path, objects, base));
            if let Some(base) = &layer.base {
                reader.trace(base, &mut layer.trace, 0);
            } else {
                layer.complete = false;
            }
        }
        layer.complete &= layer.trace.complete;
        layer
    }
}

pub(super) struct Configurations<'a> {
    pub(super) project: Layer<'a>,
    pub(super) target: Layer<'a>,
    pub(super) effective: SettingsMap,
    pub(super) complete: bool,
    pub(super) ambiguous_versions: bool,
}

#[derive(PartialEq, Eq)]
pub(super) struct VersionPair {
    pub(super) file: PathBuf,
    pub(super) version: String,
    pub(super) build: String,
}

impl<'a> Configurations<'a> {
    pub(super) fn load(
        reader: &mut Reader<'_>,
        source_root: Option<&Path>,
        pbx: &'a BuildProject,
        project: &Value,
        target: &Value,
        name: &str,
    ) -> Self {
        static EMPTY: std::sync::LazyLock<Map<String, Value>> = std::sync::LazyLock::new(Map::new);
        let objects = pbx.data["objects"].as_object().unwrap();
        let project = Layer::load(
            reader,
            source_root,
            objects,
            pbx.raw_configuration(project, name),
            &EMPTY,
        );
        let target = Layer::load(
            reader,
            source_root,
            objects,
            pbx.raw_configuration(target, name),
            &EMPTY,
        );
        let mut effective = SettingsMap::new();
        let mut complete = project.complete && target.complete;
        for layer in [&project, &target] {
            for (key, value) in &layer.trace.settings {
                complete &= assign(&mut effective, key, value);
            }
            for (key, value) in layer.raw {
                complete &= assign(&mut effective, key, value);
            }
        }
        let overrides = [&project, &target].iter().any(|layer| {
            layer
                .raw
                .keys()
                .any(|key| VERSION_KEYS.contains(&plain_key(key)))
        });
        let ambiguous_versions =
            overrides || project.trace.versions.len() + target.trace.versions.len() != 2;
        Self {
            project,
            target,
            effective,
            complete,
            ambiguous_versions,
        }
    }

    pub(super) fn version_source(&self) -> Option<VersionPair> {
        let mut values: [Option<(&Path, &str)>; 2] = [None, None];
        for (path, key, value) in self
            .project
            .trace
            .versions
            .iter()
            .chain(&self.target.trace.versions)
        {
            let index = VERSION_KEYS.iter().position(|k| *k == key)?;
            if values[index].is_some() || !valid_version(value) {
                return None;
            }
            values[index] = Some((path, value));
        }
        let (file, version) = values[0]?;
        let (build_file, build) = values[1]?;
        (file == build_file).then(|| VersionPair {
            file: file.to_owned(),
            version: version.to_owned(),
            build: build.to_owned(),
        })
    }

    pub(super) fn files(&self) -> Vec<PathBuf> {
        self.project
            .trace
            .files
            .union(&self.target.trace.files)
            .cloned()
            .collect()
    }

    pub(super) fn bundle_conflicts(&self, bundle: &str) -> bool {
        [&self.project, &self.target].iter().any(|layer| {
            layer.trace.bundles.iter().any(|s| s != bundle)
                || layer.raw.iter().any(|(key, value)| {
                    plain_key(key) == "PRODUCT_BUNDLE_IDENTIFIER" && value.as_str() != Some(bundle)
                })
        })
    }
}

pub(super) struct Generator {
    data: Mapping,
}

pub(super) struct GenConfig {
    pub(super) settings: SettingsMap,
    pub(super) version_override: bool,
    project_base: Option<PathBuf>,
    target_base: Option<PathBuf>,
    info: Option<PathBuf>,
    info_identity: [Option<String>; PLIST_IDENTITY_KEYS.len()],
    complete: bool,
}

impl GenConfig {
    pub(super) fn matches(&self, selected: &Configurations<'_>, plist: &PlistEvidence) -> bool {
        self.complete
            && self.project_base == selected.project.base
            && self.target_base == selected.target.base
            && self.info.as_ref().is_none_or(|path| {
                plist.file.as_ref() == Some(path)
                    && plist.explicit.as_ref().is_some_and(|actual| {
                        PLIST_IDENTITY_KEYS.iter().zip(&self.info_identity).all(
                            |(key, expected)| {
                                expected.as_deref().is_none_or(|value| {
                                    actual.get(*key).and_then(Value::as_str) == Some(value)
                                })
                            },
                        )
                    })
            })
            && self
                .settings
                .iter()
                .filter(|(key, _)| relevant(key))
                .all(|(key, value)| {
                    selected.effective.get(key).is_some_and(|native| {
                        if key == "IPHONEOS_DEPLOYMENT_TARGET" {
                            let found = deployment_value(native);
                            found.is_some() && deployment_value(value) == found
                        } else {
                            equivalent(native, value)
                        }
                    })
                })
    }
}

pub(super) fn deployment_value(value: &Value) -> Option<Vec<u32>> {
    match value {
        Value::String(value) => version(value),
        Value::Number(value) => version(&value.to_string()),
        _ => None,
    }
}

fn equivalent(native: &Value, generator: &Value) -> bool {
    if native == generator {
        return true;
    }
    match (native, generator) {
        (Value::String(s), Value::Number(n)) => s == &n.to_string(),
        (Value::String(s), Value::Bool(b)) => s == if *b { "YES" } else { "NO" },
        (Value::String(s), Value::Array(a)) => s
            .split_whitespace()
            .map(Some)
            .eq(a.iter().map(Value::as_str)),
        (Value::Array(a), Value::String(s)) => a
            .iter()
            .map(Value::as_str)
            .eq(s.split_whitespace().map(Some)),
        _ => false,
    }
}

impl Generator {
    pub(super) fn new(value: Yaml) -> Outcome<Self> {
        let Yaml::Mapping(data) = value else {
            return Err(invalid_declaration());
        };
        Ok(Self { data })
    }

    pub(super) fn selection(&self) -> Gen {
        Gen {
            name: self
                .data
                .get("name")
                .and_then(Yaml::as_str)
                .map(str::to_owned),
            schemes: self
                .data
                .get("schemes")
                .and_then(Yaml::as_mapping)
                .into_iter()
                .flatten()
                .filter_map(|(k, _)| Some((k.as_str()?.to_owned(), Yaml::Null)))
                .collect(),
            ..Gen::default()
        }
    }

    pub(super) fn archive_matches(&self, scheme: &str, target: &str) -> bool {
        let default_release = || {
            self.data.get("configs").is_none_or(|configs| {
                configs.as_mapping().is_some_and(|configs| {
                    configs
                        .iter()
                        .filter_map(|(name, kind)| {
                            (kind.as_str() == Some("release")).then_some(name.as_str())
                        })
                        .eq([Some("Release")])
                })
            })
        };
        let Some(schemes) = self.data.get("schemes") else {
            return default_release();
        };
        let Some(scheme) = schemes.get(scheme).and_then(Yaml::as_mapping) else {
            return false;
        };
        let archive_release = match scheme.get("archive") {
            None => default_release(),
            Some(archive) => archive.as_mapping().is_some_and(|archive| {
                archive
                    .get("config")
                    .map_or_else(default_release, |config| config.as_str() == Some("Release"))
            }),
        };
        let build = scheme
            .get("build")
            .and_then(|b| b.get("targets"))
            .and_then(|t| t.get(target));
        let archives_target = match build {
            None => false,
            Some(v) if v.as_str() == Some("all") => true,
            Some(v) => v.as_sequence().is_some_and(|actions| {
                actions
                    .iter()
                    .any(|action| action.as_str() == Some("archive"))
            }),
        };
        archives_target && archive_release
    }

    pub(super) fn configuration(&self, root: &Path, target: &str, config: &str) -> GenConfig {
        let mut result = GenConfig {
            settings: SettingsMap::new(),
            version_override: false,
            project_base: None,
            target_base: None,
            info: None,
            info_identity: Default::default(),
            complete: !self.data.contains_key("include") && !self.data.contains_key("<<"),
        };
        let target = self
            .data
            .get("targets")
            .and_then(|targets| targets.get(target))
            .and_then(Yaml::as_mapping);
        let Some(target) = target else {
            result.complete = false;
            return result;
        };
        result.complete &= target.get("type").and_then(Yaml::as_str) == Some("application")
            && target.get("platform").and_then(Yaml::as_str) == Some("iOS")
            && !target.contains_key("templates")
            && !target.contains_key("templateAttributes")
            && !target.contains_key("<<")
            && self
                .data
                .get("name")
                .and_then(Yaml::as_str)
                .is_some_and(display_name);
        if let Some(configs) = self.data.get("configs") {
            result.complete &= configs.as_mapping().is_some_and(|configs| {
                let profile = if config == "Release" {
                    "release"
                } else {
                    "debug"
                };
                configs.get(config).and_then(Yaml::as_str) == Some(profile)
                    && !configs.contains_key("<<")
            });
        }
        for (index, scope) in [&self.data, target].into_iter().enumerate() {
            if let Some(config_files) = scope.get("configFiles") {
                if let Some(map) = config_files.as_mapping() {
                    if let Some(value) = config_entry(map, config, &mut result.complete) {
                        let base = value
                            .as_str()
                            .and_then(|value| paths::literal_file(root, root, value));
                        result.complete &= base.is_some();
                        if index == 0 {
                            result.project_base = base;
                        } else {
                            result.target_base = base;
                        }
                    }
                } else {
                    result.complete = false;
                }
            }
            if let Some(settings) = scope.get("settings") {
                if let Some(map) = settings.as_mapping() {
                    merge_yaml_settings(map, config, &mut result);
                } else {
                    result.complete = false;
                }
            }
        }
        if let Some(info) = target.get("info") {
            result.info = info
                .get("path")
                .and_then(Yaml::as_str)
                .and_then(|path| paths::literal_file(root, root, path));
            result.complete &= result.info.is_some();
            if let Some(properties) = info.get("properties") {
                if let Some(properties) = properties.as_mapping() {
                    result.complete &= !properties.contains_key("<<");
                    for (key, expected) in PLIST_IDENTITY_KEYS.iter().zip(&mut result.info_identity)
                    {
                        if let Some(value) = properties.get(*key) {
                            *expected = value.as_str().map(str::to_owned);
                            result.complete &= expected.is_some();
                        }
                    }
                } else {
                    result.complete = false;
                }
            }
        }
        if let Some(entitlements) = target.get("entitlements") {
            let key = "CODE_SIGN_ENTITLEMENTS";
            // XcodeGen's generated entitlements section supplies the setting even
            // when it is not repeated in the explicit build settings.
            if let Some(path) = entitlements.get("path").and_then(Yaml::as_str) {
                result.complete &= paths::literal_file(root, root, path).is_some()
                    && result
                        .settings
                        .get(key)
                        .is_none_or(|value| value.as_str() == Some(path));
                result
                    .settings
                    .insert(key.to_owned(), Value::String(path.to_owned()));
            } else {
                result.complete = false;
            }
        }
        if let Some(target) = target.get("deploymentTarget").or_else(|| {
            self.data
                .get("options")?
                .get("deploymentTarget")?
                .get("iOS")
        }) {
            match yaml_setting(target) {
                Some(value) => {
                    let minimum = deployment_value(&value);
                    result.complete &= minimum.is_some()
                        && result
                            .settings
                            .get("IPHONEOS_DEPLOYMENT_TARGET")
                            .is_none_or(|other| deployment_value(other) == minimum);
                    result
                        .settings
                        .insert("IPHONEOS_DEPLOYMENT_TARGET".to_owned(), value);
                }
                None => result.complete = false,
            }
        }
        result
    }
}

fn config_entry<'a>(map: &'a Mapping, config: &str, complete: &mut bool) -> Option<&'a Yaml> {
    *complete &= !map.contains_key("<<");
    let mut matches = map.iter().filter(|(key, _)| {
        key.as_str()
            .is_some_and(|key| key.eq_ignore_ascii_case(config))
    });
    let entry = matches.next();
    if matches.next().is_some() || entry.is_some_and(|(key, _)| key.as_str() != Some(config)) {
        *complete = false;
    }
    entry.map(|(_, value)| value)
}

fn merge_yaml_settings(map: &Mapping, config: &str, output: &mut GenConfig) {
    if !(map.contains_key("base") || map.contains_key("groups") || map.contains_key("configs")) {
        yaml_assignments(map, output);
        return;
    }
    output.complete &= map
        .keys()
        .all(|key| matches!(key.as_str(), Some("base" | "groups" | "configs")))
        && map
            .get("groups")
            .is_none_or(|groups| groups.as_sequence().is_some_and(Vec::is_empty));
    if let Some(base) = map.get("base") {
        if let Some(base) = base.as_mapping() {
            yaml_assignments(base, output);
        } else {
            output.complete = false;
        }
    }
    if let Some(configs) = map.get("configs") {
        if let Some(configs) = configs.as_mapping() {
            if let Some(config) = config_entry(configs, config, &mut output.complete) {
                if let Some(entries) = config.as_mapping() {
                    yaml_assignments(entries, output);
                } else {
                    output.complete = false;
                }
            }
        } else {
            output.complete = false;
        }
    }
}

fn yaml_assignments(map: &Mapping, output: &mut GenConfig) {
    for (key, value) in map {
        let Some(key) = key.as_str() else {
            output.complete = false;
            continue;
        };
        output.complete &= key != "<<";
        let plain = plain_key(key);
        output.version_override |= VERSION_KEYS.contains(&plain);
        if let Some(value) = yaml_setting(value) {
            output.complete &= assign(&mut output.settings, key, &value);
        } else if relevant(plain) {
            output.complete = false;
        }
    }
}

fn yaml_setting(value: &Yaml) -> Option<Value> {
    match value {
        Yaml::String(s) => Some(Value::String(s.clone())),
        Yaml::Bool(b) => Some(Value::Bool(*b)),
        Yaml::Number(n) => serde_json::from_str(&n.to_string()).ok(),
        Yaml::Sequence(list) => list
            .iter()
            .map(|entry| entry.as_str().map(|s| Value::String(s.to_owned())))
            .collect::<Option<Vec<_>>>()
            .map(Value::Array),
        _ => None,
    }
}
