## Releases

- A merge into `main` is not a release. Do not create a tag or GitHub Release just because a PR was merged.
- For every new CLI release, use `gh release create` to publish release notes and tag the exact release commit with `--target <commit-sha>`. Name the tag `v<version>` using the package version in `biner-cli/Cargo.toml` at that commit (for example, `v0.9.0`).
