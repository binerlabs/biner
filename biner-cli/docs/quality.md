# Visual Standards and manual review

Browse Visual Standards independently of sprint state. `biner quality standards` lists seven surfaces. `biner quality standards app-ui` prints the checklist, study, required evidence and review count; `--json` provides the checklist and history. `biner quality standards --write` writes the seven versioned templates under `docs/standards/` without overwriting existing versions. Leave the schema marker intact when adding project criteria. The standard's minimum checklist continues to apply.

`biner quality study paywall --export` writes original before/after SVGs into `.biner/quality/studies/`. Open the two reported paths with the local system viewer; they are sized for the practice target, not production exports. Without `--export`, the command is read-only. The studies illustrate specific failures and corrections; do not ship them as product assets.

```sh
biner quality review paywall --practice --decision pass \
  --reviewer 'Project owner' --evidence evidence/practice-paywall.md \
  --note 'At preview size the corrected price is readable and close and restore are easy to find.'
```

Practice uses its own history and never satisfies the real release gate, even if there is a sprint. Keep reviews concrete. A real pass records a human judgment, not merely valid files or a successful script.

## Configure real release inputs

In an active sprint, create `docs/standards/INPUTS.json` with schema 1. Scope `surfaces` and `variants` to the work to be released. Give separate variant IDs to different locales, target sizes, platform icon variants or devices. Use stable IDs of up to 80 letters, numbers, dashes or underscores. Every configured target on each affected surface must pass independently.

```json
{
  "schema": 1,
  "surfaces": {
    "app-ui": {
      "variants": {
        "mobile-en": {
          "source": "Editor / offline save recovery",
          "size": [390, 844],
          "locale": "en-US",
          "figma_revision": "Editor 3",
          "build": { "id": "web-14", "receipt": "evidence/web-build.json" },
          "files": [
            { "path": "evidence/editor-retry.png", "kind": "capture" },
            { "path": "evidence/editor-copy.md", "kind": "source" }
          ]
        }
      }
    }
  }
}
```

- `source` is the source identity: name the specific art, frame, page or story beat. `size` is `[width,height]` in pixels. `locale` is required for localized UI, screenshots, landing pages, onboarding and paywalls; `figma_revision` is required for app UI, onboarding and paywalls, and should be supplied elsewhere when applicable.
- A `build` binds the reviewed build ID to a local receipt (for example, a saved build/run/QA command report). Use it wherever the work is integrated in a running product. App icons and illustrations can have standalone exports; other surfaces require both the build receipt and running captures.
- `capture` and `export` must be decodable images of the target dimensions; `source` denotes supporting original artwork, Figma evidence, locale copy, link checks or QA logs. List material files, including local copy sources, so edits to them reopen the relevant judgment. The CLI reads files relative to the project, rejects unsafe paths and bounds each file at 32 MiB.
- For `app-store-screenshots`, use one ordered export set and one original same-build capture per image. The raw captures may have different dimensions from the final device export. Set `apple: { "device": "iPhone 6.9-inch", "checked_on": "YYYY-MM-DD" }` on each applicable variant after verifying current requirements. Apple exports are PNG or JPEG and there must be 1–10 per device-size and locale variant. Use Apple's [screenshot specifications](https://developer.apple.com/help/app-store-connect/reference/app-information/screenshot-specifications/) for the target size, and [App Review Guidelines §2.3](https://developer.apple.com/app-store/review/guidelines/#accurate-metadata) for truthful content. Biner compares files against the configured size; it does not maintain a duplicate table of Apple's changing device classes.
- For a genuine exclusion, replace the surface's `variants` with `"exclusion": "Concrete out-of-scope reason"` and record `--decision exclude` with local owner evidence. A missing or excluded variant is not accepted as a pass. The project spec is bound to an exclusion and changes require a new decision.

## Check, review and recover

```sh
biner quality preflight app-ui --json
biner quality review app-ui --variant mobile-en --decision pass \
  --reviewer 'Project owner' --evidence evidence/editor-review.md \
  --note 'Compared the approved and runtime states. Verified primary action, text contrast, focus and retry without losing a draft.'
biner quality show app-ui --json
```

With no surface filter, `preflight` and `show` use the affected sprint surfaces, or all seven if no surface is in scope. `preflight` is read-only and exits 1 when a check fails or required input is missing. `show` lists per-variant `pass`, `fail`, `pending` or `excluded` results and the attributed history. A real pass cannot be recorded until deterministic preflight passes. Use `--variant` when reviewing a surface with more than one target. `--decision fail` and `--decision pending` keep the gate closed; a later review preserves the old decision.

After changing a referenced asset, build receipt/ID, locale, copy, Figma revision, scoped reference or review evidence, inspect `biner quality show`, rerun the affected preflight and submit a fresh human review. An unrelated surface or locale keeps its review unless it depends on changed material. Update the inputs when a new build or revised asset is stored at a different path. Practice, passing preflight, manual review, platform QA and permission to publish are separate: these commands do not launch a simulator, advance the sprint or publish anything.
