use super::{
    Issue, Location, MAX_INPUTS, Policy, ResultFields, Severity, locale_id, plan,
    printf::{self, Kind, References, Signature},
};
use crate::operation::Deadline;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

const SCHEMA: Issue = Issue {
    code: "catalog_schema_invalid",
    remediation: "Use catalog version 1.0 with a valid sourceLanguage and a strings object.",
};
const ENTRY: Issue = Issue {
    code: "catalog_entry_invalid",
    remediation: "Check the entry structure and use valid catalog entry fields.",
};
const LOCALES: Issue = Issue {
    code: "catalog_locale_invalid",
    remediation: "Use unique valid native locale keys, including case and separator aliases.",
};
const VARIANT: Issue = Issue {
    code: "catalog_variant_invalid",
    remediation: "Use supported plural and device branches and provide the required plural other branch.",
};
const UNIT: Issue = Issue {
    code: "catalog_unit_invalid",
    remediation: "Use a stringUnit object with supported state and string value fields.",
};
const SOURCE: Issue = Issue {
    code: "catalog_source_missing",
    remediation: "Supply a nonempty source-language value or source-language key.",
};
const SYNTAX: Issue = Issue {
    code: "catalog_printf_invalid",
    remediation: "Correct the format directives and escape literal percent signs as %% where formatting is used.",
};
const TYPES: Issue = Issue {
    code: "catalog_argument_mismatch",
    remediation: "Match source argument indices and types, using positional directives when changing their order.",
};
const SUB: Issue = Issue {
    code: "catalog_substitution_invalid",
    remediation: "Match each plural reference to its declared argument index, numeric formatSpecifier and variants.",
};
const COUNT: Issue = Issue {
    code: "catalog_plural_count_unknown",
    remediation: "Show which numeric argument controls plural selection, or use a named substitution.",
};
const MISSING: Issue = Issue {
    code: "catalog_locale_missing",
    remediation: "Add a reviewed localization or declare a reviewed explicit fallback.",
};
const DEVICE_MISSING: Issue = Issue {
    code: "catalog_device_missing",
    remediation: "Translate the missing source device branch or supply it in an explicit fallback locale.",
};
const PLURAL_MISSING: Issue = Issue {
    code: "catalog_plural_missing",
    remediation: "Translate the source's plural variation, including its other branch, or supply a reviewed explicit fallback.",
};
const STALE: Issue = Issue {
    code: "catalog_entry_stale",
    remediation: "Review whether this stale extracted entry is still needed.",
};

fn object<'a>(
    value: &'a Value,
    allowed: &[&str],
    issue: Issue,
) -> Result<&'a Map<String, Value>, Issue> {
    value
        .as_object()
        .filter(|object| object.keys().all(|key| allowed.contains(&key.as_str())))
        .ok_or(issue)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Axis {
    Plural,
    Device,
}

impl Axis {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "plural" => Some(Self::Plural),
            "device" => Some(Self::Device),
            _ => None,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Plural => "plural",
            Self::Device => "device",
        }
    }
    fn branch(self, value: &str) -> Option<&'static str> {
        let names: &[_] = match self {
            Self::Plural => &["zero", "one", "two", "few", "many", "other"],
            Self::Device => &[
                "iphone",
                "ipad",
                "ipod",
                "mac",
                "applewatch",
                "appletv",
                "applevision",
                "other",
            ],
        };
        names.iter().copied().find(|name| *name == value)
    }
}

#[derive(Clone, Copy)]
enum Review {
    Reviewed,
    Empty,
    New,
    Pending,
    Machine,
}

impl Review {
    fn issue(self) -> Option<Issue> {
        let (code, remediation) = match self {
            Self::Reviewed => return None,
            Self::Empty => (
                "catalog_value_empty",
                "Supply a nonempty reviewed translation.",
            ),
            Self::New => (
                "catalog_value_new",
                "Review and approve the new translation.",
            ),
            Self::Pending => (
                "catalog_value_needs_review",
                "Review and approve this translation.",
            ),
            Self::Machine => (
                "catalog_value_machine",
                "Have a person review the machine translation and approve the resulting value.",
            ),
        };
        Some(Issue { code, remediation })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step<'a> {
    Argument(&'a str, u16),
    Branch(Axis, &'static str),
}

struct Leaf<'a> {
    path: Vec<Step<'a>>,
    review: Review,
    args: Option<Signature>,
    numeric_values: BTreeSet<u16>,
    bare_percent: bool,
}

impl Leaf<'_> {
    fn substitution(&self) -> Option<u16> {
        match self.path.first() {
            Some(Step::Argument(_, n)) => Some(*n),
            _ => None,
        }
    }
    fn plural(&self) -> bool {
        self.path
            .iter()
            .any(|step| matches!(step, Step::Branch(Axis::Plural, _)))
    }
}

#[derive(Default)]
struct Shape<'a> {
    leaves: Vec<Leaf<'a>>,
    reference_types: BTreeMap<u16, Kind>,
    referenced: BTreeSet<&'a str>,
}

fn format_error(error: printf::Error) -> Issue {
    match error {
        printf::Error::Syntax => SYNTAX,
        printf::Error::Types => TYPES,
        printf::Error::Reference => SUB,
    }
}

impl<'a> Shape<'a> {
    fn key(key: &str) -> Result<Self, Issue> {
        let mut shape = Self::default();
        if key.trim().is_empty() {
            return Err(SOURCE);
        }
        let parsed = printf::parse(key, &References::new(), None).map_err(format_error)?;
        shape.leaves.push(Leaf {
            path: Vec::new(),
            review: Review::Reviewed,
            args: Some(parsed.arguments),
            numeric_values: parsed.numeric_values,
            bare_percent: parsed.bare_percent,
        });
        Ok(shape)
    }

    fn parse(value: &'a Value) -> Result<Self, Issue> {
        let root = object(
            value,
            &["stringUnit", "variations", "substitutions"],
            VARIANT,
        )?;
        let mut shape = Self::default();
        let mut path = Vec::new();
        let mut refs = References::new();
        let substitutes = root
            .get("substitutions")
            .map(|value| value.as_object().ok_or(SUB))
            .transpose()?;
        for (name, value) in substitutes.into_iter().flatten() {
            let fields = object(value, &["argNum", "formatSpecifier", "variations"], SUB)?;
            let number = fields.get("argNum").and_then(Value::as_u64).ok_or(SUB)?;
            let specifier = fields
                .get("formatSpecifier")
                .and_then(Value::as_str)
                .ok_or(SUB)?;
            let (index, kind) = printf::descriptor(number, specifier).map_err(format_error)?;
            if !printf::name(name)
                || shape
                    .reference_types
                    .insert(index, kind)
                    .is_some_and(|existing| existing != kind)
            {
                return Err(SUB);
            }
            refs.insert(name, (index, kind));
        }
        shape.node(root, &refs, None, &mut path)?;
        if shape.referenced.len() != refs.len() {
            return Err(SUB);
        }
        for (name, value) in substitutes.into_iter().flatten() {
            let (index, kind) = refs[name.as_str()];
            let variations = value
                .get("variations")
                .and_then(Value::as_object)
                .filter(|object| object.len() == 1 && object.contains_key("plural"))
                .ok_or(SUB)?;
            path.push(Step::Argument(name, index));
            shape.variations(variations, &refs, Some((index, kind)), &mut path)?;
            path.pop();
        }
        Ok(shape)
    }

    fn node(
        &mut self,
        node: &Map<String, Value>,
        refs: &References<'a>,
        substitution: Option<(u16, Kind)>,
        path: &mut Vec<Step<'a>>,
    ) -> Result<(), Issue> {
        match (node.get("stringUnit"), node.get("variations")) {
            (Some(unit), None) => {
                let unit = object(
                    unit,
                    &["state", "value", "isMachineTranslated", "machineTranslated"],
                    UNIT,
                )?;
                let machine = ["isMachineTranslated", "machineTranslated"]
                    .into_iter()
                    .try_fold(false, |machine, key| {
                        Ok::<_, Issue>(
                            machine
                                | unit
                                    .get(key)
                                    .map_or(Ok(false), |value| value.as_bool().ok_or(UNIT))?,
                        )
                    })?;
                let review = match unit.get("state") {
                    None => Review::Pending,
                    Some(state) => match state.as_str() {
                        Some("translated") => Review::Reviewed,
                        Some("new" | "untranslated") => Review::New,
                        Some("needs_review" | "stale") => Review::Pending,
                        Some("machine_translated" | "machineTranslated") => Review::Machine,
                        _ => return Err(UNIT),
                    },
                };
                let value = unit
                    .get("value")
                    .map_or(Ok(""), |value| value.as_str().ok_or(UNIT))?;
                let (review, args, numeric_values, bare_percent) = if value.trim().is_empty() {
                    (Review::Empty, None, BTreeSet::new(), false)
                } else {
                    let used = printf::parse(value, refs, substitution).map_err(format_error)?;
                    self.referenced.extend(used.references);
                    (
                        if machine { Review::Machine } else { review },
                        Some(used.arguments),
                        used.numeric_values,
                        used.bare_percent,
                    )
                };
                self.leaves.push(Leaf {
                    path: path.clone(),
                    review,
                    args,
                    numeric_values,
                    bare_percent,
                });
                Ok(())
            }
            (None, Some(variations)) => self.variations(
                variations.as_object().ok_or(VARIANT)?,
                refs,
                substitution,
                path,
            ),
            (None, None) if node.is_empty() => {
                self.leaves.push(Leaf {
                    path: path.clone(),
                    review: Review::Empty,
                    args: None,
                    numeric_values: BTreeSet::new(),
                    bare_percent: false,
                });
                Ok(())
            }
            _ => Err(VARIANT),
        }
    }

    fn variations(
        &mut self,
        axes: &Map<String, Value>,
        refs: &References<'a>,
        substitution: Option<(u16, Kind)>,
        path: &mut Vec<Step<'a>>,
    ) -> Result<(), Issue> {
        if axes.is_empty() || path.len() >= 16 {
            return Err(VARIANT);
        }
        for (axis, branches) in axes {
            let axis = Axis::parse(axis).ok_or(VARIANT)?;
            if path
                .iter()
                .any(|step| matches!(step, Step::Branch(previous, _) if *previous == axis))
            {
                return Err(VARIANT);
            }
            let branches = branches
                .as_object()
                .filter(|object| {
                    !object.is_empty() && (axis != Axis::Plural || object.contains_key("other"))
                })
                .ok_or(VARIANT)?;
            for (branch, value) in branches {
                path.push(Step::Branch(axis, axis.branch(branch).ok_or(VARIANT)?));
                self.node(
                    object(value, &["stringUnit", "variations"], VARIANT)?,
                    refs,
                    substitution,
                    path,
                )?;
                path.pop();
            }
        }
        Ok(())
    }
}

struct Expected {
    formats: Signature,
    numeric_values: BTreeSet<u16>,
    count: Option<u16>,
}

impl Expected {
    fn derive(source: &Shape<'_>, key: &str) -> Result<Self, Issue> {
        let mut formats = Signature::new();
        let mut numeric_values = BTreeSet::new();
        let mut plural = false;
        let mut key_counts = BTreeSet::new();
        for leaf in source
            .leaves
            .iter()
            .filter(|leaf| leaf.substitution().is_none())
        {
            let args = leaf.args.as_ref().ok_or(SOURCE)?;
            printf::merge(&mut formats, args).map_err(format_error)?;
            numeric_values.extend(&leaf.numeric_values);
            plural |= leaf.plural();
        }
        if plural
            && let Ok(key) = printf::parse(key, &References::new(), None)
            && !key.numeric_values.is_empty()
        {
            key_counts = key.numeric_values;
            printf::merge(&mut formats, &key.arguments).map_err(format_error)?;
            numeric_values.extend(&key_counts);
        }
        let mut expected = Self {
            formats,
            numeric_values,
            count: None,
        };
        if plural {
            let mut counts = expected.numeric_values.iter().copied().filter(|index| {
                !source.reference_types.contains_key(index)
                    && source
                        .leaves
                        .iter()
                        .filter(|leaf| leaf.substitution().is_none())
                        .all(|leaf| expected.matches_main(leaf, Some(*index)))
            });
            let first = counts.next().ok_or(COUNT)?;
            expected.count = if counts.next().is_none() {
                Some(first)
            } else {
                let mut indicated = key_counts.into_iter();
                let index = indicated
                    .next()
                    .filter(|index| {
                        indicated.next().is_none()
                            && !source.reference_types.contains_key(index)
                            && source
                                .leaves
                                .iter()
                                .filter(|leaf| leaf.substitution().is_none())
                                .all(|leaf| expected.matches_main(leaf, Some(*index)))
                    })
                    .ok_or(COUNT)?;
                Some(index)
            };
        }
        for leaf in &source.leaves {
            if leaf.args.is_none() {
                return Err(SOURCE);
            }
            if let Some(issue) = expected.issue(source, leaf) {
                return Err(issue);
            }
        }
        Ok(expected)
    }

    fn matches_main(&self, leaf: &Leaf<'_>, count: Option<u16>) -> bool {
        let Some(actual) = &leaf.args else {
            return false;
        };
        if actual == &self.formats {
            return true;
        }
        if let Some(count) = count.filter(|_| leaf.plural()) {
            return !actual.contains_key(&count)
                && actual.len() + 1 == self.formats.len()
                && actual
                    .iter()
                    .all(|(index, kind)| self.formats.get(index) == Some(kind));
        }
        false
    }

    fn issue(&self, shape: &Shape<'_>, leaf: &Leaf<'_>) -> Option<Issue> {
        if leaf.bare_percent && !self.formats.is_empty() {
            Some(SYNTAX)
        } else {
            (!self.matches(shape, leaf)).then_some(TYPES)
        }
    }

    fn matches(&self, shape: &Shape<'_>, leaf: &Leaf<'_>) -> bool {
        let Some(actual) = &leaf.args else {
            return false;
        };
        if let Some(index) = leaf.substitution() {
            self.formats.get(&index) == shape.reference_types.get(&index)
                && actual
                    .iter()
                    .all(|(index, kind)| self.formats.get(index) == Some(kind))
        } else if leaf.plural() && self.count.is_none() {
            // A locale can introduce simple plural variants around a single
            // numeric argument even when the source uses a single string unit.
            let mut integers = self
                .numeric_values
                .iter()
                .copied()
                .filter(|i| !shape.reference_types.contains_key(i));
            let count = integers.next().filter(|_| integers.next().is_none());
            count.is_some_and(|index| self.matches_main(leaf, Some(index)))
        } else {
            self.matches_main(leaf, self.count)
        }
    }
}

struct CatalogEntry<'a> {
    base: Location<'a>,
    key: &'a str,
    hash: std::cell::OnceCell<String>,
}

impl CatalogEntry<'_> {
    fn report(
        &self,
        result: &mut ResultFields,
        locale: Option<&str>,
        steps: &[Step<'_>],
        severity: Severity,
        issue: Issue,
    ) {
        use std::fmt::Write;
        let key_hash = self.hash.get_or_init(|| plan::hash(self.key.as_bytes()));
        let mut place = String::from("entry");
        for step in steps {
            match step {
                Step::Argument(_, index) => {
                    let _ = write!(place, "/substitutions/{index}");
                }
                Step::Branch(axis, branch) => {
                    let _ = write!(place, "/{}/{branch}", axis.name());
                }
            }
        }
        result.finding(
            Location {
                place: &place,
                locale,
                key_sha256: Some(key_hash),
                ..self.base
            },
            severity,
            issue,
        );
    }

    fn inspect<'a>(
        &self,
        value: &'a Value,
        source: &str,
        aliases: &mut BTreeMap<String, &'a str>,
        policy: &Policy<'_>,
        result: &mut ResultFields,
    ) {
        let data = match object(
            value,
            &[
                "comment",
                "extractionState",
                "shouldTranslate",
                "localizations",
            ],
            ENTRY,
        ) {
            Ok(data)
                if data.get("comment").is_none_or(Value::is_string)
                    && data.get("extractionState").is_none_or(Value::is_string)
                    && data.get("shouldTranslate").is_none_or(Value::is_boolean) =>
            {
                data
            }
            _ => {
                self.report(result, None, &[], Severity::Error, ENTRY);
                return;
            }
        };
        if data.get("shouldTranslate").and_then(Value::as_bool) == Some(false) {
            return;
        }
        if data.get("extractionState").and_then(Value::as_str) == Some("stale") {
            self.report(result, None, &[], Severity::Info, STALE);
            return;
        }
        let localizations = match data.get("localizations") {
            Some(Value::Object(map)) => Some(map),
            None => None,
            _ => {
                self.report(result, None, &[], Severity::Error, LOCALES);
                return;
            }
        };
        let mut invalid = false;
        for locale in localizations.into_iter().flat_map(Map::keys) {
            let Some(normalized) = locale_id(locale) else {
                invalid = true;
                continue;
            };
            if let Some(&previous) = aliases.get(&normalized) {
                if previous != locale.as_str() {
                    invalid = true;
                }
            } else if aliases.len() <= MAX_INPUTS {
                // The caller retains the catalog for all entry inspections.
                aliases.insert(normalized, locale);
            } else {
                invalid = true;
            }
        }
        if invalid {
            self.report(result, None, &[], Severity::Error, LOCALES);
            return;
        }
        let count = policy.locales.len() + usize::from(!policy.locales.contains(source));
        result.coverage.native_catalogs.checks_expected += count;
        let source_shape = localizations
            .and_then(|map| map.get(source))
            .map_or_else(|| Shape::key(self.key), Shape::parse);
        let source_shape = match source_shape {
            Ok(shape) => shape,
            Err(issue) => {
                self.report(result, Some(source), &[], Severity::Error, issue);
                return;
            }
        };
        let expected = match Expected::derive(&source_shape, self.key) {
            Ok(expected) => expected,
            Err(issue) => {
                self.report(result, Some(source), &[], Severity::Error, issue);
                return;
            }
        };
        result.coverage.native_catalogs.checks_passed += 1;
        let shapes: BTreeMap<_, _> = localizations
            .into_iter()
            .flatten()
            .filter(|(locale, _)| {
                locale.as_str() != source && policy.locales.contains(locale.as_str())
            })
            .map(|(locale, value)| (locale.as_str(), Shape::parse(value)))
            .collect();
        // Plural categories can differ across languages. Preserve the device
        // selection and the presence of a plural axis, not source-specific categories.
        let required_branches: Vec<_> = source_shape
            .leaves
            .iter()
            .filter(|leaf| {
                !leaf.path.is_empty()
                    && leaf.substitution().is_none()
                    && !leaf.path.iter().any(|step| {
                        matches!(step, Step::Branch(Axis::Plural, category) if *category != "other")
                    })
            })
            .map(|leaf| leaf.path.as_slice())
            .collect();
        let lookup = |locale: &str| {
            if locale == source {
                Some(Ok(&source_shape))
            } else {
                shapes.get(locale).map(Result::as_ref)
            }
        };
        let fallback_has = |origin: &str, matches: &dyn Fn(&Shape<'_>) -> bool| {
            let mut next = policy.fallbacks.get(origin);
            while let Some(&fallback) = next {
                if let Some(Ok(candidate)) = lookup(fallback)
                    && matches(candidate)
                {
                    return true;
                }
                next = policy.fallbacks.get(fallback);
            }
            false
        };
        for &locale in &policy.locales {
            if locale == source {
                continue;
            }
            let mut origin = locale;
            let shape = loop {
                if let Some(shape) = lookup(origin) {
                    break Some(shape);
                }
                if let Some(&next) = policy.fallbacks.get(origin) {
                    origin = next;
                } else {
                    break None;
                }
            };
            let shape = match shape {
                Some(Ok(shape)) => shape,
                Some(Err(issue)) => {
                    self.report(result, Some(locale), &[], Severity::Error, *issue);
                    continue;
                }
                None => {
                    self.report(result, Some(locale), &[], Severity::Error, MISSING);
                    continue;
                }
            };
            let mut valid = true;
            let mut used_fallback = origin != locale;
            for required in &required_branches {
                let contains = |leaf: &Leaf<'_>| {
                    leaf.substitution().is_none()
                        && required.iter().all(|step| leaf.path.contains(step))
                };
                if shape.leaves.iter().any(contains) {
                    continue;
                }
                if fallback_has(origin, &|candidate| {
                    candidate.leaves.iter().any(contains)
                        && candidate
                            .leaves
                            .iter()
                            .filter(|leaf| {
                                leaf.substitution().is_none()
                                    && required.iter().all(|step| match step {
                                        Step::Branch(Axis::Plural, _) => leaf.plural(),
                                        _ => leaf.path.contains(step),
                                    })
                            })
                            .all(|leaf| {
                                leaf.review.issue().is_none()
                                    && expected.issue(candidate, leaf).is_none()
                            })
                }) {
                    used_fallback = true;
                } else {
                    let missing_device = required.iter().any(|step| {
                        matches!(step, Step::Branch(Axis::Device, _))
                            && !shape.leaves.iter().any(|leaf| leaf.path.contains(step))
                    });
                    let issue = if missing_device {
                        DEVICE_MISSING
                    } else {
                        PLURAL_MISSING
                    };
                    self.report(result, Some(locale), required, Severity::Error, issue);
                    valid = false;
                }
            }
            for leaf in &shape.leaves {
                let issue = if let Some(issue) = leaf.review.issue() {
                    if fallback_has(origin, &|candidate| {
                        matches_reviewed(candidate, &leaf.path, &expected, &required_branches)
                    }) {
                        used_fallback = true;
                        None
                    } else {
                        Some(issue)
                    }
                } else {
                    expected.issue(shape, leaf)
                };
                if let Some(issue) = issue {
                    self.report(result, Some(locale), &leaf.path, Severity::Error, issue);
                    valid = false;
                }
            }
            if valid {
                result.coverage.native_catalogs.checks_passed += 1;
                result.coverage.native_catalogs.fallbacks_used += usize::from(used_fallback);
            }
        }
    }
}

// Follow the same branch first, then the explicit fallback locale's generic
// branch when the requested category is not present there. An unreviewed
// exact branch cannot be hidden by a reviewed sibling.
fn matches_reviewed(
    shape: &Shape<'_>,
    query: &[Step<'_>],
    expected: &Expected,
    required_branches: &[&[Step<'_>]],
) -> bool {
    let mut leaves: Vec<_> = shape
        .leaves
        .iter()
        .filter(|leaf| {
            query.is_empty()
                || match query[0] {
                    Step::Argument(..) => leaf.path.first() == query.first(),
                    Step::Branch(_, _) => leaf.substitution().is_none(),
                }
        })
        .collect();
    for (index, step) in query.iter().enumerate() {
        if leaves.iter().any(|leaf| leaf.path.get(index) == Some(step)) {
            leaves.retain(|leaf| leaf.path.get(index) == Some(step));
        } else if let Step::Branch(axis, _) = step {
            if *axis == Axis::Device
                && required_branches
                    .iter()
                    .any(|required| required.contains(step))
            {
                return false;
            }
            if leaves
                .iter()
                .any(|leaf| leaf.path.get(index) == Some(&Step::Branch(*axis, "other")))
            {
                leaves.retain(|leaf| leaf.path.get(index) == Some(&Step::Branch(*axis, "other")));
            } else if *axis == Axis::Plural
                && required_branches.iter().any(|required| {
                    required.contains(&Step::Branch(Axis::Plural, "other"))
                        && required.iter().all(|step| {
                            !matches!(step, Step::Branch(Axis::Device, _)) || query.contains(step)
                        })
                })
            {
                return false;
            } else if leaves.iter().any(|leaf| leaf.path.len() == index) {
                leaves.retain(|leaf| leaf.path.len() == index);
                break;
            } else {
                return false;
            }
        } else {
            return false;
        }
    }
    !leaves.is_empty()
        && leaves
            .into_iter()
            .all(|leaf| leaf.review.issue().is_none() && expected.issue(shape, leaf).is_none())
}

pub(super) fn audit(
    value: &Value,
    policy: &Policy<'_>,
    deadline: Deadline,
    place: Location<'_>,
    result: &mut ResultFields,
) {
    let header = || {
        let data = object(value, &["version", "sourceLanguage", "strings"], SCHEMA).ok()?;
        let source = data.get("sourceLanguage").and_then(Value::as_str)?;
        let normalized = locale_id(source)?;
        if data.get("version").and_then(Value::as_str) != Some("1.0") {
            return None;
        }
        Some((
            source,
            normalized,
            data.get("strings").and_then(Value::as_object)?,
        ))
    };
    let Some((source, normalized, strings)) = header() else {
        result.finding(place, Severity::Error, SCHEMA);
        return;
    };
    let mut aliases = BTreeMap::from([(normalized, source)]);
    for (key, contents) in strings {
        if deadline.left().is_err() {
            result.unavailable(
                place,
                Issue {
                    code: "catalog_timeout",
                    remediation: "Allow enough time to check all declared catalog entries.",
                },
            );
            break;
        }
        CatalogEntry {
            base: place,
            key,
            hash: std::cell::OnceCell::new(),
        }
        .inspect(contents, source, &mut aliases, policy, result);
    }
}
