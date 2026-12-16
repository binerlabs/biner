//! Optional `app-store/SUBMISSION.json`: approved Step 12 submission fields that
//! `metadata` reconciles through the scoped ASC CLI.
use super::{
    input::{self, Fields, Inventory},
    invalid, media,
};
use crate::{
    config::AutomationProject,
    operation::{Deadline, Failed, Outcome},
    release_asc::identifier,
};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeSet;

pub(super) const PATH: &str = "app-store/SUBMISSION.json";
const MAX_IAP_REVIEWS: usize = 20;
const MAX_TERRITORIES: usize = 200;

#[derive(Clone, Copy)]
enum Kind {
    Frequency,
    Boolean,
    KidsAgeBand,
    Override,
    KoreaOverride,
    Url,
    Grac,
}

// ASC age rating declaration attribute, `asc age-rating edit` flag (ASC 7.16.0) and value kind.
// The deprecated ageRatingOverride is intentionally absent.
const AGE_RATING: [(&str, &str, Kind); 31] = [
    (
        "alcoholTobaccoOrDrugUseOrReferences",
        "--alcohol-tobacco-drug-use",
        Kind::Frequency,
    ),
    ("contests", "--contests", Kind::Frequency),
    ("gamblingSimulated", "--gambling-simulated", Kind::Frequency),
    (
        "gunsOrOtherWeapons",
        "--guns-or-other-weapons",
        Kind::Frequency,
    ),
    ("horrorOrFearThemes", "--horror-fear", Kind::Frequency),
    (
        "matureOrSuggestiveThemes",
        "--mature-suggestive",
        Kind::Frequency,
    ),
    (
        "medicalOrTreatmentInformation",
        "--medical-treatment",
        Kind::Frequency,
    ),
    (
        "profanityOrCrudeHumor",
        "--profanity-humor",
        Kind::Frequency,
    ),
    (
        "sexualContentGraphicAndNudity",
        "--sexual-content-graphic-nudity",
        Kind::Frequency,
    ),
    (
        "sexualContentOrNudity",
        "--sexual-content-nudity",
        Kind::Frequency,
    ),
    (
        "violenceCartoonOrFantasy",
        "--violence-cartoon",
        Kind::Frequency,
    ),
    ("violenceRealistic", "--violence-realistic", Kind::Frequency),
    (
        "violenceRealisticProlongedGraphicOrSadistic",
        "--violence-realistic-graphic",
        Kind::Frequency,
    ),
    ("advertising", "--advertising", Kind::Boolean),
    ("ageAssurance", "--age-assurance", Kind::Boolean),
    (
        "datingAndRelationships",
        "--dating-and-relationships",
        Kind::Boolean,
    ),
    ("gambling", "--gambling", Kind::Boolean),
    (
        "healthOrWellnessTopics",
        "--health-or-wellness-topics",
        Kind::Boolean,
    ),
    ("lootBox", "--loot-box", Kind::Boolean),
    ("messagingAndChat", "--messaging-and-chat", Kind::Boolean),
    ("parentalControls", "--parental-controls", Kind::Boolean),
    ("sharedLocation", "--shared-location", Kind::Boolean),
    ("socialMedia", "--social-media", Kind::Boolean),
    (
        "socialMediaAgeRestricted",
        "--social-media-age-restricted",
        Kind::Boolean,
    ),
    (
        "unrestrictedWebAccess",
        "--unrestricted-web-access",
        Kind::Boolean,
    ),
    (
        "userGeneratedContent",
        "--user-generated-content",
        Kind::Boolean,
    ),
    ("kidsAgeBand", "--kids-age-band", Kind::KidsAgeBand),
    (
        "ageRatingOverrideV2",
        "--age-rating-override-v2",
        Kind::Override,
    ),
    (
        "koreaAgeRatingOverride",
        "--korea-age-rating-override",
        Kind::KoreaOverride,
    ),
    (
        "developerAgeRatingInfoUrl",
        "--developer-age-rating-info-url",
        Kind::Url,
    ),
    (
        "gracRatingClassificationNumber",
        "--grac-rating-classification-number",
        Kind::Grac,
    ),
];

/// The `asc age-rating edit` flag for an age rating declaration attribute.
pub(super) fn age_flag(attribute: &str) -> Option<&'static str> {
    AGE_RATING
        .iter()
        .find(|(name, _, _)| *name == attribute)
        .map(|(_, flag, _)| *flag)
}

impl Kind {
    fn required(self) -> bool {
        matches!(self, Self::Frequency | Self::Boolean)
    }

    fn accepts(self, value: &Value) -> bool {
        match (self, value) {
            (Self::Boolean, Value::Bool(_)) => true,
            (_, Value::String(s)) => match self {
                Self::Frequency => matches!(s.as_str(), "NONE" | "INFREQUENT" | "FREQUENT"),
                Self::KidsAgeBand => {
                    matches!(
                        s.as_str(),
                        "FIVE_AND_UNDER" | "SIX_TO_EIGHT" | "NINE_TO_ELEVEN"
                    )
                }
                Self::Override => matches!(
                    s.as_str(),
                    "NONE"
                        | "NINE_PLUS"
                        | "THIRTEEN_PLUS"
                        | "SIXTEEN_PLUS"
                        | "EIGHTEEN_PLUS"
                        | "UNRATED"
                ),
                Self::KoreaOverride => matches!(
                    s.as_str(),
                    "NONE" | "ALL" | "TWELVE_PLUS" | "FIFTEEN_PLUS" | "NINETEEN_PLUS"
                ),
                Self::Url => input::https(s),
                Self::Grac => input::text(s, 64),
                Self::Boolean => false,
            },
            _ => false,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Document {
    schema_version: u32,
    copyright: Option<String>,
    content_rights: Option<String>,
    age_rating: Option<Fields>,
    price: Option<PriceDocument>,
    availability: Option<AvailabilityDocument>,
    iap_reviews: Option<Vec<IapReviewDocument>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PriceDocument {
    base_territory: String,
    customer_price: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AvailabilityDocument {
    all_territories: bool,
    #[serde(default)]
    territories: Vec<String>,
    available_in_new_territories: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct IapReviewDocument {
    iap_id: String,
    review_note: String,
    screenshot: ScreenshotDocument,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScreenshotDocument {
    file: String,
    sha256: String,
}

pub(super) struct Price {
    pub base_territory: String,
    pub cents: u64,
    /// Normalized for `asc pricing schedule create --price`.
    pub customer_price: String,
}

pub(super) struct Availability {
    pub all_territories: bool,
    pub territories: BTreeSet<String>,
    pub available_in_new_territories: bool,
}

pub(super) struct IapReview {
    pub iap_id: String,
    pub note: Fields,
    pub screenshot: media::Image,
}

/// Validated submission sections; each `None` or empty section is left untouched in ASC.
pub(super) struct Submission {
    pub copyright: Option<Fields>,
    pub content_rights: Option<Fields>,
    pub age_rating: Option<Fields>,
    pub price: Option<Price>,
    pub availability: Option<Availability>,
    pub iap_reviews: Vec<IapReview>,
}

/// Whole currency units with at most two decimals, as cents.
pub(super) fn cents(price: &str) -> Option<u64> {
    let (whole, fraction) = match price.split_once('.') {
        Some((whole, fraction)) if (1..=2).contains(&fraction.len()) => (whole, fraction),
        Some(_) => return None,
        None => (price, ""),
    };
    if !(1..=6).contains(&whole.len())
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let fraction = match fraction.len() {
        0 => 0,
        1 => fraction.parse::<u64>().ok()? * 10,
        _ => fraction.parse::<u64>().ok()?,
    };
    Some(whole.parse::<u64>().ok()? * 100 + fraction)
}

fn territory(code: &str) -> bool {
    code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase())
}

fn single(key: &str, value: String) -> Fields {
    Fields::from([(key.to_owned(), Value::String(value))])
}

fn age_rating(fields: Fields) -> Outcome<Fields> {
    for (name, _, kind) in AGE_RATING {
        match fields.get(name) {
            Some(value) if !kind.accepts(value) => {
                return Err(invalid(format!(
                    "Check ageRating.{name}: use an ASC value of the documented kind."
                )));
            }
            None if kind.required() => {
                return Err(invalid(format!("Supply the required ageRating.{name}.")));
            }
            _ => {}
        }
    }
    if let Some(key) = fields.keys().find(|key| age_flag(key).is_none()) {
        return Err(invalid(format!(
            "Remove the unsupported ageRating.{key}; use ageRatingOverrideV2 instead of the deprecated override."
        )));
    }
    let yes = |key: &str| fields.get(key) == Some(&Value::Bool(true));
    if yes("socialMedia") && !yes("userGeneratedContent")
        || yes("socialMediaAgeRestricted") && !(yes("ageAssurance") && yes("socialMedia"))
    {
        return Err(invalid(
            "socialMedia requires userGeneratedContent, and socialMediaAgeRestricted requires ageAssurance and socialMedia.",
        ));
    }
    Ok(fields)
}

impl Document {
    pub(super) fn validate(
        self,
        p: &AutomationProject,
        inventory: &mut Inventory,
        d: Deadline,
    ) -> Outcome<Submission> {
        if self.schema_version != 1 {
            return Err(invalid("Use SUBMISSION.json schemaVersion 1."));
        }
        let sections = &mut inventory.submission;
        let copyright = self
            .copyright
            .map(|s| {
                sections.push("copyright");
                if !input::text(&s, 200) || s.contains('\n') {
                    return Err(invalid(
                        "Use a one-line copyright of at most 200 characters.",
                    ));
                }
                Ok(single("copyright", s))
            })
            .transpose()?;
        let content_rights = self
            .content_rights
            .map(|s| {
                sections.push("contentRights");
                if !matches!(
                    s.as_str(),
                    "DOES_NOT_USE_THIRD_PARTY_CONTENT" | "USES_THIRD_PARTY_CONTENT"
                ) {
                    return Err(invalid(
                        "Use contentRights DOES_NOT_USE_THIRD_PARTY_CONTENT or USES_THIRD_PARTY_CONTENT.",
                    ));
                }
                Ok(single("contentRightsDeclaration", s))
            })
            .transpose()?;
        let age_rating = self
            .age_rating
            .map(|fields| {
                sections.push("ageRating");
                age_rating(fields)
            })
            .transpose()?;
        let price = self
            .price
            .map(|price| {
                sections.push("price");
                let cents = cents(&price.customer_price)
                    .filter(|_| territory(&price.base_territory))
                    .ok_or_else(|| {
                        invalid(
                            "Use a 3-letter price.baseTerritory and a customerPrice such as 0 or 4.99.",
                        )
                    })?;
                Ok::<_, Failed>(Price {
                    base_territory: price.base_territory,
                    cents,
                    customer_price: format!("{}.{:02}", cents / 100, cents % 100),
                })
            })
            .transpose()?;
        let availability = self
            .availability
            .map(|a| {
                sections.push("availability");
                let territories: BTreeSet<_> = a.territories.iter().cloned().collect();
                if a.all_territories != a.territories.is_empty()
                    || territories.len() != a.territories.len()
                    || a.territories.len() > MAX_TERRITORIES
                    || !a.territories.iter().all(|t| territory(t))
                {
                    return Err(invalid(
                        "Use allTerritories true without territories, or 1–200 unique 3-letter territories.",
                    ));
                }
                Ok(Availability {
                    all_territories: a.all_territories,
                    territories,
                    available_in_new_territories: a.available_in_new_territories,
                })
            })
            .transpose()?;
        let mut iap_reviews = Vec::new();
        if let Some(reviews) = self.iap_reviews {
            sections.push("iapReviews");
            if reviews.len() > MAX_IAP_REVIEWS {
                return Err(invalid("Declare at most 20 iapReviews."));
            }
            let pinned = p.app.asc_iap_resource_ids.as_deref().unwrap_or_default();
            let mut seen = BTreeSet::new();
            for review in reviews {
                d.left()?;
                if !identifier(&review.iap_id) || !seen.insert(review.iap_id.clone()) {
                    return Err(invalid(
                        "Use each ASC in-app purchase ID once in iapReviews.",
                    ));
                }
                if !pinned.contains(&review.iap_id) {
                    return Err(Failed::blocked(
                        "iap_unpinned",
                        "Pin each reviewed in-app purchase in app.asc_iap_resource_ids.",
                    ));
                }
                if !input::text(&review.review_note, 4000) {
                    return Err(invalid(
                        "Use a nonempty reviewNote of at most 4000 characters.",
                    ));
                }
                let screenshot = media::review_image(
                    &p.root,
                    review.screenshot.file.into(),
                    review.screenshot.sha256,
                    inventory,
                    d,
                )?;
                iap_reviews.push(IapReview {
                    iap_id: review.iap_id,
                    note: single("reviewNote", review.review_note),
                    screenshot,
                });
            }
        }
        Ok(Submission {
            copyright,
            content_rights,
            age_rating,
            price,
            availability,
            iap_reviews,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prices_normalize_to_cents_without_rounding() {
        for (raw, expected) in [
            ("0", Some(0)),
            ("4.99", Some(499)),
            ("4.9", Some(490)),
            ("999999.99", Some(99_999_999)),
            ("1.999", None),
            ("1.", None),
            (".5", None),
            ("1000000", None),
            ("-1", None),
            ("+1", None),
            ("1,99", None),
        ] {
            assert_eq!(cents(raw), expected, "{raw}");
        }
    }

    #[test]
    fn every_age_rating_attribute_has_one_flag() {
        let names: BTreeSet<_> = AGE_RATING.iter().map(|(name, _, _)| *name).collect();
        let flags: BTreeSet<_> = AGE_RATING.iter().map(|(_, flag, _)| *flag).collect();
        assert_eq!((names.len(), flags.len()), (31, 31));
        assert_eq!(age_flag("ageRatingOverride"), None);
        assert_eq!(age_flag("advertising"), Some("--advertising"));
    }
}
