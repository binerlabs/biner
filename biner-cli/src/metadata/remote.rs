//! ASC CLI 7.16.0 (4ec961f). JSON:API reads are scoped to the verified parent;
//! a missing relationship, truncated page or 404 is not evidence of absence.
use super::{
    ResultFields, Target,
    input::{Fields, Inputs},
    media::Image,
    stale,
};
use crate::{
    build::BuildHost,
    operation::{Deadline, Failed, Outcome},
    plan,
    release_asc::{self, Asc, Response, Transport, VersionState, identifier},
};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs::OpenOptions,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

mod art;
pub(super) mod privacy;
mod submission;

#[derive(Serialize)]
pub(super) struct Change {
    operation: &'static str,
    selector: String,
    parent: String,
    resource_id: Option<String>,
    fields: Vec<String>,
    before_sha256: String,
    after_sha256: String,
    #[serde(skip)]
    args: Vec<String>,
    #[serde(skip)]
    files: Vec<Image>,
}

impl Change {
    fn new(
        operation: &'static str,
        selector: String,
        parent: &str,
        id: Option<&str>,
        before: &impl Serialize,
        after: &impl Serialize,
        args: &[&str],
    ) -> Outcome<Self> {
        Ok(Self {
            operation,
            selector,
            parent: parent.into(),
            resource_id: id.map(str::to_owned),
            fields: Vec::new(),
            before_sha256: plan::digest(before)?,
            after_sha256: plan::digest(after)?,
            args: args.iter().map(|s| (*s).to_owned()).collect(),
            files: Vec::new(),
        })
    }

    #[cfg(test)]
    pub(super) fn args(&self) -> &[String] {
        &self.args
    }
}

#[derive(Default)]
pub(super) struct Scan {
    pub version: String,
    pub changes: Vec<Change>,
    pub verified: BTreeMap<String, Vec<String>>,
}

fn evidence() -> Failed {
    Failed::blocked(
        "metadata_unverified",
        "Check ASC access and the exact resource, relationship, supported locale and editable state. No ambiguous row authorizes a write.",
    )
}

fn id(value: &Value, kind: &str) -> Outcome<String> {
    if value["type"] != kind {
        return Err(evidence());
    }
    value["id"]
        .as_str()
        .filter(|s| identifier(s))
        .map(str::to_owned)
        .ok_or_else(evidence)
}

fn relation(row: &Value, field: &str, kind: &str) -> Outcome<Option<String>> {
    let value = row["relationships"][field]
        .get("data")
        .ok_or_else(evidence)?;
    if value.is_null() {
        return Ok(None);
    }
    id(value, kind).map(Some)
}

/// The HTTP status of ASC's final JSON error line, if any.
fn http_status(response: &Response) -> Option<u64> {
    std::str::from_utf8(&response.stderr)
        .ok()
        .and_then(|s| s.lines().last())
        .and_then(|line| serde_json::from_str::<Value>(line).ok())
        .and_then(|v| v["error"]["http_status"].as_u64())
}

fn single<'a>(mut items: impl Iterator<Item = &'a Value>) -> Outcome<Option<&'a Value>> {
    let first = items.next();
    if items.next().is_some() {
        return Err(evidence());
    }
    Ok(first)
}

struct Reader<'a, T> {
    asc: &'a mut Asc<T>,
    d: Deadline,
}

impl<T: Transport> Reader<'_, T> {
    fn read(&mut self, args: &[&str]) -> Outcome<Value> {
        let argv: Vec<_> = args.iter().map(OsStr::new).collect();
        for attempt in 0..=2 {
            let response = self.asc.0.call(false, &argv, self.d)?;
            if response.code == 0 {
                let body: Value = serde_json::from_slice(&response.stdout).map_err(|_| {
                    Failed::new("metadata_response_invalid", "ASC returned malformed JSON.")
                })?;
                let next = &body["links"]["next"];
                if !body.is_object()
                    || body.get("errors").is_some()
                    || (!next.is_null() && next != "")
                {
                    return Err(evidence());
                }
                return Ok(body);
            }
            if attempt == 2 || !matches!(http_status(&response), Some(502 | 504)) {
                return Err(release_asc::response_failure(&response));
            }
            self.d.left()?;
        }
        unreachable!()
    }

    fn list(&mut self, args: &[&str], kind: &str) -> Outcome<Vec<Value>> {
        let mut envelope = self.read(args)?;
        let Value::Array(rows) = envelope["data"].take() else {
            return Err(evidence());
        };
        let mut seen = BTreeSet::new();
        if rows.len() > 2000
            || envelope["meta"]["paging"]["total"]
                .as_u64()
                .is_some_and(|n| n != rows.len() as u64)
        {
            return Err(evidence());
        }
        for row in &rows {
            if !seen.insert(id(row, kind)?) {
                return Err(evidence());
            }
        }
        Ok(rows)
    }
}

fn flag(field: &str) -> Outcome<&'static str> {
    Ok(match field {
        "name" | "referenceName" => "--name",
        "subtitle" => "--subtitle",
        "privacyPolicyUrl" => "--privacy-policy-url",
        "privacyChoicesUrl" => "--privacy-choices-url",
        "description" => "--description",
        "keywords" => "--keywords",
        "promotionalText" => "--promotional-text",
        "marketingUrl" => "--marketing-url",
        "supportUrl" => "--support-url",
        "whatsNew" => "--whats-new",
        "primaryCategory" => "--primary",
        "secondaryCategory" => "--secondary",
        "badge" => "--event-type",
        "deepLink" => "--deep-link",
        "primaryLocale" => "--primary-locale",
        "longDescription" => "--long-description",
        "shortDescription" => "--short-description",
        "copyright" => "--copyright",
        "contentRightsDeclaration" => "--content-rights",
        "reviewNote" => "--review-note",
        _ => return super::submission::age_flag(field).ok_or_else(evidence),
    })
}

impl Scan {
    fn diff(
        &mut self,
        selector: String,
        parent: &str,
        existing: Option<(&str, &Value)>,
        desired: &Fields,
        args: &[&str],
    ) -> Outcome {
        let mut before = BTreeMap::new();
        let mut after = BTreeMap::new();
        for (key, value) in desired {
            let old = existing
                .and_then(|(_, fields)| fields.get(key))
                .unwrap_or(&Value::Null);
            if !old.is_null()
                && !(old.is_string() && value.is_string() || old.is_boolean() && value.is_boolean())
            {
                return Err(evidence());
            }
            if old != value {
                before.insert(key, old);
                after.insert(key.clone(), value);
            }
        }
        if after.is_empty() {
            self.verified
                .insert(selector, vec![existing.ok_or_else(evidence)?.0.to_owned()]);
            return Ok(());
        }
        let mut change = Change::new(
            if existing.is_some() {
                "update"
            } else {
                "create"
            },
            selector,
            parent,
            existing.map(|(id, _)| id),
            &before,
            &after,
            args,
        )?;
        if change.selector != "review" {
            if change.selector == "categories" && !after.contains_key("primaryCategory") {
                change.args.extend([
                    "--primary".into(),
                    desired["primaryCategory"]
                        .as_str()
                        .ok_or_else(evidence)?
                        .into(),
                ]);
            }
            for (field, value) in &after {
                let value = match value {
                    Value::String(s) => s.clone(),
                    Value::Bool(b) => b.to_string(),
                    _ => return Err(evidence()),
                };
                change.args.extend([flag(field)?.to_owned(), value]);
            }
        }
        change.fields.extend(after.into_keys());
        self.changes.push(change);
        Ok(())
    }
}

fn localization<'a>(
    rows: &'a [Value],
    locale: &str,
    kind: &str,
) -> Outcome<Option<(String, &'a Value)>> {
    if rows
        .iter()
        .any(|r| r["attributes"]["locale"].as_str().is_none_or(str::is_empty))
    {
        return Err(evidence());
    }
    single(rows.iter().filter(|r| r["attributes"]["locale"] == locale))?
        .map(|row| Ok((id(row, kind)?, &row["attributes"])))
        .transpose()
}

pub(super) fn inspect<T: Transport>(
    asc: &mut Asc<T>,
    target: &Target,
    input: &Inputs,
    d: Deadline,
) -> Outcome<Scan> {
    let app = asc.bind_app(&target.identity, Some(&target.app), &target.team, d)?;
    let version = asc.version(&app, &target.identity, d)?;
    if input.event.is_none() && version.state != VersionState::Editable {
        return Err(Failed::blocked(
            "metadata_not_editable",
            "Select an editable iOS App Store version.",
        ));
    }
    let mut reader = Reader { asc, d };
    let version_id = version.id;
    let mut scan = Scan {
        version: version_id.clone(),
        ..Default::default()
    };
    let supported = reader.read(&[
        "localizations",
        "supported-locales",
        "--version",
        &version_id,
    ])?;
    let locales = supported["locales"].as_array().ok_or_else(evidence)?;
    let unsupported = |key: &String| !locales.iter().any(|l| l["locale"] == *key);
    if supported["versionId"] != version_id
        || input.locales.keys().any(unsupported)
        || input
            .event
            .as_ref()
            .is_some_and(|e| e.localizations.keys().any(unsupported))
    {
        return Err(evidence());
    }
    if let Some(event) = &input.event {
        reader.event(&mut scan, &app, event, &input.assets)?;
        return Ok(scan);
    }
    let app_view = reader.read(&[
        "apps",
        "view",
        "--id",
        &app,
        "--fields",
        "bundleId,primaryLocale,contentRightsDeclaration",
    ])?;
    if id(&app_view["data"], "apps")? != app
        || app_view["data"]["attributes"]["bundleId"] != target.identity.bundle_id
        || app_view["data"]["attributes"]["primaryLocale"] != input.primary
    {
        return Err(evidence());
    }
    let versions = reader.list(
        &[
            "versions",
            "list",
            "--app",
            &app,
            "--platform",
            "IOS",
            "--include",
            "app",
            "--paginate",
        ],
        "appStoreVersions",
    )?;
    let mut update = false;
    let mut current = None;
    for row in &versions {
        if row["attributes"]["platform"] != "IOS"
            || relation(row, "app", "apps")?.as_deref() != Some(&app)
        {
            return Err(evidence());
        }
        let state = row["attributes"]["appVersionState"]
            .as_str()
            .or_else(|| row["attributes"]["appStoreState"].as_str())
            .ok_or_else(evidence)?;
        if row["id"] == version_id {
            if row["attributes"]["versionString"] != target.identity.version
                || VersionState::parse(state) != VersionState::Editable
            {
                return Err(evidence());
            }
            current = Some(state);
        } else if matches!(
            state,
            "READY_FOR_DISTRIBUTION"
                | "READY_FOR_SALE"
                | "REPLACED_WITH_NEW_VERSION"
                | "DEVELOPER_REMOVED_FROM_SALE"
                | "REMOVED_FROM_SALE"
        ) {
            update = true;
        }
    }
    let state = current.ok_or_else(evidence)?;
    if input
        .locales
        .values()
        .any(|(_, copy)| copy.contains_key("whatsNew") != update)
    {
        return Err(Failed::blocked(
            "metadata_release_notes",
            "Supply whatsNew for every update locale, but omit it for the first App Store version.",
        ));
    }
    let infos = reader.list(
        &[
            "apps",
            "info",
            "list",
            "--app",
            &app,
            "--include",
            "app,primaryCategory,secondaryCategory",
        ],
        "appInfos",
    )?;
    let info = single(infos.iter().filter(|row| {
        row["attributes"]["state"]
            .as_str()
            .or_else(|| row["attributes"]["appStoreState"].as_str())
            == Some(state)
    }))?
    .ok_or_else(evidence)?;
    if relation(info, "app", "apps")?.as_deref() != Some(&app) {
        return Err(evidence());
    }
    let info_id = id(info, "appInfos")?;
    let categories = reader.list(&["categories", "list", "--paginate"], "appCategories")?;
    let mut existing = Value::Object(Default::default());
    for (field, desired) in &input.categories {
        if !categories.iter().any(|r| r["id"] == *desired) {
            return Err(evidence());
        }
        existing[field] = Value::from(relation(info, field, "appCategories")?);
    }
    scan.diff(
        "categories".into(),
        &info_id,
        Some((&info_id, &existing)),
        &input.categories,
        &["categories", "set", "--app", &app, "--app-info", &info_id],
    )?;
    let names = reader.list(
        &[
            "localizations",
            "list",
            "--app",
            &app,
            "--type",
            "app-info",
            "--app-info",
            &info_id,
            "--paginate",
        ],
        "appInfoLocalizations",
    )?;
    let texts = reader.list(
        &[
            "localizations",
            "list",
            "--version",
            &version_id,
            "--include",
            "appStoreVersion",
            "--paginate",
        ],
        "appStoreVersionLocalizations",
    )?;
    for row in &texts {
        if relation(row, "appStoreVersion", "appStoreVersions")?.as_deref() != Some(&version_id) {
            return Err(evidence());
        }
    }
    for (locale, (name, copy)) in &input.locales {
        if let Some((local_id, attrs)) = localization(&names, locale, "appInfoLocalizations")? {
            if attrs["name"] == name["name"] {
                scan.verified
                    .insert(format!("name:{locale}"), vec![local_id.clone()]);
            }
            scan.diff(
                format!("app-info:{locale}"),
                &info_id,
                Some((&local_id, attrs)),
                name,
                &[
                    "localizations",
                    "update",
                    "--type",
                    "app-info",
                    "--app",
                    &app,
                    "--id",
                    &local_id,
                ],
            )?;
        } else {
            let seed = Fields::from([("name".into(), name["name"].clone())]);
            scan.diff(
                format!("name:{locale}"),
                &info_id,
                None,
                &seed,
                &[
                    "apps",
                    "rename",
                    "--app",
                    &app,
                    "--app-info",
                    &info_id,
                    "--locale",
                    locale,
                ],
            )?;
        }
        let selector = format!("version:{locale}");
        if let Some((local_id, attrs)) =
            localization(&texts, locale, "appStoreVersionLocalizations")?
        {
            scan.diff(
                selector,
                &version_id,
                Some((&local_id, attrs)),
                copy,
                &["localizations", "update", "--app", &app, "--id", &local_id],
            )?;
            if let Some(assets) = input.assets.get(locale) {
                reader.screenshots(&mut scan, locale, &local_id, &assets.groups)?;
                if !assets.placements.is_empty() {
                    reader.placements(&mut scan, &app, locale, &local_id, &assets.placements)?;
                }
            }
        } else {
            scan.diff(
                selector,
                &version_id,
                None,
                copy,
                &[
                    "localizations",
                    "create",
                    "--app",
                    &app,
                    "--version",
                    &version_id,
                    "--locale",
                    locale,
                ],
            )?;
        }
    }
    let version = reader.read(&[
        "versions",
        "view",
        "--version-id",
        &version_id,
        "--include",
        "app,appStoreReviewDetail",
    ])?;
    let row = &version["data"];
    if id(row, "appStoreVersions")? != version_id
        || relation(row, "app", "apps")?.as_deref() != Some(&app)
    {
        return Err(evidence());
    }
    let detail = relation(row, "appStoreReviewDetail", "appStoreReviewDetails")?;
    let details = if let Some(expected) = &detail {
        let mut response =
            reader.read(&["review", "details-for-version", "--version-id", &version_id])?;
        if id(&response["data"], "appStoreReviewDetails")? != *expected {
            return Err(evidence());
        }
        let attrs = response
            .get_mut("data")
            .and_then(|row| row.get_mut("attributes"))
            .ok_or_else(evidence)?
            .take();
        let demo = input
            .review
            .get("demoAccountRequired")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let configured = attrs["demoAccountName"]
            .as_str()
            .is_some_and(|s| !s.is_empty());
        if attrs["demoAccountRequired"] != demo
            || configured != demo
            || demo
                && (attrs["demoAccountName"] != input.review["demoAccountName"]
                    || attrs["demoAccountPassword"] != "(redacted)")
        {
            return Err(Failed::blocked(
                "review_demo_conflict",
                "Verify the exact demo account and credentials in ASC before changing review details.",
            ));
        }
        Some(attrs)
    } else if input.review.get("demoAccountRequired") == Some(&Value::Bool(true)) {
        return Err(Failed::blocked(
            "unsupported_capability",
            "Configure the required demo credentials using ASC; Biner never creates or rotates passwords.",
        ));
    } else {
        None
    };
    scan.diff(
        "review".into(),
        &version_id,
        detail.as_deref().zip(details.as_ref()),
        &input.review,
        &[
            "review",
            "details",
            "set",
            "--app",
            &app,
            "--version-id",
            &version_id,
            "--file",
        ],
    )?;
    if let Some(s) = &input.submission {
        let parents = submission::Parents {
            app: &app,
            version: &version_id,
            info: &info_id,
            app_attrs: &app_view["data"]["attributes"],
            version_attrs: &row["attributes"],
        };
        reader.submission(&mut scan, &parents, s)?;
    }
    Ok(scan)
}

pub(super) struct Session<'a> {
    pub host: &'a BuildHost,
    pub root: &'a Path,
    pub target: &'a Target,
    pub input: &'a Inputs,
    pub deadline: Deadline,
}

fn private_file(path: &Path, bytes: &[u8]) -> Outcome {
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

impl Session<'_> {
    fn apply<T: Transport>(&self, asc: &mut Asc<T>, change: &Change) -> Outcome<plan::Intent> {
        let mut args: Vec<_> = change.args.iter().map(OsStr::new).collect();
        let staging;
        let file;
        if !change.files.is_empty() || change.selector == "review" {
            staging = tempfile::tempdir_in(plan::dir(self.host, self.root, "intents")?)?;
            if change.selector == "review" {
                file = staging.path().join("review.json");
                let contents = serde_json::to_vec(&self.input.review).map_err(|_| evidence())?;
                private_file(&file, &contents)?;
            } else {
                for (index, image) in change.files.iter().enumerate() {
                    self.deadline.left()?;
                    let name = format!("{:02}-{}.{}", index + 1, image.sha256, image.extension());
                    private_file(&staging.path().join(name), &image.contents(self.root)?)?;
                }
                file = if change.operation == "append" {
                    staging.path().to_owned()
                } else {
                    let image = &change.files[0];
                    staging
                        .path()
                        .join(format!("01-{}.{}", image.sha256, image.extension()))
                };
            }
            args.push(file.as_os_str());
        }
        let key = format!(
            "metadata:{}:{}:{}",
            self.target.app, change.parent, change.selector
        );
        self.deadline.left()?;
        let intent = plan::intent(self.host, self.root, &key, &(self.target, change))?;
        // Neither an exit code nor a successful upload receipt proves delivery.
        // Even a lost response gets one read-back, never a write retry.
        let _reply = asc.0.call(true, &args, self.deadline);
        Ok(intent)
    }

    /// Applies ASC changes in order, each verified by a fresh inspection, then the
    /// App Privacy change, which discovery always places last.
    pub fn reconcile<T: Transport>(
        &self,
        asc: &mut Asc<T>,
        version: &str,
        result: &mut ResultFields,
        mut web: Option<&mut dyn privacy::Web>,
    ) -> Outcome {
        let last_asc = result
            .changes
            .iter()
            .rposition(|c| c.selector != privacy::SELECTOR);
        for (index, action) in result.changes.iter().enumerate() {
            if action.selector == privacy::SELECTOR {
                let web = web.as_deref_mut().ok_or_else(plan::unresolved)?;
                let proof = privacy::execute(self, web, action)?;
                result.verified.insert(privacy::SELECTOR.into(), proof);
                continue;
            }
            let intent = self.apply(asc, action)?;
            let unresolved = plan::unresolved;
            let scan = inspect(asc, self.target, self.input, self.deadline).map_err(|err| {
                if err.code == "metadata_processing" {
                    err
                } else {
                    unresolved()
                }
            })?;
            if scan.version != version {
                return Err(unresolved());
            }
            let proof = scan.verified.get(&action.selector).ok_or_else(unresolved)?;
            if action
                .resource_id
                .as_ref()
                .is_some_and(|id| !proof.contains(id))
            {
                return Err(unresolved());
            }
            intent.finish(&(proof, &action.after_sha256))?;
            let carried = result.verified.remove(privacy::SELECTOR);
            result.verified = scan.verified;
            if let Some(proof) = carried {
                result.verified.insert(privacy::SELECTOR.into(), proof);
            }
            for remaining in result.changes[index + 1..]
                .iter()
                .filter(|c| c.selector != privacy::SELECTOR)
            {
                if !scan.changes.iter().any(|c| {
                    c.selector == remaining.selector
                        && c.parent == remaining.parent
                        && c.resource_id == remaining.resource_id
                        && c.before_sha256 == remaining.before_sha256
                        && c.after_sha256 == remaining.after_sha256
                }) {
                    return Err(stale());
                }
            }
            if Some(index) == last_asc && !scan.changes.is_empty() {
                return Err(Failed::blocked(
                    "metadata_replan",
                    "New parent IDs or changed state require another metadata --plan --auth before further writes.",
                ));
            }
        }
        Ok(())
    }
}
