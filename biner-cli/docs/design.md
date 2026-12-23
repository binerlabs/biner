# Figma design handoff

Use `biner design brief` in a sprint with affected visual surfaces. It names the current spec and verified local reference pins. Copy it to OMP, which operates Figma and produces original artwork; the CLI does not open Figma, create links, spend credits or do the design. If Figma is unavailable, leave the handoff pending and import a real result later. Skip this workflow for a nonvisual fix.

## Choose a direction

In 0.31.0+, visual sprints start with a choice, including existing sprints waiting at `references`. Before design or the first development task starts, adjust scope with `biner sprint surfaces --surface app-ui --surface app-icon`. Use `--none` only to correct an accidentally visual non-design sprint.

- **References:** use the [gallery](refs.md#shared-gallery) or select and pin local images, then `biner sprint advance`. At least one verified in-scope pin is required.
- **From scratch:** `biner sprint advance --design-source scratch`. Propose a direction from the brief.
- **Existing design:** `biner sprint advance --design-source existing --figma "$FIGMA_FILE_URL"`. Inspect that file in OMP. Handoffs must use the selected file.

The latter two paths ignore earlier inspiration pins without deleting them. Use an empty `observations` object. None of these choices approves design or proves access to Figma.

## Review in two stages

1. Inspect the chosen inputs. Create one editable representative screen and a demanding state. Import a sample from a project-relative JSON file.
2. Open those exact Figma nodes and record the owner's decision. A revision request retains its evidence and notes. Keep unchanged nodes and import the revision under a **new named Figma version**. `--replace` is required to supersede an undecided import or final approval.
3. Once the sample is approved, create the system, connect the prototype and audit it. Import a final version, then review it separately. A changed sample or direction must be reviewed again before a final import.

```sh
biner design brief --json
biner design import evidence/design-sample.json
biner design review --decision revise --reviewer 'Project owner' --evidence evidence/review-1.md --note 'Show a failed save with a retained draft and a retry action.'
biner design import evidence/design-sample-v2.json
biner design review --decision approve --reviewer 'Project owner' --evidence evidence/review-2.md --note 'The retained draft and retry are visible.'
biner design import evidence/design-audit.json
biner design review --decision approve --reviewer 'Project owner' --evidence evidence/audit-review.md --note 'Checked the connected flows, states and approved components.'
biner design show --json
```

Import and review files are root-relative, in the resolved project. `design show` returns `status`, `reason`, `history` and Markdown-friendly `text`. It does not change anything. The active sprint determines which review is shown. Final approval writes `docs/design/DESIGN_DIRECTION.md` and `docs/design/DESIGN_SYSTEM.md` together with the review. Use `--replace-docs` only after inspecting differences when existing documents predate the workflow or were edited outside it. No design command starts implementation or changes a sprint phase. To advance from audit, use the separate sprint phase action. The current design, spec, scoped pins and review evidence must still match the approved version.

## Handoff format (schema 1)

Use real Figma file and node URLs and local evidence. These values illustrate the format only; they are not evidence or a usable Figma file.

```json
{
  "schema": 1,
  "stage": "sample",
  "version": "Sample 2",
  "file": "https://www.figma.com/design/ABC123/Example",
  "representative": "https://www.figma.com/design/ABC123/Example?node-id=1-2",
  "demanding_state": "https://www.figma.com/design/ABC123/Example?node-id=1-3",
  "evidence": ["evidence/sample-review.md"],
  "direction": {
    "observations": {},
    "adaptation": "Use one persistent action next to the retained draft.",
    "exclusions": "No copied iconography or illustrations.",
    "hierarchy": "Draft title, last saved state, then the single primary action.",
    "artwork": "Use original field sketches, with provenance recorded separately."
  }
}
```

`observations` maps each exact scoped pinned image path to a concrete observation. An empty map means no pins were used. Keep external reference images separate from original art, Figma concept mockups and verified captures from a running build. The handoff must name what was adapted; a brand name does not show that its image was inspected.

For a final import set `stage` to `final`, assign a different `version`, and add `delivery`:

| Field | Required content |
| --- | --- |
| `typography`, `colors`, `spacing` | Approved token choices and their use. |
| `components`, `variants`, `layout` | Editable components and state variants, interaction and responsive behavior. |
| `audit` | Issues found, changes made, and any scoped exclusions. |
| `flows` | Array of records with `entry`, `destination`, `back`, and `recovery` Figma node URLs. |
| `states` | Map with `loading`, `empty`, `error`, `retry`, `permission`, `long-copy` and `purchase`. Use `{"node":"https://…?node-id=1-4"}` or `{"excluded":"Reason this is out of scope"}`. Error and retry must link to frames. |

The reviewer is responsible for inspecting the named versions and prototype behavior in Figma. The CLI checks local evidence, link shape and the review binding; it does not claim to have accessed a Figma file or verified a human judgment. Product implementation, QA and publishing each have independent gates.
