# Reference library

The library keeps design inspiration separate from production assets. The project library starts in local-only mode. `list`, `add`, `select`, `pin` and `preview` stay offline. A capture date or source note does not prove somebody inspected an image.

## Shared gallery

In 0.31.0+, press **G** in the terminal guide or browse the public R2 catalog with curl 8.4+. Readers need no account or storage setup. `refs gallery` fetches metadata; `--thumbnail` fetches a verified thumbnail into temporary storage outside the project. No project files are uploaded.

In 0.32.0+, highlighting an image in a direct Ghostty or Kitty session downloads and verifies its original in memory. The terminal preview fits within 2,560 pixels per side. Press **P** for full screen and **Esc** to return. Other terminals use the thumbnail with character rendering. Previewing never imports a reference or changes a pin.

```sh
biner refs gallery --search bloom
biner refs gallery --category app-ui --json
biner refs gallery --thumbnail app-ui-1@1
biner refs collect --sprint visual --pick app-icon=app-icon-1@1 \
  --pick app-ui=app-ui-1@1 --pick app-ui=app-ui-2@1
```

Use the actual active sprint ID and declared surfaces, or omit `--sprint` for project-wide choices. A batch supports up to 32 picks and 64 MiB of originals. The first pick per surface is primary. Only chosen originals are saved in the project library; collection also generates thumbnails, selects and pins the verified versions in `docs/design/REFERENCES.json`. Review the affected surfaces before `--replace`: it replaces their full sets, not unrelated pins. Inspect those images before describing them.

The public catalog is at `https://biner.binerlabs.com/biner-gallery/v1/index.json`. `BINER_GALLERY_URL` overrides the HTTPS base directory, without `index.json`. For offline use set `BINER_GALLERY_URL=''` for the session to choose the ten bundled originals instead. A remote error never silently switches catalogs.

**Publishing is separate.** Use a dedicated public bucket, never the private project catalog bucket. With an explicitly approved target and the S3 write credentials below, `biner refs publish-gallery --samples` publishes only the original Biner studies under `biner-gallery/v1`. Alternatively `biner refs publish-gallery ID@VERSION ...` publishes the exact local images, IDs, categories and generated thumbnails. Verify redistribution rights and embedded image metadata first. Public object access applies to the whole bucket. Immutable content conflicts stop publication. `biner refs publish-gallery --samples --export gallery-export` instead creates a new project-relative directory for manual upload, without credentials or network. Upload the two image folders first and `index.json` last; never overwrite an existing index without reconciling it.

## Import and browse offline

```sh
biner refs add ./research/checkout --category mobile-ui --collection 'Checkout studies' \
  --tag checkout --tag recovery --captured 2026-02-04 \
  --source 'Owner research archive' --provenance 'Authorized research copy' \
  --characteristics 'One clear primary action; visible recovery link' \
  --adaptation 'Use the hierarchy, not the artwork or layout'
biner refs list --collection 'Checkout studies' --category mobile-ui --tag recovery
biner refs list --search 'primary action' --json
```

`add` accepts one file or recursively imports a directory, skipping hidden entries. It decodes PNG, JPEG and WebP without trusting file extensions. A batch may report both successes and failures. Limits are 256 image candidates, 4,096 visible files and directories, 16 directory levels, 20 MiB per input, 8,192 pixels per side and 24 megapixels. Duplicate bytes reuse their existing ID and version; the original metadata stays unchanged. For revised content, import one file with `biner refs add corrected.png --category mobile-ui --id ID`. The old version and its bytes stay available. Supply a capture date only if you know it. A missing date is recorded as unknown, not replaced with the import date.

Built-in categories are `mobile-ui`, `desktop-ui`, `web-app`, `landing-page`, `onboarding`, `paywall`, `app-icon`, `app-store-screenshots`, `illustrations`, `3d-artwork`, `marketing-creative` and `email`. Custom category IDs use ASCII letters, digits, `-` or `_`. Collections and tags are owner-defined. `--collection`, `--category` and `--tag` filter by exact name, case-insensitively; `--search` matches text including provenance and adaptation notes. The `list` location check is not a fingerprint check; use `preview` or offline `sync` to verify the content.

## Select, view and pin a surface

Substitute IDs from `refs list`; add `@VERSION` to choose an exact catalog version. With no version the command resolves the latest at the time of selection, then saves the exact version.

```sh
biner refs select app-ui ID@1 --use 'Use as the primary hierarchy reference'
biner refs select app-ui OTHER_ID@1 --role optional --use 'Compare recovery controls'
biner refs preview --surface app-ui
biner refs preview --surface app-ui --open
biner refs pin app-ui
biner refs list --surface app-ui --json
```

In the local library, **P** and `preview --open` open a static contact sheet in the OS default viewer. Click a thumbnail to open its local original. The sheet lives in a `biner-reference-gallery-*` directory under the OS temporary directory, references only local files, and runs no service. Its local metadata remains until you or the OS remove that temporary directory. Plain `preview` lists verified root-relative paths and does not open a viewer or write project files. Preview and sync without explicit IDs use the active task's surfaces when available; `--surface` targets one surface directly. You can always open exact IDs explicitly: `biner refs preview ID@1 --open`.

Selecting another primary replaces only the draft selection. Use `refs select SURFACE ID --remove` to remove a choice from the draft. Existing pins stay unchanged until you review the new selection and run `biner refs pin SURFACE --replace`. Inspect the resulting `docs/design/REFERENCES.json` diff before approving a design change. OMP resolves exact content and ignores pins for unrelated surfaces. If it cannot verify a relevant image, it does not treat the brand name, provenance or thumbnail as inspected evidence.

## Use a private R2 catalog

Only use a pre-existing private Cloudflare R2 bucket and an independently authorized bucket-scoped token. R2 sync requires curl 8.4 or newer. Configure these through your shell's secret manager or an untracked credential setup; never put token values, credentials or signed URLs in reference metadata or committed docs:

| Environment variable | Value |
| --- | --- |
| `BINER_R2_ENDPOINT` | The HTTPS R2 S3 API origin, `https://<account-id>.r2.cloudflarestorage.com` (or the account's jurisdiction endpoint), without bucket or path |
| `BINER_R2_BUCKET` | Your private R2 bucket name |
| `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` | The bucket-scoped S3 API credential pair |
| `AWS_SESSION_TOKEN` | Session token only if applicable to your credentials |

Use read-only credentials to pull. Use explicitly approved object write permissions for `--upload`. The adapter uses S3-compatible HTTPS requests signed with AWS SigV4 in region `auto`; HTTP is accepted only for an isolated loopback test endpoint. Requests do not follow redirects. Biner does not create, expose, delete or provision a bucket.

```sh
biner refs storage r2 --prefix team/design       # plan only, no network
biner refs storage r2 --prefix team/design --execute
biner refs sync                                  # refresh metadata, fetch scoped selections/pins
biner refs sync ID@1                             # download just this version if needed
biner refs sync --offline ID@1                   # fingerprint check, no network
biner refs sync ID@1 --upload                    # explicitly publish this version
biner refs storage local                         # plan the return to local storage
biner refs storage local --execute
```

Storage changes preserve original images, current pins and cached files. Changing mode or prefix never transfers them. The default R2 prefix is `biner-references/v1`; teams sharing a catalog must use the same bucket and prefix. An unqualified `sync --upload` targets only scoped selections and pins, and refuses to act if there are none. Use explicit exact IDs if you intend to publish only part of a selection. Check provenance and distribution permission first.

Remote images are keyed by content fingerprint and created conditionally; an existing object is verified rather than overwritten. The catalog is updated with an ETag precondition. If the catalog changes during your upload, rerun sync to merge and reuse already transferred immutable objects. If two copies independently created different content for the same ID and version, Biner stops instead of choosing a winner. Preserve both originals; use an alternate prefix or reconcile the project catalogs and publish the intended content as a new version.

## Recover missing or corrupt content

- Restore the exact local bytes by re-importing the original, or use `biner refs sync ID@VERSION` in R2 mode. Sync reuses a verified local original or cache entry. It replaces a corrupt **cache** only after verifying the remote bytes, size, format and dimensions, and never overwrites a local original. Move a conflicting local file aside yourself after inspection before retrying the exact import.
- If the R2 object is missing and an authorized publisher has the verified original, they can run `biner refs sync ID@VERSION --upload` to restore the immutable object. Rerun download from the consuming project.
- If no original is available, either select an inspected replacement and run `biner refs pin SURFACE --replace`, or record the missing version: `biner refs pin SURFACE --unavailable ID@VERSION --reason 'Original no longer accessible'`. Unavailable pins remain in the review record and block use for that surface. Restore the bytes and re-pin with `--replace` to clear the status.
- Valid cached content remains usable without R2 access. If the provider is unreachable, `refs preview` and `refs sync --offline` perform local checks without reading credentials.

## Files and JSON

Biner writes an ignore file inside `docs/design/references/` to exclude originals, thumbnails, catalog, selections and cache from Git by default. It does not untrack existing files. `docs/design/REFERENCES.json` is outside that ignored directory so pin decisions can be reviewed. It can contain private provenance and object identifiers; review it before committing or sharing it. Preserve private files through an approved backup or a private catalog, not by force-adding the collection.

- `docs/design/references/library.json`: `{schema: 1, storage: "local" | "r2", prefix, selections}`. Selections contain `id`, positive `version`, `surface`, `role` (`primary` or `optional`) and `use`.
- `docs/design/references/catalog.json` and the private R2 `<prefix>/catalog.json`: `{schema: 1, entries}`. An entry adds `collection`, `category`, `tags`, `source`, `captured` (date or `null`), `provenance`, `characteristics`, `adaptation`, `fingerprint` (SHA-256), `format`, `width`, `height` and `bytes` to an `id` and `version`. Catalog JSON is bounded to 1 MiB.
- `docs/design/REFERENCES.json`: `{schema: 1, pins}`. Each pin records its selection, image category and format, fingerprint, source, provenance, capture date, an exact root-relative `path`, `object_key` (logical private path relative to the configured R2 prefix, or `null`) and `unavailable` (reason or `null`). The effective path returned to OMP may be a different verified local copy of those same pinned bytes.

Every reference command supports `--project DIR` and `--json`. An image-level partial failure has `failed: true` and exit 1; a blocked operation such as denied catalog access or an unapproved replacement exits 3. Inspect `errors`, `unavailable` or `blockers` in the JSON result before retrying.
