use super::{LocalError, ResultFields, invalid, local::entries, media, read_local, submission};
use crate::{
    config::{AutomationProject, Service},
    operation::{self, Deadline, Failed, Outcome},
    plan,
    release_asc::identifier,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
};

// ASC 7.16.0 internal/cli/shared/app_store_localizations.go. The version-specific
// supported-locales response is checked independently during discovery.
const LOCALES: &str = "ar-SA bn-BD ca cs da de-DE el en-AU en-CA en-GB en-US es-ES es-MX fi fr-CA fr-FR gu-IN he hi hr hu id it ja kn-IN ko ml-IN mr-IN ms nl-NL no or-IN pa-IN pl pt-BR pt-PT ro ru sk sl-SI sv ta-IN te-IN th tr uk ur-PK vi zh-Hans zh-Hant";
const LOCALE_ADVICE: &str = "Use a canonical ASC metadata locale (for example en-US, id or ja).";
pub(super) const STANDARD_EULA: &str =
    "https://www.apple.com/legal/internet-services/itunes/dev/stdeula/";
pub(super) const DOCUMENT_LIMIT: u64 = 1024 * 1024;
pub(super) const INFO_DIR: &str = "app-store/metadata/app-info";
pub(super) const VERSION_DIR: &str = "app-store/metadata/version";

#[derive(Default, Serialize)]
pub(super) struct Inventory {
    pub locales: Vec<String>,
    pub images: Vec<media::Image>,
    pub scaling_exceptions: Vec<String>,
    pub event_keys: BTreeSet<String>,
    pub promotion_files: usize,
    pub declaration_entries: Option<usize>,
    pub review_configured: bool,
    pub iap_review_required: bool,
    pub notices: Vec<&'static str>,
    /// Sections declared in app-store/SUBMISSION.json, in schema order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub submission: Vec<&'static str>,
}

pub(super) type Fields = BTreeMap<String, Value>;

#[derive(Default)]
pub(super) struct Inputs {
    pub primary: String,
    pub locales: BTreeMap<String, (Fields, Fields)>,
    pub categories: Fields,
    pub review: Fields,
    pub assets: BTreeMap<String, media::Assets>,
    pub event: Option<Event>,
    pub submission: Option<submission::Submission>,
    /// The validated APP_PRIVACY.json bytes, only with `metadata.publish_app_privacy`.
    pub privacy: Option<Vec<u8>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Event {
    pub key: String,
    pub reference_name: String,
    pub badge: String,
    pub deep_link: String,
    pub primary_locale: String,
    pub localizations: BTreeMap<String, Fields>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Privacy {
    schema_version: u32,
    data_usages: Vec<Usage>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Usage {
    category: Option<String>,
    #[serde(default)]
    purposes: Vec<String>,
    data_protections: Vec<String>,
}

fn token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 100
        && value
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

impl Privacy {
    // The scoped API cannot publish declarations. Check the canonical declaration
    // shape, not the truth of collection or the web-session-only live catalog.
    fn validate(&self) -> Outcome<usize> {
        let fail = || {
            invalid(
                "Correct APP_PRIVACY.json schemaVersion 1 and dataUsages; do not mix DATA_NOT_COLLECTED with collected data.",
            )
        };
        if self.schema_version != 1 || self.data_usages.is_empty() {
            return Err(fail());
        }
        for row in &self.data_usages {
            if row
                .data_protections
                .iter()
                .any(|s| s == "DATA_NOT_COLLECTED")
            {
                if self.data_usages.len() != 1
                    || row.data_protections.len() != 1
                    || row.category.is_some()
                    || !row.purposes.is_empty()
                {
                    return Err(fail());
                }
            } else if row.category.as_deref().is_none_or(|s| !token(s))
                || row.purposes.is_empty()
                    && row
                        .data_protections
                        .iter()
                        .any(|s| s != "DATA_USED_TO_TRACK_YOU")
                || !row.purposes.iter().all(|s| token(s))
                || row.data_protections.is_empty()
                || !row.data_protections.iter().all(|s| {
                    matches!(
                        s.as_str(),
                        "DATA_LINKED_TO_YOU" | "DATA_NOT_LINKED_TO_YOU" | "DATA_USED_TO_TRACK_YOU"
                    )
                })
            {
                return Err(fail());
            }
        }
        Ok(self.data_usages.len())
    }
}

pub(super) fn read(root: &Path, relative: &Path, limit: u64) -> Outcome<Vec<u8>> {
    if relative
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(invalid("Use a project-relative path without traversal."));
    }
    read_local(root, relative, limit).map_err(metadata_read_error)
}

fn metadata_read_error(error: LocalError) -> Failed {
    match error {
        LocalError::Limit => invalid("A metadata input exceeds its byte limit."),
        LocalError::Changed => super::stale(),
        LocalError::Timeout => Failed::new("timeout", "The operation deadline expired."),
        LocalError::Missing | LocalError::Unavailable | LocalError::Unsafe => Failed::new(
            "artifact_io",
            "Check local artifact paths, ownership, permissions and free space.",
        ),
    }
}

fn read_checked(path: &Path, meta: &fs::Metadata, limit: u64) -> Outcome<Vec<u8>> {
    if meta.len() > limit {
        return Err(invalid("A metadata input exceeds its byte limit."));
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let actual = file.metadata()?;
    if (
        actual.dev(),
        actual.ino(),
        actual.mode(),
        actual.nlink(),
        actual.uid(),
    ) != (meta.dev(), meta.ino(), meta.mode(), 1, unsafe {
        libc::geteuid()
    }) {
        return Err(super::stale());
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != meta.len() {
        return Err(super::stale());
    }
    Ok(bytes)
}

fn review_bytes(root: &Path, path: &Path) -> Outcome<Vec<u8>> {
    let unsafe_path = || {
        invalid(
            "Use an absolute canonical, owner-only 0600 review file outside every Git worktree and project.",
        )
    };
    if !path.is_absolute() || path.starts_with(root) || path.canonicalize().map_err(|_| unsafe_path())? != path
        || path.ancestors().skip(1).any(|dir| !matches!(dir.join(".git").symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)) {
        return Err(unsafe_path());
    }
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.mode() & 0o7777 != 0o600 {
        return Err(unsafe_path());
    }
    read_checked(path, &meta, 64 * 1024)
}

struct Documents<'a> {
    root: &'a Path,
    hashes: BTreeMap<PathBuf, String>,
    blockers: &'a mut Vec<String>,
}

impl Documents<'_> {
    fn document<T: DeserializeOwned>(
        &mut self,
        relative: &Path,
        required: bool,
    ) -> Outcome<Option<T>> {
        self.bytes(relative, required)?
            .map(|bytes| parse(relative, &bytes))
            .transpose()
    }

    /// The exact bytes whose hash enters the fingerprint.
    fn bytes(&mut self, relative: &Path, required: bool) -> Outcome<Option<Vec<u8>>> {
        if relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(invalid("Metadata documents must be project-relative."));
        }
        let bytes = match read_local(self.root, relative, DOCUMENT_LIMIT) {
            Ok(bytes) => bytes,
            Err(LocalError::Missing) => {
                if required {
                    self.blockers
                        .push(format!("Provide {}.", relative.display()));
                }
                return Ok(None);
            }
            Err(error) => return Err(metadata_read_error(error)),
        };
        self.hashes.insert(relative.to_owned(), plan::hash(&bytes));
        Ok(Some(bytes))
    }

    fn locales(&self, dir: &str, deadline: Deadline) -> Outcome<BTreeSet<String>> {
        let (locales, invalid_names) =
            locale_files(self.root, dir, deadline).map_err(metadata_read_error)?;
        if invalid_names {
            return Err(invalid(LOCALE_ADVICE));
        }
        Ok(locales)
    }
}

fn parse<T: DeserializeOwned>(relative: &Path, bytes: &[u8]) -> Outcome<T> {
    serde_json::from_slice(bytes)
        .map_err(|_| invalid(format!("Check the JSON fields in {}.", relative.display())))
}

pub(super) fn locale_files(
    root: &Path,
    dir: &str,
    deadline: Deadline,
) -> Result<(BTreeSet<String>, bool), LocalError> {
    let mut locales = BTreeSet::new();
    let mut invalid = false;
    let entries = match entries(root, Path::new(dir), deadline) {
        Ok(entries) => entries,
        Err(LocalError::Missing) => return Ok((locales, invalid)),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let name = Path::new(&entry.name);
        if name
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            if let Some(locale) = name
                .file_stem()
                .and_then(|stem| stem.to_str())
                .filter(|locale| check_locale(locale).is_ok())
            {
                locales.insert(locale.to_owned());
            } else {
                invalid = true;
            }
        }
    }
    Ok((locales, invalid))
}

pub(super) fn check_locale(locale: &str) -> Outcome {
    if !LOCALES.split_ascii_whitespace().any(|s| s == locale) {
        return Err(invalid(LOCALE_ADVICE));
    }
    Ok(())
}

pub(super) fn text(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s == s.trim()
        && s.chars().count() <= max
        && s.chars().all(|c| !c.is_control() || c == '\n')
}

pub(super) fn https(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    url.len() <= 2048
        && url.is_ascii()
        && !url.contains(['\\', '"', '<', '>'])
        && !url.contains(char::is_whitespace)
        && host.contains('.')
        && host.len() <= 253
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b == b'-' || b.is_ascii_alphanumeric())
        })
}

fn fields(values: &Fields, required: &[&str], optional: &[&str]) -> Outcome {
    for field in required {
        if !values.contains_key(*field) {
            return Err(invalid(format!("Supply the required {field} field.")));
        }
    }
    for (key, value) in values {
        let key = key.as_str();
        if !required.contains(&key) && !optional.contains(&key) {
            return Err(invalid(
                "Unexpected field in the selected metadata document.",
            ));
        }
        if key == "demoAccountRequired" && value.is_boolean() {
            continue;
        }
        let s = value
            .as_str()
            .ok_or_else(|| invalid(format!("Check {key} type.")))?;
        let valid = match key {
            "name" => text(s, 30) && s.chars().count() >= 2,
            "subtitle" => text(s, 30),
            "keywords" => s.len() <= 100 && s.split(',').all(|k| k.trim().chars().count() > 2),
            "promotionalText" => text(s, 170),
            "shortDescription" => text(s, 50),
            "longDescription" => text(s, 120),
            "privacyPolicyUrl" | "privacyChoicesUrl" | "marketingUrl" | "supportUrl" => https(s),
            "primaryCategory" | "secondaryCategory" => token(s),
            "contactEmail" => {
                s.split_once('@')
                    .is_some_and(|(u, h)| !u.is_empty() && h.contains('.') && !h.contains('@'))
                    && !s.contains(char::is_whitespace)
            }
            "contactPhone" => {
                s.starts_with('+')
                    && s.bytes().filter(u8::is_ascii_digit).count() >= 7
                    && s[1..]
                        .bytes()
                        .all(|b| b.is_ascii_digit() || b" ()-".contains(&b))
            }
            "demoAccountRequired" => false,
            _ => true,
        };
        if !valid
            || !text(s, 4000)
            || (s.contains('\n') && !matches!(key, "description" | "whatsNew" | "notes"))
        {
            return Err(invalid(format!(
                "Check {key}: use nonempty approved content within Apple's limits and HTTPS URLs."
            )));
        }
    }
    Ok(())
}

pub(super) fn app_info(info: &Fields) -> Outcome {
    fields(
        info,
        &["name", "subtitle", "privacyPolicyUrl"],
        &["privacyChoicesUrl"],
    )
}

pub(super) fn version_copy(version: &Fields, eula: &str) -> Outcome {
    fields(
        version,
        &[
            "description",
            "keywords",
            "supportUrl",
            "marketingUrl",
            "promotionalText",
        ],
        &["whatsNew"],
    )?;
    if !https(eula)
        || !version["description"]
            .as_str()
            .unwrap_or_default()
            .split_whitespace()
            .any(|word| {
                word.trim_start_matches(['(', ')', '.', ',', ';'])
                    .strip_prefix(eula)
                    .is_some_and(|trailing| {
                        trailing.trim_matches(['(', ')', '.', ',', ';']).is_empty()
                    })
            })
    {
        return Err(Failed::blocked(
            "metadata_eula_missing",
            "Include the exact approved HTTPS EULA link in each description and configure metadata.eula_url for a custom agreement.",
        ));
    }
    Ok(())
}

pub(super) fn localization(info: &Fields, version: &Fields, eula: &str) -> Outcome {
    app_info(info)?;
    version_copy(version, eula)
}

pub(super) fn select_locales(
    declared: &[String],
    info: &BTreeSet<String>,
    versions: &BTreeSet<String>,
) -> Outcome<BTreeSet<String>> {
    let mut locales: BTreeSet<_> = declared.iter().cloned().collect();
    if declared.len() != locales.len() {
        return Err(invalid("Duplicate metadata locales."));
    }
    if locales.is_empty() {
        locales.extend(info.union(versions).cloned());
    }
    for locale in &locales {
        check_locale(locale)?;
    }
    Ok(locales)
}

pub(super) fn localization_paths(version: &str, locale: &str) -> [PathBuf; 2] {
    [
        PathBuf::from(format!("{INFO_DIR}/{locale}.json")),
        PathBuf::from(format!("{VERSION_DIR}/{version}/{locale}.json")),
    ]
}

fn review(bytes: &[u8]) -> Outcome<Fields> {
    let review: Fields =
        serde_json::from_slice(bytes).map_err(|_| invalid("Check the private review JSON."))?;
    if review.contains_key("demoAccountPassword") {
        return Err(Failed::blocked(
            "unsupported_capability",
            "Configure demo credentials in ASC, not in Biner inputs.",
        ));
    }
    fields(
        &review,
        &[
            "contactFirstName",
            "contactLastName",
            "contactEmail",
            "contactPhone",
            "demoAccountRequired",
        ],
        &["notes", "demoAccountName"],
    )?;
    if review["demoAccountRequired"] == true && !review.contains_key("demoAccountName")
        || review["demoAccountRequired"] == false && review.contains_key("demoAccountName")
    {
        return Err(invalid(
            "Include demoAccountName only when demoAccountRequired is true.",
        ));
    }
    Ok(review)
}

fn event_valid(
    event: &Event,
    key: Option<&str>,
    assets: &BTreeMap<String, media::Assets>,
) -> Outcome {
    if !identifier(&event.key)
        || key.is_some_and(|key| key != event.key)
        || !text(&event.reference_name, 64)
        || !matches!(
            event.badge.as_str(),
            "LIVE_EVENT"
                | "PREMIERE"
                | "CHALLENGE"
                | "COMPETITION"
                | "NEW_SEASON"
                | "MAJOR_UPDATE"
                | "SPECIAL_EVENT"
        )
        || !event.localizations.contains_key(&event.primary_locale)
    {
        return Err(invalid(
            "Check the event key, referenceName, badge and primaryLocale.",
        ));
    }
    for (locale, copy) in &event.localizations {
        check_locale(locale)?;
        fields(copy, &["name", "shortDescription", "longDescription"], &[])?;
        if assets
            .get(locale)
            .and_then(|a| a.event.as_ref())
            .is_none_or(|e| e.key != event.key || e.deep_link != event.deep_link)
        {
            return Err(invalid(
                "Event key, deepLink and localization must match the approved artwork manifest.",
            ));
        }
    }
    Ok(())
}

pub(super) fn collect(
    p: &AutomationProject,
    d: Deadline,
    event: Option<&str>,
    result: &mut ResultFields,
) -> Outcome<Inputs> {
    let config = &p.spec.metadata;
    let mut docs = Documents {
        root: &p.root,
        hashes: BTreeMap::new(),
        blockers: &mut result.blockers,
    };
    let mut inputs = Inputs {
        primary: p.app.primary_locale.clone().unwrap_or_default(),
        ..Default::default()
    };
    let inventory = &mut result.inventory;
    inventory.notices.push("Creative approvals and scaling exceptions are local evidence only; rendering and publication are not observed.");
    let default = [PathBuf::from("app-store/ASSET_MANIFEST.json")];
    let manifests = if config.asset_manifests.is_empty() {
        &default[..]
    } else {
        &config.asset_manifests
    };
    if manifests.len() > 50 {
        return Err(invalid("Select at most one asset manifest per ASC locale."));
    }
    let mut selected_version = p.spec.release.version.clone();
    for path in manifests {
        let Some(manifest) = docs.document::<media::Manifest>(path, true)? else {
            continue;
        };
        check_locale(&manifest.locale)?;
        if selected_version
            .get_or_insert_with(|| manifest.version.clone())
            .as_str()
            != manifest.version.as_str()
        {
            return Err(invalid(
                "The asset version does not match the release target.",
            ));
        }
        let locale = manifest.locale.clone();
        let assets = manifest.validate(p, inventory, d)?;
        if inputs.assets.insert(locale, assets).is_some() {
            return Err(invalid("Duplicate asset locale."));
        }
    }
    if p.spec.release.version.is_none() || p.spec.release.build_number.is_none() {
        docs.blockers
            .push("Set release.version and release.build_number to the approved target.".into());
    }
    if selected_version.is_none() {
        let versions = p.root.join(VERSION_DIR);
        if versions.try_exists()? {
            operation::owned_path(&p.root, &versions, true)?;
            let mut candidates = BTreeSet::new();
            for entry in fs::read_dir(versions)? {
                d.left()?;
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    let version = entry
                        .file_name()
                        .into_string()
                        .map_err(|_| invalid("Use a version string for the metadata directory."))?;
                    if identifier(&version) {
                        candidates.insert(version);
                    }
                }
            }
            if candidates.len() == 1 {
                selected_version = candidates.pop_first();
            }
        }
    }
    if p.asc_id().is_none() || p.team().is_none() || p.app.bundle_id.is_none() {
        docs.blockers
            .push("Bind the ASC app ID, bundle ID and Apple team.".into());
    }
    if inputs.primary.is_empty() {
        docs.blockers.push("Set app.primary_locale.".into());
    } else {
        check_locale(&inputs.primary)?;
    }
    if event.is_none() {
        inventory.notices.push(if config.publish_app_privacy {
            "App Privacy is published through the owner's existing Apple web session only after the approved metadata plan; review and IAP evidence remain separate."
        } else {
            "Privacy declarations are checked locally, not published. Confirm privacy, review and applicable IAP evidence separately before submission."
        });
        inventory.iap_review_required = p.enabled(Service::RevenueCat)
            || p.app
                .asc_store_product_ids
                .as_ref()
                .is_some_and(|ids| !ids.is_empty())
            || p.spec.setup.catalog.is_some();
        let declaration = Path::new("app-store/APP_PRIVACY.json");
        if let Some(bytes) = docs.bytes(declaration, true)? {
            inventory.declaration_entries =
                Some(parse::<Privacy>(declaration, &bytes)?.validate()?);
            if config.publish_app_privacy {
                inputs.privacy = Some(bytes);
            }
        }
        if let Some(categories) =
            docs.document::<Fields>(Path::new("app-store/metadata/categories.json"), true)?
        {
            fields(&categories, &["primaryCategory"], &["secondaryCategory"])?;
            if categories.get("secondaryCategory") == categories.get("primaryCategory") {
                return Err(invalid("Choose distinct primary and secondary categories."));
            }
            inputs.categories = categories;
        }
        if let Some(document) =
            docs.document::<submission::Document>(Path::new(submission::PATH), false)?
        {
            inputs.submission = Some(document.validate(p, inventory, d)?);
        }
        if let Some(path) = &config.review_file {
            let bytes = review_bytes(&p.root, path)?;
            inputs.review = review(&bytes)?;
            inventory.review_configured = true;
            docs.hashes
                .insert(PathBuf::from("private-review"), plan::hash(&bytes));
        } else {
            docs.blockers
                .push("Set metadata.review_file to the owner-only review JSON outside Git.".into());
        }
        let info = docs.locales(INFO_DIR, d)?;
        if let Some(version) = &selected_version {
            if !identifier(version) {
                return Err(invalid("Invalid release version path."));
            }
            let version_dir = format!("{VERSION_DIR}/{version}");
            let versions = docs.locales(&version_dir, d)?;
            let locales = select_locales(&config.locales, &info, &versions)?;
            if locales.is_empty() || !locales.contains(&inputs.primary) {
                docs.blockers
                    .push("Provide both localization files for the primary locale.".into());
            }
            for locale in locales {
                d.left()?;
                let [info_path, version_path] = localization_paths(version, &locale);
                let info = docs.document::<Fields>(&info_path, true)?;
                let version = docs.document::<Fields>(&version_path, true)?;
                if let (Some(info), Some(version)) = (info, version) {
                    if let Err(error) = localization(
                        &info,
                        &version,
                        config.eula_url.as_deref().unwrap_or(STANDARD_EULA),
                    ) {
                        if !error.blocked {
                            return Err(error);
                        }
                        docs.blockers.push(format!("{locale}: {}", error.message));
                    }
                    inventory.locales.push(locale.clone());
                    inputs.locales.insert(locale, (info, version));
                }
            }
            if !inputs.assets.contains_key(&inputs.primary) {
                docs.blockers
                    .push("Provide the primary locale's approved screenshot manifest.".into());
            }
        }
        let promotions = p.root.join("app-store/promotions");
        if promotions.try_exists()? {
            operation::owned_path(&p.root, &promotions, true)?;
            for entry in fs::read_dir(promotions)? {
                d.left()?;
                if entry?.file_type()?.is_file() {
                    inventory.promotion_files += 1;
                }
            }
        }
    }
    if let Some(file) = &config.event_file {
        if let Some(draft) = docs.document::<Event>(file, true)? {
            event_valid(&draft, event, &inputs.assets)?;
            if event.is_some() {
                inventory
                    .locales
                    .extend(draft.localizations.keys().cloned());
                inputs.event = Some(draft);
            }
        }
    } else if event.is_some() {
        docs.blockers
            .push("Set metadata.event_file for the selected event draft.".into());
    }
    result.fingerprint = plan::digest(&(
        &p.app.bundle_id,
        p.asc_id(),
        p.team(),
        &inputs.primary,
        &selected_version,
        &p.spec.release.build_number,
        event,
        config,
        docs.hashes,
    ))?;
    Ok(inputs)
}
