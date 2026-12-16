//! Step 12 submission fields: copyright, content rights, age rating, price,
//! availability and in-app purchase App Review evidence (ASC CLI 7.16.0).
use super::{Change, Reader, Scan, art, evidence, http_status, id, relation};
use crate::{
    metadata::{
        invalid,
        submission::{Availability, IapReview, Price, Submission, cents},
    },
    operation::{Failed, Outcome},
    release_asc::{self, Response, Transport},
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, ffi::OsStr};

// `asc pricing availability view` output for an app without an availability record.
const NO_AVAILABILITY: &[u8] = b"has no availability configured yet";

/// The verified parents of the editable version that submission fields attach to.
pub(super) struct Parents<'a> {
    pub app: &'a str,
    pub version: &'a str,
    pub info: &'a str,
    pub app_attrs: &'a Value,
    pub version_attrs: &'a Value,
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn flag(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

impl<T: Transport> Reader<'_, T> {
    /// One read whose non-zero exit the caller interprets; never retried.
    fn call(&mut self, args: &[&str]) -> Outcome<Response> {
        let argv: Vec<_> = args.iter().map(OsStr::new).collect();
        self.asc.0.call(false, &argv, self.d)
    }

    pub(super) fn submission(
        &mut self,
        scan: &mut Scan,
        at: &Parents<'_>,
        s: &Submission,
    ) -> Outcome {
        let app = at.app;
        if let Some(fields) = &s.copyright {
            scan.diff(
                "copyright".into(),
                at.version,
                Some((at.version, at.version_attrs)),
                fields,
                &[
                    "versions",
                    "update",
                    "--app",
                    app,
                    "--version-id",
                    at.version,
                ],
            )?;
        }
        if let Some(fields) = &s.content_rights {
            scan.diff(
                "content-rights".into(),
                app,
                Some((app, at.app_attrs)),
                fields,
                &["apps", "update", "--id", app],
            )?;
        }
        if let Some(fields) = &s.age_rating {
            let body = self.read(&["age-rating", "view", "--app-info-id", at.info])?;
            let declaration = id(&body["data"], "ageRatingDeclarations")?;
            scan.diff(
                "age-rating".into(),
                at.info,
                Some((&declaration, &body["data"]["attributes"])),
                fields,
                &["age-rating", "edit", "--app", app, "--app-info-id", at.info],
            )?;
        }
        if let Some(price) = &s.price {
            self.price(scan, app, price)?;
        }
        if let Some(availability) = &s.availability {
            self.availability(scan, app, availability)?;
        }
        if !s.iap_reviews.is_empty() {
            let iaps = self.list(
                &["iap", "list", "--app", app, "--paginate"],
                "inAppPurchases",
            )?;
            for review in &s.iap_reviews {
                if !iaps.iter().any(|row| row["id"] == review.iap_id) {
                    return Err(Failed::blocked(
                        "iap_unpinned",
                        "Every in-app purchase in SUBMISSION.json iapReviews must belong to this ASC app.",
                    ));
                }
                self.iap_review(scan, review)?;
            }
        }
        Ok(())
    }

    fn price(&mut self, scan: &mut Scan, app: &str, price: &Price) -> Outcome {
        let response = self.call(&["pricing", "current", "--app", app])?;
        let before = if response.code == 0 {
            let body: Value = serde_json::from_slice(&response.stdout).map_err(|_| evidence())?;
            let (Some(base), Some(current)) = (
                body["baseTerritory"].as_str(),
                body["customerPrice"].as_str(),
            ) else {
                return Err(evidence());
            };
            if body["appId"] != app {
                return Err(evidence());
            }
            if base == price.base_territory && cents(current).ok_or_else(evidence)? == price.cents {
                scan.verified.insert("price".into(), vec![app.to_owned()]);
                return Ok(());
            }
            json!([base, current])
        } else if http_status(&response) == Some(404) {
            Value::Null
        } else {
            return Err(release_asc::response_failure(&response));
        };
        let mut args = vec![
            "pricing",
            "schedule",
            "create",
            "--app",
            app,
            "--base-territory",
            &price.base_territory,
        ];
        if price.cents == 0 {
            args.push("--free");
        } else {
            args.extend(["--price", &price.customer_price]);
        }
        // ASC replaces the whole price schedule.
        let mut change = Change::new(
            "replace",
            "price".into(),
            app,
            None,
            &before,
            &(&price.base_territory, &price.customer_price),
            &args,
        )?;
        change.fields = vec!["baseTerritory".into(), "customerPrice".into()];
        scan.changes.push(change);
        Ok(())
    }

    fn availability(&mut self, scan: &mut Scan, app: &str, a: &Availability) -> Outcome {
        let response = self.call(&["pricing", "availability", "view", "--app", app])?;
        let body = (response.code == 0)
            .then(|| serde_json::from_slice::<Value>(&response.stdout).ok())
            .flatten()
            .filter(|body| body["data"]["type"] == "appAvailabilities");
        let Some(body) = body else {
            if contains(&response.stdout, NO_AVAILABILITY)
                || contains(&response.stderr, NO_AVAILABILITY)
            {
                return self.create_availability(scan, app, a);
            }
            return Err(if response.code == 0 {
                evidence()
            } else {
                release_asc::response_failure(&response)
            });
        };
        let availability = id(&body["data"], "appAvailabilities")?;
        let new_territories = body["data"]["attributes"]["availableInNewTerritories"]
            .as_bool()
            .ok_or_else(evidence)?;
        if new_territories != a.available_in_new_territories {
            return Err(Failed::blocked(
                "availability_policy_conflict",
                "ASC cannot change availableInNewTerritories after creation; change it in App Store Connect, then plan again.",
            ));
        }
        let rows = self.list(
            &[
                "pricing",
                "availability",
                "territory-availabilities",
                "--app",
                app,
                "--paginate",
            ],
            "territoryAvailabilities",
        )?;
        let mut known = BTreeSet::new();
        let mut enable = BTreeSet::new();
        let mut disable = BTreeSet::new();
        for row in &rows {
            let available = row["attributes"]["available"]
                .as_bool()
                .ok_or_else(evidence)?;
            let code = relation(row, "territory", "territories")?.ok_or_else(evidence)?;
            let desired = a.all_territories || a.territories.contains(&code);
            if desired && !available {
                enable.insert(code.clone());
            } else if !desired && available {
                disable.insert(code.clone());
            }
            known.insert(code);
        }
        if let Some(unknown) = a.territories.difference(&known).next() {
            return Err(invalid(format!(
                "Unknown availability territory {unknown}; use an ASC territory code."
            )));
        }
        for (selector, set, value) in [
            ("availability:enable", &enable, true),
            ("availability:disable", &disable, false),
        ] {
            if set.is_empty() {
                scan.verified
                    .insert(selector.into(), vec![availability.clone()]);
                continue;
            }
            let territories = set.iter().map(String::as_str).collect::<Vec<_>>().join(",");
            let mut change = Change::new(
                "update",
                selector.into(),
                app,
                Some(&availability),
                &(set, !value),
                &(set, value),
                &[
                    "pricing",
                    "availability",
                    "edit",
                    "--app",
                    app,
                    "--territory",
                    &territories,
                    "--available",
                    flag(value),
                ],
            )?;
            change.fields = vec!["available".into()];
            scan.changes.push(change);
        }
        scan.verified
            .insert("availability".into(), vec![availability]);
        Ok(())
    }

    fn create_availability(&mut self, scan: &mut Scan, app: &str, a: &Availability) -> Outcome {
        let territories = a
            .territories
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(",");
        let mut args = vec!["pricing", "availability", "create", "--app", app];
        if a.all_territories {
            args.push("--all-territories");
        } else {
            args.extend(["--territory", &territories]);
        }
        args.extend([
            "--available",
            "true",
            "--available-in-new-territories",
            flag(a.available_in_new_territories),
        ]);
        let mut change = Change::new(
            "create",
            "availability".into(),
            app,
            None,
            &Value::Null,
            &(
                a.all_territories,
                &a.territories,
                a.available_in_new_territories,
            ),
            &args,
        )?;
        change.fields = vec!["availableInNewTerritories".into(), "territories".into()];
        scan.changes.push(change);
        Ok(())
    }

    fn iap_review(&mut self, scan: &mut Scan, review: &IapReview) -> Outcome {
        let iap = review.iap_id.as_str();
        let body = self.read(&[
            "iap",
            "view",
            "--id",
            iap,
            "--include",
            "appStoreReviewScreenshot",
        ])?;
        if id(&body["data"], "inAppPurchases")? != iap {
            return Err(evidence());
        }
        scan.diff(
            format!("iap-review-note:{iap}"),
            iap,
            Some((iap, &body["data"]["attributes"])),
            &review.note,
            &["iap", "update", "--id", iap],
        )?;
        let selector = format!("iap-review-screenshot:{iap}");
        let image = &review.screenshot;
        match relation(
            &body["data"],
            "appStoreReviewScreenshot",
            "inAppPurchaseAppStoreReviewScreenshots",
        )? {
            None => {
                let mut change = Change::new(
                    "upload",
                    selector,
                    iap,
                    None,
                    &Value::Null,
                    image,
                    &[
                        "iap",
                        "review-screenshots",
                        "create",
                        "--iap-id",
                        iap,
                        "--file",
                    ],
                )?;
                change.files.push(image.clone());
                scan.changes.push(change);
            }
            Some(shot) => {
                let view = self.read(&[
                    "iap",
                    "review-screenshots",
                    "view",
                    "--screenshot-id",
                    &shot,
                ])?;
                if id(&view["data"], "inAppPurchaseAppStoreReviewScreenshots")? != shot {
                    return Err(evidence());
                }
                let attrs = &view["data"]["attributes"];
                // Existing review screenshots are never replaced.
                if attrs["sourceFileChecksum"] != image.md5.as_str() {
                    return Err(art::conflict());
                }
                art::delivered(attrs, image)?;
                scan.verified.insert(selector, vec![shot]);
            }
        }
        Ok(())
    }
}
