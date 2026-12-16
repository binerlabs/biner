use super::{Change, Reader, Scan, evidence, id, localization, relation, single};
use crate::{
    metadata::{
        input::{Event, Fields},
        media::{Assets, Image, Screenshots},
    },
    operation::{Failed, Outcome},
    release_asc::Transport,
};
use serde_json::Value;
use std::collections::BTreeMap;

pub(super) fn conflict() -> Failed {
    Failed::blocked(
        "metadata_asset_conflict",
        "Resolve mismatched ASC media IDs, order, checksums or occupied slots. Existing assets are never deleted or replaced.",
    )
}

fn processing() -> Failed {
    Failed::blocked(
        "metadata_processing",
        "ASC has not finished processing this asset. Recheck with metadata --plan --auth; do not upload again.",
    )
}

fn matches_dimensions(attrs: &Value, image: &Image) -> bool {
    attrs["imageAsset"]["width"] == image.width && attrs["imageAsset"]["height"] == image.height
}

pub(super) fn delivered(attrs: &Value, image: &Image) -> Outcome {
    match attrs["assetDeliveryState"]["state"].as_str() {
        Some("COMPLETE")
            if matches_dimensions(attrs, image) && attrs["fileSize"] == image.bytes =>
        {
            Ok(())
        }
        Some("AWAITING_UPLOAD" | "UPLOAD_COMPLETE" | "PROCESSING") => Err(processing()),
        _ => Err(conflict()),
    }
}

fn check_id(expected: Option<&str>, observed: Option<&str>) -> Outcome {
    if expected.is_some() && expected != observed {
        return Err(conflict());
    }
    Ok(())
}

// ASC 7.16.0 internal/cli/cmdtest/asset_library_localization_upload_test.go:
// validate feature capacity and the DEFAULT_PROFILE -> spec mapping, not just a
// dimension shared with another placement or another parent type.
fn spec_id<'a>(refs: &'a [Value], image: &Image) -> Outcome<&'a str> {
    let unsupported = || {
        Failed::blocked(
            "unsupported_capability",
            format!(
                "ASC must expose a compatible APP_STORE_VERSIONS/DEFAULT_PROFILE image spec for {}.",
                image.kind
            ),
        )
    };
    let [reference] = refs else {
        return Err(unsupported());
    };
    let attrs = &reference["attributes"];
    let array = |v: &'a Value| v.as_array().map(Vec::as_slice).unwrap_or_default();
    let feature = single(
        array(&attrs["features"])
            .iter()
            .filter(|v| v["featureId"] == "APP_STORE_VERSIONS"),
    )?
    .ok_or_else(unsupported)?;
    let policy = single(
        array(&feature["placementPolicies"])
            .iter()
            .filter(|v| v["placementType"] == image.kind),
    )?
    .ok_or_else(unsupported)?;
    if !array(&policy["groupLimits"]).iter().any(|v| {
        v["maxCount"].as_u64().is_some_and(|n| n > 0)
            && array(&v["groupIds"]).iter().any(|i| i == "DEFAULT_PROFILE")
    }) {
        return Err(unsupported());
    }
    let placement = single(
        array(&attrs["placementTypes"])
            .iter()
            .filter(|v| v["placementTypeId"] == image.kind),
    )?
    .ok_or_else(unsupported)?;
    let mapping = single(
        array(&placement["specMappings"])
            .iter()
            .filter(|v| v["placementGroupId"] == "DEFAULT_PROFILE"),
    )?
    .ok_or_else(unsupported)?;
    let ext = format!(".{}", image.extension());
    let spec = single(array(&attrs["imageSpecs"]).iter().filter(|spec| {
        let dims = &spec["dimensions"];
        array(&mapping["specs"]).contains(&spec["specId"])
            && dims["minWidth"]
                .as_u64()
                .is_some_and(|n| n <= u64::from(image.width))
            && dims["minHeight"]
                .as_u64()
                .is_some_and(|n| n <= u64::from(image.height))
            && dims["maxWidth"]
                .as_u64()
                .is_some_and(|n| n >= u64::from(image.width))
            && dims["maxHeight"]
                .as_u64()
                .is_some_and(|n| n >= u64::from(image.height))
            && spec["maxFileSize"]
                .as_u64()
                .is_some_and(|n| n >= image.bytes)
            && array(&spec["fileExtensions"])
                .iter()
                .any(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case(&ext)))
    }))?
    .ok_or_else(unsupported)?;
    spec["specId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(unsupported)
}

impl<T: Transport> Reader<'_, T> {
    pub(super) fn screenshots(
        &mut self,
        scan: &mut Scan,
        locale: &str,
        parent: &str,
        groups: &BTreeMap<String, Screenshots>,
    ) -> Outcome {
        let sets = self.list(
            &[
                "localizations",
                "screenshot-sets",
                "list",
                "--localization-id",
                parent,
                "--paginate",
            ],
            "appScreenshotSets",
        )?;
        if sets
            .iter()
            .any(|r| !r["attributes"]["screenshotDisplayType"].is_string())
        {
            return Err(evidence());
        }
        for (display, group) in groups {
            let selector = format!("screenshots:{locale}:{display}");
            let set_id = single(
                sets.iter()
                    .filter(|s| s["attributes"]["screenshotDisplayType"] == *display),
            )?
            .map(|s| id(s, "appScreenshotSets"))
            .transpose()?;
            check_id(group.id.as_deref(), set_id.as_deref())?;
            let mut verified = Vec::new();
            let mut checksums = Vec::new();
            if let Some(set) = &set_id {
                verified.push(set.clone());
                let shots = self.list(
                    &["screenshots", "list", "--set-id", set, "--paginate"],
                    "appScreenshots",
                )?;
                for (index, row) in shots.iter().enumerate() {
                    let image = group.images.get(index).ok_or_else(conflict)?;
                    let shot = id(row, "appScreenshots")?;
                    check_id(image.id.as_deref(), Some(&shot))?;
                    let attrs = &row["attributes"];
                    delivered(attrs, image)?;
                    if !attrs["sourceFileChecksum"]
                        .as_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case(&image.md5))
                    {
                        return Err(conflict());
                    }
                    checksums.push(&image.sha256);
                    verified.push(shot);
                }
            }
            let missing = &group.images[checksums.len()..];
            if missing.iter().any(|i| i.id.is_some()) {
                return Err(conflict());
            }
            if missing.is_empty() {
                scan.verified.insert(selector, verified);
                continue;
            }
            let mut change = Change::new(
                "append",
                selector,
                parent,
                set_id.as_deref(),
                &(verified, checksums),
                &group.images,
                &[
                    "screenshots",
                    "upload",
                    "--version-localization",
                    parent,
                    "--device-type",
                    &group.device,
                    "--skip-existing",
                    "--concurrency",
                    "1",
                    "--path",
                ],
            )?;
            change.files.extend_from_slice(missing);
            change
                .fields
                .extend(missing.iter().map(|i| i.sha256.clone()));
            scan.changes.push(change);
        }
        Ok(())
    }

    pub(super) fn placements(
        &mut self,
        scan: &mut Scan,
        app: &str,
        locale: &str,
        parent: &str,
        images: &BTreeMap<String, Image>,
    ) -> Outcome {
        let specs = self.list(&["asset-library", "specs"], "appAssetLibraryRefData")?;
        let library = self.list(
            &[
                "asset-library",
                "images",
                "list",
                "--app",
                app,
                "--category",
                "CREATIVE_ASSETS",
                "--paginate",
            ],
            "appAssetLibraryImages",
        )?;
        let placed = self.list(
            &[
                "asset-library",
                "placements",
                "list",
                "--version-localization-id",
                parent,
                "--include",
                "image",
                "--paginate",
            ],
            "appAssetLibraryPlacements",
        )?;
        if placed
            .iter()
            .any(|p| !p["attributes"]["placementType"].is_string())
        {
            return Err(evidence());
        }
        for (kind, image) in images {
            let spec = spec_id(&specs, image)?;
            let reference = format!("biner-{}", image.sha256);
            let slot = single(
                placed
                    .iter()
                    .filter(|p| p["attributes"]["placementType"] == *kind),
            )?;
            let found = single(library.iter().filter(|r| {
                r["attributes"]["referenceName"] == reference
                    || image.id.as_ref().is_some_and(|id| r["id"] == *id)
            }))?;
            let selector = format!("library:{locale}:{kind}");
            let Some(asset) = found else {
                if slot.is_some() || image.id.is_some() || image.placement_id.is_some() {
                    return Err(conflict());
                }
                let mut upload = Change::new(
                    "upload",
                    selector,
                    app,
                    None,
                    &(),
                    &(parent, spec, image),
                    &[
                        "asset-library",
                        "images",
                        "upload",
                        "--app",
                        app,
                        "--reference-name",
                        &reference,
                        "--file",
                    ],
                )?;
                upload.files.push(image.clone());
                scan.changes.push(upload);
                continue;
            };
            let asset_id = id(asset, "appAssetLibraryImages")?;
            check_id(image.id.as_deref(), Some(&asset_id))?;
            let attrs = &asset["attributes"];
            match attrs["state"].as_str() {
                Some("APPROVED" | "PREPARE_FOR_SUBMISSION") => (),
                Some("AWAITING_UPLOAD" | "UPLOAD_COMPLETE" | "PROCESSING") => {
                    return Err(processing());
                }
                _ => return Err(conflict()),
            }
            if !matches_dimensions(attrs, image)
                || attrs["specId"] != spec
                || attrs.get("fileSize").is_some_and(|n| *n != image.bytes)
            {
                return Err(conflict());
            }
            scan.verified.insert(selector, vec![asset_id.clone()]);
            let selector = format!("placement:{locale}:{kind}");
            if let Some(slot) = slot {
                let placement = id(slot, "appAssetLibraryPlacements")?;
                check_id(image.placement_id.as_deref(), Some(&placement))?;
                if relation(slot, "image", "appAssetLibraryImages")?.as_deref() != Some(&asset_id)
                    || slot["attributes"]["placementGroup"] != "DEFAULT_PROFILE"
                    || !matches!(
                        slot["attributes"]["state"].as_str(),
                        Some("ACTIVE" | "PARENT_PREPARE_FOR_SUBMISSION")
                    )
                {
                    return Err(conflict());
                }
                scan.verified.insert(selector, vec![placement, asset_id]);
            } else {
                if image.placement_id.is_some() {
                    return Err(conflict());
                }
                scan.changes.push(Change::new(
                    "place",
                    selector,
                    parent,
                    None,
                    &(),
                    &(&asset_id, spec, image),
                    &[
                        "asset-library",
                        "placements",
                        "create",
                        "--version-localization-id",
                        parent,
                        "--image-id",
                        &asset_id,
                        "--placement-type",
                        kind,
                    ],
                )?);
            }
        }
        Ok(())
    }

    pub(super) fn event(
        &mut self,
        scan: &mut Scan,
        app: &str,
        event: &Event,
        assets: &BTreeMap<String, Assets>,
    ) -> Outcome {
        let events = self.list(
            &["app-events", "list", "--app", app, "--paginate"],
            "appEvents",
        )?;
        if events
            .iter()
            .any(|r| !r["attributes"]["referenceName"].is_string())
        {
            return Err(evidence());
        }
        let existing = single(
            events
                .iter()
                .filter(|r| r["attributes"]["referenceName"] == event.reference_name),
        )?;
        let desired = Fields::from([
            (
                "referenceName".into(),
                Value::from(event.reference_name.as_str()),
            ),
            ("badge".into(), Value::from(event.badge.as_str())),
            ("deepLink".into(), Value::from(event.deep_link.as_str())),
            (
                "primaryLocale".into(),
                Value::from(event.primary_locale.as_str()),
            ),
        ]);
        let selector = format!("event:{}", event.key);
        for locale in event.localizations.keys() {
            let art = assets
                .get(locale)
                .and_then(|a| a.event.as_ref())
                .ok_or_else(evidence)?;
            check_id(art.id.as_deref(), existing.and_then(|r| r["id"].as_str()))?;
            if existing.is_none()
                && (art.localization_id.is_some() || art.images.values().any(|i| i.id.is_some()))
            {
                return Err(conflict());
            }
        }
        let Some(row) = existing else {
            if events
                .iter()
                .any(|v| v["attributes"]["deepLink"] == event.deep_link)
            {
                return Err(conflict());
            }
            return scan.diff(
                selector,
                app,
                None,
                &desired,
                &["app-events", "create", "--app", app],
            );
        };
        let event_id = id(row, "appEvents")?;
        let attrs = &row["attributes"];
        if attrs["eventState"] != "DRAFT"
            || attrs["deepLink"] != event.deep_link
            || attrs
                .get("territorySchedules")
                .is_some_and(|v| !v.is_null() && v.as_array().is_none_or(|s| !s.is_empty()))
        {
            return Err(Failed::blocked(
                "event_not_editable",
                "Select the exact matching, unscheduled ASC draft and deep link.",
            ));
        }
        scan.diff(
            selector,
            app,
            Some((&event_id, attrs)),
            &desired,
            &["app-events", "update", "--event-id", &event_id],
        )?;
        let localized = self.list(
            &[
                "app-events",
                "localizations",
                "list",
                "--event-id",
                &event_id,
                "--include",
                "appEvent",
                "--paginate",
            ],
            "appEventLocalizations",
        )?;
        for loc in &localized {
            if relation(loc, "appEvent", "appEvents")?.as_deref() != Some(&event_id) {
                return Err(evidence());
            }
        }
        for (locale, copy) in &event.localizations {
            let selector = format!("event-copy:{}:{locale}", event.key);
            let art = assets[locale].event.as_ref().ok_or_else(evidence)?;
            let Some((local_id, attrs)) =
                localization(&localized, locale, "appEventLocalizations")?
            else {
                if art.localization_id.is_some() || art.images.values().any(|i| i.id.is_some()) {
                    return Err(conflict());
                }
                scan.diff(
                    selector,
                    &event_id,
                    None,
                    copy,
                    &[
                        "app-events",
                        "localizations",
                        "create",
                        "--event-id",
                        &event_id,
                        "--locale",
                        locale,
                    ],
                )?;
                continue;
            };
            check_id(art.localization_id.as_deref(), Some(&local_id))?;
            scan.diff(
                selector,
                &event_id,
                Some((&local_id, attrs)),
                copy,
                &[
                    "app-events",
                    "localizations",
                    "update",
                    "--localization-id",
                    &local_id,
                ],
            )?;
            let shots = self.list(
                &[
                    "app-events",
                    "screenshots",
                    "list",
                    "--localization-id",
                    &local_id,
                    "--paginate",
                ],
                "appEventScreenshots",
            )?;
            if shots
                .iter()
                .any(|r| !r["attributes"]["appEventAssetType"].is_string())
            {
                return Err(evidence());
            }
            for (kind, image) in &art.images {
                let asset_type = kind.strip_suffix("_ASSET").ok_or_else(evidence)?;
                let selector = format!("event-image:{}:{locale}:{kind}", event.key);
                if let Some(row) = single(
                    shots
                        .iter()
                        .filter(|r| r["attributes"]["appEventAssetType"] == asset_type),
                )? {
                    let asset_id = id(row, "appEventScreenshots")?;
                    check_id(image.id.as_deref(), Some(&asset_id))?;
                    let attrs = &row["attributes"];
                    delivered(attrs, image)?;
                    if image.id.is_none()
                        && attrs["fileName"] != format!("01-{}.{}", image.sha256, image.extension())
                    {
                        return Err(conflict());
                    }
                    scan.verified.insert(selector, vec![asset_id]);
                } else {
                    if image.id.is_some() {
                        return Err(conflict());
                    }
                    let mut upload = Change::new(
                        "upload",
                        selector,
                        &local_id,
                        None,
                        &(),
                        image,
                        &[
                            "app-events",
                            "screenshots",
                            "create",
                            "--localization-id",
                            &local_id,
                            "--asset-type",
                            asset_type,
                            "--path",
                        ],
                    )?;
                    upload.files.push(image.clone());
                    scan.changes.push(upload);
                }
            }
        }
        Ok(())
    }
}
