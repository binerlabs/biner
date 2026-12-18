# Brief coverage (0.21.0)

Use `biner brief coverage --help` to check local support. Where the workflow permits it in Steps 05–06, compare the approved brief's atlas and acceptance matrix with **independently observed** Figma MCP mappings. Use stdin to keep the app repository read-only. No project config, persistent manifest, provider request or design write is needed.

```sh
biner brief coverage --input - --scope all --json <<'JSON'
{
  "target_version": "draft-7",
  "requirements": [
    {"screen":"mobile.library","state":"empty","acceptance":["A1"],"components":["button.primary"],"icons":["plus"],"motion":["enter"],"os_exceptions":[]},
    {"screen":"mobile.library","state":"permission","acceptance":["A2"],"components":[],"icons":[],"motion":[],"os_exceptions":["OS.camera.prompt"]}
  ],
  "observations": [
    {"screen":"mobile.library","state":"empty","acceptance":["A1"],"components":["button.primary"],"icons":["plus"],"motion":["enter"],"os_exceptions":[],"node":"1:2","version":"draft-7"},
    {"screen":"mobile.library","state":"permission","acceptance":["A2"],"components":[],"icons":[],"motion":[],"os_exceptions":["OS.camera.prompt"],"node":"9:4","version":"draft-7"}
  ]
}
JSON
# Or reuse an existing private input outside the project:
biner brief coverage --input "$INPUT" --scope all --json
```

## Input and interpretation

- One JSON object, at most 4 MiB. `target_version` is the exact file revision ID under audit (draft before approval, pinned revision when applicable), not a title or an instruction to select the latest file. Use the same file throughout. Supply `requirements` (nonempty) and `observations` (possibly empty), up to 4096 rows each. Unknown fields are rejected.
- Each `(screen, state)` pair occurs once per inventory. Qualify screen IDs across surfaces, pages and placements. All five arrays are required, even when empty. Supply up to 512 unique IDs per array. Each requirement needs at least one `acceptance` ID. Compare actual component variants, semantic icons and motion IDs **in that state**; repeated uses of an instance count once. `os_exceptions` points to documented OS-owned exceptions with placement and reason, not permission to skip app-owned assets. Include the Specs record node for a system-only state.
- Each observation needs `node` (Figma node ID) and `version` from the observed revision. When sharing a node across states, supply distinct `variant_node` IDs for the actual inspected variants on **every** such row. A missing node, missing revision, drift or ambiguous reuse blocks a match. Never invent IDs for unavailable evidence.
- All IDs are case-sensitive strings of 1–128 ASCII letters, digits or `._:/@+-;`. Use only non-secret IDs. Reports include screen, state and mapping IDs, not raw Figma payloads. `all` (default) checks every supplied row, not the completeness of the source extraction.

Exit **0** `MATCHED` means structural agreement only. Exit **3** `BLOCKED` reports duplicates, missing or orphaned states/IDs and evidence conflicts. Inspect `findings` by `screen`, `state`, `field`, `id` and `code`; only the first 200 are shown (`finding_count`, `truncated`). Correct conflicting duplicates first: comparisons use the first row per key. Exit **2** means invalid arguments or input (`INVALID_INPUT` for input errors); **1** means output failure.

Biner cannot validate provenance, determine whether an exception is justified, or detect omissions common to both inventories. If unavailable, reconcile the atlas and Specs mappings directly against Figma MCP observations. In either case, inspect actual renders, assets, prototype playback and motion, complete the full Step 06 review, obtain owner approval and save the named Figma version separately.
