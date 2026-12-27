# Bundled interface catalogues

These 17 files are upstream's `locales/<lang>.yaml`, copied from `NousResearch/hermes-agent` tag `v1.0.3` (commit `0d1146454c1f98757ec420f14ab480c29dc8367e`). Upstream releases them under the MIT licence, copyright Nous Research; see `UPSTREAM_ATTRIBUTION.md` and `NOTICE` at the repository root. The tip `t067` is removed from each file, because it recommends a skill source that Reformed Agent does not use. Remove it again after copying a newer release.

`src/i18n.rs` embeds them at build time. Do not edit them here: copy a newer upstream release over them whole and update the tag and commit above. A text that Reformed Agent needs in its own words belongs in Rust, not in these files.

Upstream's `locales/<lang>.tui.yaml` and `locales/_keys.*.json` serve its TypeScript terminal and desktop interfaces and are not carried.
