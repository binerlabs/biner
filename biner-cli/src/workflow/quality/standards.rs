use clap::ValueEnum;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Surface {
    AppUi,
    AppIcon,
    AppStoreScreenshots,
    LandingPage,
    Illustrations,
    Onboarding,
    Paywall,
}

pub(super) struct Standard {
    pub title: &'static str,
    checks: &'static [&'static str],
    pub study: Study,
}

#[derive(Clone, Copy, Serialize)]
pub(super) struct Study {
    width: u32,
    height: u32,
    failure: &'static str,
    correction: &'static str,
    evidence: &'static str,
}

impl Study {
    pub fn summary(self) -> String {
        format!(
            "Original practice study at {}×{} px\nBefore: {}\nAfter: {}\nRequired review evidence: {}",
            self.width, self.height, self.failure, self.correction, self.evidence
        )
    }
}

impl Surface {
    pub const ALL: &[Self] = &[
        Self::AppUi,
        Self::AppIcon,
        Self::AppStoreScreenshots,
        Self::LandingPage,
        Self::Illustrations,
        Self::Onboarding,
        Self::Paywall,
    ];

    pub fn parse(id: &str) -> Result<Self, String> {
        Self::ALL
            .iter()
            .copied()
            .find(|surface| surface.id() == id)
            .ok_or_else(|| format!("Unknown visual surface {id:?}; run biner quality standards"))
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::AppUi => "app-ui",
            Self::AppIcon => "app-icon",
            Self::AppStoreScreenshots => "app-store-screenshots",
            Self::LandingPage => "landing-page",
            Self::Illustrations => "illustrations",
            Self::Onboarding => "onboarding",
            Self::Paywall => "paywall",
        }
    }

    pub fn path(self) -> String {
        format!("docs/standards/{}.md", self.id())
    }

    pub fn standard(self) -> Standard {
        match self {
            Self::AppUi => Standard {
                title: "App UI",
                checks: &[
                    "Compare approved Figma frames to running captures of the same state at equivalent viewport size and scale.",
                    "Identify one primary action immediately; compare hierarchy, component variants, color, type and spacing tokens.",
                    "Stress long copy, focus order and visible focus or touch targets; check clipping and contrast in intended themes.",
                    "Trigger a failure, use the visible recovery action and confirm the user does not lose input.",
                ],
                study: Study {
                    width: 320,
                    height: 240,
                    failure: "An error only says ‘Failed’, with no way back to a retained draft.",
                    correction: "Explain what failed, make retry primary and keep the draft available.",
                    evidence: "Approved frame and same-size running screenshot; show a failed save, preserved input and successful retry.",
                },
            },
            Self::AppIcon => Standard {
                title: "App icon",
                checks: &[
                    "Recognize the original silhouette in a small launcher slot without relying on text.",
                    "Preview all intended system masks, platform variants and dark/light surfaces; keep edges and contrast legible.",
                    "Compare target-size exports against approved artwork and document the original art source and platform export spec.",
                ],
                study: Study {
                    width: 64,
                    height: 64,
                    failure: "Fine detail and text disappear inside the small mask.",
                    correction: "Use one distinct silhouette with a clear margin and enough contrast to survive the mask.",
                    evidence: "Original source and target-size exports; show real platform mask and variants on light and dark backgrounds.",
                },
            },
            Self::AppStoreScreenshots => Standard {
                title: "App Store screenshots",
                checks: &[
                    "At storefront thumbnail size, the first image communicates one clear benefit; subsequent images communicate distinct story beats.",
                    "Compare each localized composition to its same-build in-app capture. Show actual activity, not only title art, sign-in or splash screens.",
                    "Keep copy readable and accurate for each locale; do not invent functionality, pricing or testimonials, and identify applicable paid features.",
                    "Verify each device class, export size and format against the current Apple screenshot specifications and App Review Guidelines §2.3.",
                ],
                study: Study {
                    width: 138,
                    height: 299,
                    failure: "A splash screen and tiny text do not show an outcome in the first thumbnail.",
                    correction: "Use one readable benefit and show the user reaching it inside the app.",
                    evidence: "Ordered localized storefront exports at native size and a small first thumbnail; link each export to its original same-build capture.",
                },
            },
            Self::LandingPage => Standard {
                title: "Landing page",
                checks: &[
                    "Read the opening viewport at desktop and mobile widths: can a new visitor name the outcome and audience?",
                    "Follow the primary CTA and every visible link; check correct destinations, focus and error handling.",
                    "Verify claims, examples and pricing against approved sources; inspect crop and copy at narrow and wide breakpoints.",
                ],
                study: Study {
                    width: 360,
                    height: 230,
                    failure: "A generic headline competes with two equal calls to action, and the hero clips on mobile.",
                    correction: "Name the outcome, keep one working primary CTA above the fold and show the proof at a responsive size.",
                    evidence: "Running URL or local build captures at narrow and wide sizes, link/CTA evidence, and source for each product claim.",
                },
            },
            Self::Illustrations => Standard {
                title: "Illustrations",
                checks: &[
                    "Verify authorized or original provenance; the illustration should explain a state or guide an action rather than compete with it.",
                    "Compare shape, lighting, framing and palette to the other art in the system.",
                    "Preview at the smallest and largest target size in the actual state; check scale, padding, contrast and cropping.",
                ],
                study: Study {
                    width: 280,
                    height: 200,
                    failure: "An oversized, unrelated decoration crowds the empty-state explanation and its action.",
                    correction: "Use one small related drawing, consistent with the set, and leave room for actionable text.",
                    evidence: "Source artwork and provenance plus a target-state capture at intended scale; show the art alongside another asset in the set.",
                },
            },
            Self::Onboarding => Standard {
                title: "Onboarding",
                checks: &[
                    "Walk from a clean start to first value; every screen advances that goal without unnecessary data entry.",
                    "Exercise back, interrupt and restart; verify entered data survives where promised.",
                    "Deny relevant permissions, follow recovery and retry. Check long copy, focus and touch targets.",
                ],
                study: Study {
                    width: 320,
                    height: 250,
                    failure: "A form jumps to a permission request with no back path, and the entered name is lost.",
                    correction: "Explain the next step and preserve the input when the user goes back or recovers.",
                    evidence: "Capture the forward flow, back navigation, denied permission and recovery, with evidence of preserved input and first value.",
                },
            },
            Self::Paywall => Standard {
                title: "Paywall",
                checks: &[
                    "Name entitlements, localized price, billing period, renewal terms and any applicable trial terms next to the purchase action.",
                    "Verify close and restore where applicable; distinguish cancellation from failure and show clear recovery.",
                    "Record purchase, cancellation, failure and restoration in the supported test environment; verify actual entitlement changes.",
                ],
                study: Study {
                    width: 320,
                    height: 280,
                    failure: "A generic ‘Continue’ conceals recurring billing and has no close or restore action.",
                    correction: "Name the plan, billing and entitlement; make close, restore and purchase outcomes understandable.",
                    evidence: "Localized running captures with matching price and terms, plus supported purchase QA for cancellation, restore and failure recovery.",
                },
            },
        }
    }

    pub fn markdown(self) -> String {
        let standard = self.standard();
        let mut out = format!(
            "<!-- biner-standard:1 -->\n# {}\n\n## Human checklist\n\n",
            standard.title
        );
        for check in standard.checks {
            out.push_str(&format!("- [ ] {check}\n"));
        }
        out.push_str(&format!("\n## Required evidence\n\n{}\n\n## Deterministic preflight\n\nVerify readable source files, exact configured target dimensions, source identity and relevant build, locale and Figma bindings. A pass does not establish visual quality or publication approval.\n", standard.study.evidence));
        if self == Self::AppStoreScreenshots {
            out.push_str(&format!("\nApple sources (checked 2026-12-22):\n\n- {}\n- {}\n\nUse the current first-party device/dimension table to set the target variant; this template does not copy the table.\n", super::APPLE_GUIDE, super::APPLE_SPECS));
        }
        out
    }

    pub fn preview(self, after: bool) -> String {
        let study = self.standard().study;
        // Original, local teaching illustrations, not product screenshots or upload-ready artwork.
        let art = match (self, after) {
            (Self::AppUi, false) => {
                r##"<text x="20" y="38" font-size="18">New draft</text><rect x="20" y="55" width="280" height="60" rx="8" fill="#20304b"/><text x="25" y="160" fill="#ffb6ad">Failed.</text>"##
            }
            (Self::AppUi, true) => {
                r##"<text x="20" y="38" font-size="18">New draft</text><rect x="20" y="55" width="280" height="60" rx="8" fill="#20304b"/><text x="34" y="85">Field notes</text><text x="20" y="148">Could not save. Your draft is here.</text><rect x="20" y="173" width="120" height="44" rx="8" fill="#82d5b7"/><text x="48" y="200" fill="#14283a">Retry save</text>"##
            }
            (Self::AppIcon, false) => {
                r##"<rect x="1" y="1" width="62" height="62" rx="16" fill="#26384d"/><ellipse cx="32" cy="28" rx="19" ry="15" fill="none" stroke="#57766f"/><path d="M16 38L26 14l5 22 5-22 12 24M18 24h28M18 28h28M18 32h28" fill="none" stroke="#57766f"/><text x="16" y="48" font-size="7" fill="#57766f">FIELD LOG</text>"##
            }
            (Self::AppIcon, true) => {
                r##"<rect x="1" y="1" width="62" height="62" rx="16" fill="#23364b"/><path d="M14 45 24 20l8 13 7-15 13 27Z" fill="#82d5b7"/><circle cx="35" cy="16" r="3" fill="#ffe29b"/>"##
            }
            (Self::AppStoreScreenshots, false) => {
                r##"<rect width="138" height="299" fill="#3d4268"/><circle cx="69" cy="131" r="39" fill="#4d5782"/><text x="35" y="139" font-size="12">FIELD LOG</text><text x="35" y="187" font-size="6">Tools for modern teams</text>"##
            }
            (Self::AppStoreScreenshots, true) => {
                r##"<text x="14" y="31" font-size="17">Find any</text><text x="14" y="51" font-size="17">field note</text><rect x="9" y="72" width="120" height="227" rx="12" fill="#20304b"/><text x="17" y="100" font-size="9">Notes near North Ridge</text><rect x="17" y="114" width="104" height="42" rx="5" fill="#82d5b7"/><text x="24" y="136" font-size="9" fill="#14283a">Creek crossing</text><rect x="17" y="162" width="104" height="42" rx="5" fill="#344759"/><text x="24" y="188" font-size="9">Trail conditions</text>"##
            }
            (Self::LandingPage, false) => {
                r##"<text x="20" y="58" font-size="19">Power your next chapter</text><rect x="20" y="82" width="126" height="36" rx="6" fill="#82d5b7"/><rect x="153" y="82" width="126" height="36" rx="6" fill="#82d5b7"/><text x="41" y="104" fill="#14283a">Learn more</text><text x="190" y="104" fill="#14283a">Get going</text><circle cx="348" cy="183" r="72" fill="#5a6194"/>"##
            }
            (Self::LandingPage, true) => {
                r##"<text x="20" y="46" font-size="19">Share a trail report in minutes</text><text x="20" y="73">Organize photos and field notes in one link.</text><rect x="20" y="91" width="142" height="40" rx="7" fill="#82d5b7"/><text x="34" y="116" fill="#14283a">See a sample report</text><rect x="20" y="149" width="320" height="60" rx="8" fill="#20304b"/><text x="35" y="175">North Ridge • Trail report</text><text x="35" y="197" fill="#a8bbd5">3 observations · 4 photos</text>"##
            }
            (Self::Illustrations, false) => {
                r##"<path d="M-24 124 204-12l87 218L40 183Z" fill="#454064"/><circle cx="213" cy="142" r="80" fill="#604958"/><text x="24" y="163" fill="#927784">No saved reports</text>"##
            }
            (Self::Illustrations, true) => {
                r##"<rect x="116" y="23" width="48" height="61" rx="7" fill="#82d5b7"/><path d="M126 39h26m-26 11h23m-23 11h18" stroke="#244458" stroke-width="4"/><text x="80" y="112">No saved reports</text><text x="68" y="133" fill="#a8bbd5">Keep your next walk here.</text><rect x="87" y="150" width="106" height="36" rx="7" fill="#82d5b7"/><text x="102" y="172" fill="#14283a">Create report</text>"##
            }
            (Self::Onboarding, false) => {
                r##"<text x="20" y="48" font-size="18">Allow location access</text><text x="20" y="75">Required to continue.</text><rect x="20" y="170" width="280" height="43" rx="7" fill="#82d5b7"/><text x="134" y="195" fill="#14283a">Allow</text>"##
            }
            (Self::Onboarding, true) => {
                r##"<text x="20" y="34" fill="#a8bbd5">← Back</text><text x="20" y="68" font-size="18">Place your first report</text><text x="20" y="93">Saved draft: North Ridge</text><text x="20" y="118" fill="#a8bbd5">Use GPS or pick the park yourself.</text><rect x="20" y="148" width="280" height="44" rx="7" fill="#82d5b7"/><text x="119" y="174" fill="#14283a">Use location</text><text x="96" y="219">Choose a park instead</text>"##
            }
            (Self::Paywall, false) => {
                r##"<text x="22" y="72" font-size="23">Unlock everything</text><text x="22" y="106" fill="#a8bbd5">Upgrade for your best experience.</text><rect x="22" y="196" width="276" height="50" rx="7" fill="#82d5b7"/><text x="128" y="226" fill="#14283a">Continue</text>"##
            }
            (Self::Paywall, true) => {
                r##"<text x="249" y="33" fill="#a8bbd5">Close ×</text><text x="22" y="70" font-size="22">Field Log Plus</text><text x="22" y="98">Offline maps and unlimited reports.</text><text x="22" y="137">$5.00 per month</text><text x="22" y="160" fill="#a8bbd5">Renews monthly until canceled.</text><rect x="22" y="181" width="276" height="46" rx="7" fill="#82d5b7"/><text x="98" y="208" fill="#14283a">Subscribe for $5/month</text><text x="105" y="255">Restore purchases</text>"##
            }
        };
        let title = self.standard().title;
        let label = if after { "Corrected" } else { "Before" };
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" role="img"><title>{label} — {title} practice study</title><rect width="100%" height="100%" fill="#151f33"/><g font-family="system-ui, sans-serif" font-size="13" fill="#f5f7ff">{art}</g></svg>"##,
            study.width, study.height
        )
    }
}
