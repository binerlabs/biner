# Brief PDF evidence (0.21.0)

For Step 04, work in the designated local research folder. No app project or provider login is needed. Use a fresh directory for each run; omit `--baseline` for the first draft.

```sh
biner brief render --source PRODUCT_VISUAL_DESIGN_BRIEF.source \
  --output review-01 --json
biner brief validate --pdf PRODUCT_VISUAL_DESIGN_BRIEF.pdf \
  --baseline review-01/PRODUCT_VISUAL_DESIGN_BRIEF.pdf --output review-02 --json
```

- `render --source DIR` requires a static UTF-8 `index.html` that loads `style.css` with print rules. Use relative paths beneath `DIR` for CSS, PNG, JPEG, WebP, GIF, SVG, AVIF and licensed WOFF/WOFF2/OTF/TTF fonts. No hidden path components, symbolic links or hard-linked assets. Requests are limited to 32 MiB per file and 512 MiB total. Chrome or Chromium must be on PATH or Google Chrome in `/Applications`. Printing uses a temporary profile, no browser headers or footers, a temporary loopback origin, a restrictive script/resource policy and a non-forwarding proxy. Do not rely on scripts, remote assets, absolute paths or browser state. Use reviewed local inputs and trusted installed tools; these controls are not an OS isolation boundary.
- `validate --pdf PDF` reads an existing file without Chrome. Both commands use Poppler (`pdfinfo`, `pdftotext`, `pdftoppm` on PATH) and accept `--baseline PDF`. PDFs must be regular, non-symlink, unencrypted files of at most 256 MiB and 1–300 pages. The candidate needs extractable text. Limits: 1 MiB text and 16 MiB PNG per page, 1 GiB combined page evidence, 15 minutes overall, 120 seconds for Chrome and 45 seconds per Poppler invocation.
- `--output NEW_DIR` is required. Use an existing private parent outside the source tree. Existing destinations are refused. Rendering produces a candidate `PRODUCT_VISUAL_DESIGN_BRIEF.pdf`; neither command replaces the approved PDF. Both write `page-NNN.txt`, `page-NNN.png` (1600-pixel long edge), `contact-sheet.png` in reading order and `manifest.json` last. Keep this evidence private. Do not use partial output after a failure.

With `--json`, `PASS` (0) means only that technical evidence was produced. Check `result.pdf_sha256`, `page_count`, `pages_without_text`, `uniform_pages` and `visual_review_required`. With a baseline, `changed_pages` includes new or different pages by 1-based position, comparing raster pixels and extracted layout text; `removed_pages` lists trailing baseline positions. This is not semantic matching and can miss link, metadata, physical size and fine detail changes. `FAIL` (1) or `BLOCKED` (3) includes `failure.code` and `failure.message`. Fix the reported input, tool or destination problem before retrying.

Inspect the contact sheet first, then every page at readable zoom. Check artwork, missing or blocked assets, embedded fonts and images, links, contents, references and coverage independently. Correct defects in the editable source and recheck changed pages. No review, approval, replacement or handoff is automated. If unavailable, print a temporary candidate with an equivalent isolated local engine, extract text, render every page and assemble the contact sheet with equivalent local tools. Preserve the prior PDF and report any verification gaps.
