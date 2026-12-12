//! Read only existing evidence indexes. Paths inside those records are never opened.
use super::*;
use access::{Entries, directory_at, private_bytes};
use evidence::{ReleaseIndex, index_stem};
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

#[derive(Default)]
pub(super) struct References {
    attempts: BTreeSet<[u8; 14]>,
    entries: usize,
}

impl References {
    pub(super) fn contains(&self, id: &str) -> bool {
        let mut name: [u8; 14] = id.as_bytes().try_into().expect("validated attempt name");
        name.make_ascii_lowercase();
        self.attempts.contains(&name)
    }

    fn collect(&mut self, value: &Value) {
        match value {
            Value::String(s) => self.collect_names(s),
            Value::Array(items) => items.iter().for_each(|v| self.collect(v)),
            Value::Object(fields) => {
                for (name, item) in fields {
                    self.collect_names(name);
                    self.collect(item);
                }
            }
            _ => (),
        }
    }

    fn collect_names(&mut self, text: &str) {
        for raw in text.as_bytes().array_windows::<14>() {
            if raw[..8].eq_ignore_ascii_case(b"attempt-")
                && raw[8..].iter().all(u8::is_ascii_alphanumeric)
            {
                let mut id = *raw;
                id.make_ascii_lowercase();
                self.attempts.insert(id);
            }
        }
    }

    fn visit(
        &mut self,
        dir: &File,
        deadline: Deadline,
        mut f: impl FnMut(&mut Self, &CStr) -> Outcome,
    ) -> Outcome {
        let stamp = Stamp::of(&dir.metadata()?);
        let mut entries = Entries::open(dir)?;
        while let Some(name) = entries.next()? {
            deadline.left()?;
            self.entries += 1;
            if self.entries > LIMIT {
                return Err(unsafe_cache().into());
            }
            f(self, name)?;
        }
        stamp.unchanged(dir, c".", true)
    }

    fn record(&mut self, contents: &[u8]) -> io::Result<Value> {
        let StrictValue(value) = serde_json::from_slice(contents).map_err(io::Error::other)?;
        if value["schema_version"] != 1 {
            return Err(unsafe_cache());
        }
        self.collect(&value);
        Ok(value)
    }

    fn read(&mut self, dir: &File, name: &CStr, device: u64) -> io::Result<Value> {
        self.record(&private_bytes(dir, name, device)?)
    }

    pub(super) fn product(
        dir: &File,
        device: u64,
        root: &Path,
        products: &Path,
    ) -> io::Result<Self> {
        let mut refs = Self::default();
        let record = match refs.read(dir, c"run-product.json", device) {
            Ok(record) => record,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(refs),
            Err(e) => return Err(e),
        };
        if record["root"].as_str().map(Path::new) != Some(root)
            || record["configuration"] != "Debug"
            || !record["created_at_unix"].is_u64()
            || !digest(&record["product_sha256"])
            || !["target", "scheme", "arch", "destination", "bundle_id"]
                .iter()
                .all(|key| record[*key].as_str().is_some_and(|s| !s.trim().is_empty()))
            || !record["developer"]
                .as_str()
                .is_some_and(|s| Path::new(s).is_absolute())
            || !record["app"].as_str().map(Path::new).is_some_and(|app| {
                app.parent() == Some(products) && app.extension() == Some(OsStr::new("app"))
            })
        {
            return Err(unsafe_cache());
        }
        Ok(refs)
    }

    pub(super) fn release(cache: &File, device: u64, deadline: Deadline) -> Outcome<Self> {
        let mut refs = Self::default();
        let release_name = c"release-v1";
        let Some(release) = optional(cache, release_name, device)? else {
            return Ok(refs);
        };
        let release_stamp = Stamp::of(&release.metadata()?);
        let mut index = ReleaseIndex::default();
        refs.visit(&release, deadline, |refs, name| {
            if name != c"reconcile" {
                if !name.to_str().is_ok_and(attempt) {
                    return Err(unsafe_cache().into());
                }
                let dir = directory_at(&release, name, device, 0o077)?;
                let stamp = Stamp::of(&dir.metadata()?);
                let (_, receipt, contents) = evidence::archive_receipt(&dir, device)?;
                refs.record(&contents)?;
                stamp.unchanged(&release, name, true)?;
                index.add(receipt);
            }
            Ok(())
        })?;
        if let Some(reconcile) = optional(&release, c"reconcile", device)? {
            let stamp = Stamp::of(&reconcile.metadata()?);
            refs.visit(&reconcile, deadline, |refs, name| {
                let text = name.to_str().map_err(io::Error::other)?;
                if index_stem(text, ".lock").is_some() {
                    access::private_stamp(&reconcile, name, device)?;
                } else {
                    let contents = private_bytes(&reconcile, name, device)?;
                    let (_, state) = index.journal(text, &contents, deadline)?;
                    if state.unresolved {
                        return Err(unsafe_cache().into());
                    }
                    refs.record(&contents)?;
                }
                Ok(())
            })?;
            stamp.unchanged(&release, c"reconcile", true)?;
        }
        release_stamp.unchanged(cache, release_name, true)?;
        Ok(refs)
    }

    pub(super) fn project(
        cache: &File,
        root: &Path,
        device: u64,
        deadline: Deadline,
    ) -> Outcome<Self> {
        let mut refs = Self::default();
        let Some(base) = optional(cache, c"automation-v1", device)? else {
            return Ok(refs);
        };
        let name =
            CString::new(plan::hash(root.as_os_str().as_bytes())).map_err(io::Error::other)?;
        let Some(project) = optional(&base, &name, device)? else {
            return Ok(refs);
        };
        let stamp = Stamp::of(&project.metadata()?);
        if let Some(version) = optional(&project, c"version", device)? {
            let before = Stamp::of(&version.metadata()?);
            // Any pending marker, even unreadable, malformed or a link,
            // protects the root until version recovery has been reconciled.
            if !matches!(stat_at(&version, c"pending.json"), Err(e) if e.kind() == io::ErrorKind::NotFound)
            {
                return Err(Failed::blocked(
                    "version_recovery_required",
                    "Reconcile the private, pending version recovery before cleaning logs for this project.",
                ));
            }
            before.unchanged(&project, c"version", true)?;
        }
        for kind in [c"runs", c"qa", c"intents", c"aso"] {
            let Some(dir) = optional(&project, kind, device)? else {
                continue;
            };
            let before = Stamp::of(&dir.metadata()?);
            refs.visit(&dir, deadline, |refs, name| match kind.to_bytes() {
                b"qa" | b"runs" => refs.run(&dir, name, kind == c"qa", root, device, deadline),
                b"aso" if !name.to_bytes().starts_with(b"tracking-") => Ok(()),
                _ => refs.intent(&dir, name, kind == c"aso", device),
            })?;
            before.unchanged(&project, kind, true)?;
        }
        stamp.unchanged(&base, &name, true)?;
        Ok(refs)
    }

    fn run(
        &mut self,
        base: &File,
        name: &CStr,
        qa: bool,
        root: &Path,
        device: u64,
        deadline: Deadline,
    ) -> Outcome {
        let id = name.to_str().map_err(io::Error::other)?;
        if !generated_name(id, "run-", 20) {
            return Err(unsafe_cache().into());
        }
        let dir = directory_at(base, name, device, 0o077)?;
        let before = Stamp::of(&dir.metadata()?);
        let primary = if qa { c"candidate.json" } else { c"run.json" };
        let record = self.read(&dir, primary, device)?;
        let valid = if qa {
            record["root"].as_str().map(Path::new) == Some(root)
                && record["configuration"] == "Debug"
                && digest(&record["fingerprint"])
                && digest(&record["product_sha256"])
                && record["identity"].is_object()
                && record["lineage"].is_object()
                && record["coverage"].is_object()
                && record["captures"].is_array()
                && record["results"].is_array()
        } else {
            record["scope"]["inputs"]["root"].as_str().map(Path::new) == Some(root)
                && record["digest"].as_str().is_some_and(|d| {
                    digest(&record["digest"])
                        && id.strip_prefix("run-") == Some(&plan::hash(d.as_bytes())[..20])
                })
                && record["stages"].as_array().is_some_and(|stages| {
                    stages
                        .iter()
                        .map(|s| {
                            s["stage"].as_str().filter(|_| {
                                s["artifacts"].as_array().is_some_and(|paths| {
                                    paths
                                        .iter()
                                        .all(|p| p.as_str().is_some_and(|p| !p.is_empty()))
                                })
                            })
                        })
                        .eq([
                            "resolve",
                            "preflight",
                            "setup",
                            "build",
                            "qa",
                            "deploy",
                            "metadata",
                            "archive",
                            "bind_qa",
                            "release",
                            "submit",
                            "delivery_state",
                        ]
                        .into_iter()
                        .map(Some))
                })
                && record["remote"].is_object()
                && record["created_at"]
                    .as_u64()
                    .zip(record["updated_at"].as_u64())
                    .is_some_and(|(a, b)| a <= b)
        };
        if record["run_id"] != id || !valid {
            return Err(unsafe_cache().into());
        }
        let mut visual = false;
        let mut bound = false;
        self.visit(&dir, deadline, |refs, item| {
            if item != primary {
                let contents = private_bytes(&dir, item, device)?;
                let aux = refs.record(&contents)?;
                match item.to_bytes() {
                    b"visual.json"
                        if qa
                            && aux["screens"].is_array()
                            && aux["source_lineage"].is_string()
                            && record["visual_sha256"] == plan::hash(&contents) =>
                    {
                        visual = true;
                    }
                    b"bound-candidate.json"
                        if qa
                            && aux["identity"] == record["identity"]
                            && digest(&aux["archive_sha256"])
                            && aux["tested_configuration"] == "Debug-iphonesimulator"
                            && aux["archive_configuration"] == "Release-iphoneos" =>
                    {
                        bound = true;
                    }
                    _ => return Err(unsafe_cache().into()),
                }
            }
            Ok(())
        })?;
        if qa && (visual == record["visual_sha256"].is_null() || bound && !visual) {
            return Err(unsafe_cache().into());
        }
        before.unchanged(base, name, true)
    }

    fn intent(&mut self, dir: &File, name: &CStr, aso: bool, device: u64) -> Outcome {
        let text = name.to_str().map_err(io::Error::other)?;
        let record = self.read(dir, name, device)?;
        let resolved = if aso {
            let key = text
                .strip_prefix("tracking-")
                .and_then(|s| index_stem(s, ".json"));
            record["verified_at"].as_u64().is_some_and(|time| time > 0)
                && digest(&record["approval_digest"])
                && digest(&record["expected"])
                && record["app_id"]
                    .as_str()
                    .zip(record["storefront"].as_str())
                    .is_some_and(|(app, country)| {
                        !app.trim().is_empty()
                            && country.len() == 2
                            && country.bytes().all(|b| b.is_ascii_uppercase())
                            && plan::digest(&(app, country))
                                .is_ok_and(|expected| key == Some(expected.as_str()))
                    })
        } else if let Some(key) = text.strip_prefix("deploy-") {
            let checked = &record["verified"];
            index_stem(key, ".json").is_some()
                && [
                    "approval_digest",
                    "fingerprint",
                    "dist_digest",
                    "target_digest",
                ]
                .iter()
                .all(|field| digest(&record[*field]))
                && ["worker_id", "version_id", "deployment_id"]
                    .iter()
                    .all(|field| checked[*field].as_str().is_some_and(|s| !s.is_empty()))
                && checked["message_sha256"]
                    == plan::hash(
                        format!(
                            "biner:{}:{}",
                            record["approval_digest"].as_str().unwrap_or_default(),
                            record["dist_digest"].as_str().unwrap_or_default(),
                        )
                        .as_bytes(),
                    )
        } else {
            index_stem(text, ".json").is_some()
                && record["started_at"]
                    .as_u64()
                    .zip(record["verified_at"].as_u64())
                    .is_some_and(|(a, b)| a <= b)
                && digest(&record["action_sha256"])
                && record["proof"]
                    .as_object()
                    .is_some_and(|proof| !proof.is_empty())
        };
        resolved.then_some(()).ok_or_else(|| unsafe_cache().into())
    }
}

fn optional(dir: &File, name: &CStr, device: u64) -> io::Result<Option<File>> {
    match directory_at(dir, name, device, 0o077) {
        Ok(dir) => Ok(Some(dir)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn digest(value: &Value) -> bool {
    value.as_str().is_some_and(|s| hex(s.as_bytes(), 64))
}

// Value's default map deserializer overwrites duplicate keys, which could hide
// a retained attempt reference or select only the last intent state.
struct StrictValue(Value);
impl<'de> Deserialize<'de> for StrictValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Strict;
        impl<'de> Visitor<'de> for Strict {
            type Value = StrictValue;

            fn expecting(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                fmt.write_str("JSON without duplicate keys")
            }
            fn visit_bool<E: de::Error>(self, value: bool) -> Result<Self::Value, E> {
                Ok(StrictValue(value.into()))
            }
            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
                Ok(StrictValue(value.into()))
            }
            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
                Ok(StrictValue(value.into()))
            }
            fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
                Ok(StrictValue(value.into()))
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(StrictValue(value.into()))
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(StrictValue(Value::Null))
            }
            fn visit_seq<S: SeqAccess<'de>>(
                self,
                mut sequence: S,
            ) -> Result<Self::Value, S::Error> {
                let mut items = Vec::new();
                while let Some(StrictValue(value)) = sequence.next_element()? {
                    items.push(value);
                }
                Ok(StrictValue(Value::Array(items)))
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut items = serde_json::Map::new();
                while let Some((key, StrictValue(value))) = map.next_entry()? {
                    if items.insert(key, value).is_some() {
                        return Err(de::Error::custom("duplicate evidence key"));
                    }
                }
                Ok(StrictValue(Value::Object(items)))
            }
        }
        deserializer.deserialize_any(Strict)
    }
}
