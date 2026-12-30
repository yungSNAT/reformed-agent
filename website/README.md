# Reformed Agent documentation

Use Node.js 26 to match the [Docs workflow](../.github/workflows/docs.yml).
The minimum version is 22.12.0. For a sparse checkout, include the
[shared HTML adapter](../plugins/platforms/photon/sidecar/domutils-compat/).
It lives with Photon so the sidecar can install on its own. Both packages
use it for older HTML selectors. Update both lockfiles together and run
the site and [sidecar tests](../plugins/platforms/photon/sidecar/metadata.test.mjs)
when changing it.

Docusaurus loads its HTML minifier through [html-minifier-compat](html-minifier-compat/),
because `html-minifier-terser` has security faults with no fixed release. Remove the adapter
when Docusaurus uses a maintained minifier itself.

From `website/`, install the locked dependencies and start the local site.

```sh
npm ci --ignore-scripts --no-audit --no-fund
npm start
```

Run `npm run typecheck` to check the site configuration, then `npm run build`
to check links and anchors and write the site to `build/`. Preview that build
with `npm run serve`. The prebuild script copies the installers from
[scripts](../scripts/) and writes their SHA-256 checksums. It also copies
[llms.txt](../llms.txt), so edit that file and not the copy in `static/`.

## Check story filters

The production build tests filter selection, resets and the selected palette. It excludes
the gallery and the interactive check. To test both themes in a browser, copy
`tests/story-filters.mdx` into `docs/guides/` and run `npm start`. Open
`/reformed-agent/guides/story-filters` and select **Check filters** in each theme. The
check selects and resets both filters, then verifies the pressed state
and rendered colours. Tab through the selected filters to check the focus
outline. Remove the copy afterwards. The production build excludes it.

## Update a skill page

Edit the source `SKILL.md` under [skills](../skills/) or
[optional-skills](../optional-skills/). From the repository root, regenerate
the pages, catalogues and sidebar, then review the diff.

```sh
cargo run --locked -p hermes-parity-tools -- generate-skill-docs
git diff -- website
```

The separate `check:skills-index` command needs a local
`static/api/skills-index.json`. The Docs workflow leaves the Skills Hub out
of the published site.

## Publish

Pull requests that touch the workflow’s paths build the site for review.
A matching push to `main` or a manual run of the Docs workflow on `main`
deploys the successful build to GitHub Pages.
