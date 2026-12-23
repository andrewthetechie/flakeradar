---
orphan: true
---

# Publishing the documentation site

The site at https://andrewthetechie.github.io/flakeradar/ publishes from the
`Publish documentation site` workflow (`.github/workflows/pages.yml`). This
page is the operator runbook for that workflow. It covers switching Pages
on, the first publication, how releases publish, and how to take the site
down again. The build itself is `scripts/docs-site.sh`, described in
[CONTRIBUTING](../CONTRIBUTING.md).

## How publishing works

- A release tag `v[0-9]+.[0-9]+.[0-9]+` publishes that tag's sources. The
  links that leave the site (ADRs, samples, source files) point at the tag.
- `workflow_dispatch` publishes by hand, from the branch or tag you choose
  in the **Use workflow from** dropdown. Use it for the first publication
  and to re-publish a release whose run failed.
- Pushes to `main` never publish. `main` holds unreleased features, so a
  push would show readers things no release ships.
- Pull requests build and check the site in the `Documentation site` CI job
  but never publish.

The workflow has two jobs. `build` checks Pages is on, builds and checks
the site, and uploads the artifact. It has read-only permissions. `deploy`
holds the publishing permissions (`pages: write`, `id-token: write`), runs
nothing but `actions/deploy-pages`, and needs the `github-pages`
environment. Code from crates and PyPI never runs with the publishing
permissions.

## Where the look comes from

The site uses the colours, fonts and favicon of the dashboard.

- The build reads the two theme blocks of `frontend/src/styles.css` and the
  favicon of `frontend/index.html`. To change a colour, change it there. The
  build stops and names the token if a theme lacks one that the site needs.
- The fonts are copies in `site/_static/fonts/`. If the dashboard changes its
  fonts, replace these files and the `@font-face` rules in
  `site/_static/flakeradar-base.css`.
- The header is in `site/_templates/page.html`. The API page and the rustdoc
  entry page get a copy of it from `site/_ext/generate.py`. Change both.
- `site/_ext/layout.py` shows a table as a list when a text cell is long, and
  on a phone when it has text or wide cells. The thresholds are at the top of
  the file.
- The API page styles some Redoc elements by their structure. After a Redoc
  update, open the API page in both themes.

## 1. Switch GitHub Pages on

One-time, in the repository settings:

1. Open **Settings** > **Pages**.
2. Under **Build and deployment**, under **Source**, select
   **GitHub Actions**. Do not pick "Deploy from a branch". The workflow is
   the publisher. (The steps GitHub documents for this switch:
   [Configuring a publishing source][publishing-source].)

Then allow release tags to deploy. The workflow's deploy job references a
deployment environment named `github-pages`. GitHub
[creates that environment automatically][environment-created] the first
time a workflow run references it. GitHub also recommends a protection rule
that limits what may deploy to it. Two cases:

- **If `github-pages` already appears** under **Settings** > **Environments**
  (for example because a Pages build ran before), open it and check its
  rules. Under **Deployment branches and tags** (called **Deployment
  branches** in the dropdown), choose **Selected branches and tags**. Then
  **Add deployment branch or tag rule**: in the **Ref type** dropdown choose
  **Tag**, enter the name pattern `v*`, and **Add rule**. Leave the existing
  default-branch rule in place: it lets a dispatch run from `main` publish.
- **If it is not in the list**, that is normal. It appears with the first
  deployment run. Run step 2 below once, then come back and add the `v*` tag
  rule as above.

GitHub documents the environment and its branch and tag rules under
[Managing environments for deployment][environments].

[publishing-source]: https://docs.github.com/en/pages/getting-started-with-github-pages/configuring-a-publishing-source-for-your-github-pages-site
[environment-created]: https://docs.github.com/en/pages/getting-started-with-github-pages/configuring-a-publishing-source-for-your-github-pages-site#creating-a-custom-github-actions-workflow-to-publish-your-site
[environments]: https://docs.github.com/en/actions/how-tos/deploy/configure-and-manage-deployments/manage-environments
[unpublishing]: https://docs.github.com/en/pages/getting-started-with-github-pages/unpublishing-a-github-pages-site

## 2. Publish the first time, by hand

The site merges to `main` after v0.5.0 was cut. That release does not
contain the site, so no tag build exists for it, and a dispatch run from
`main` publishes it. Do this right after the merge and before any unreleased
feature merges. Wait any longer and `main` drifts from the last release.
The first published site would then show unreleased work.

1. Open **Actions** > **Publish documentation site**.
2. Select **Run workflow**. Leave **Use workflow from** on `main`.
   **Run workflow**.
3. Wait for the green run, then open
   https://andrewthetechie.github.io/flakeradar/.
4. Add the `v*` tag rule to the `github-pages` environment (step 1 above),
  if the environment was not there before.

If the run fails with "GitHub Pages is not enabled", the switch in step 1
is missing. The error text names it.

## 3. How releases publish after that

Cutting a release stays exactly as it is. Push the tag and `release.yml`
does its job. `pages.yml` triggers on the same tag in parallel, builds the
site from that tag and deploys it. The two workflows share no jobs and no
artifacts, so a site publish cannot break the release. The release needs no
site setting. A failed site publish never blocks the release.

If a tag's publish run fails, fix the cause first. A missing `v*` tag rule
is the likely one. Then re-publish that release by hand: **Actions** >
**Publish documentation site** > **Run workflow**, and set **Use workflow
from** to the release tag, not `main`. The tag holds the released sources.
A dispatch run from `main` would publish whatever `main` holds now.
That includes features no release ships.

## 4. Add the check to the `main` ruleset

The `Documentation site` job is required for pull requests, so a docs change
that breaks the build cannot merge. Add it to the ruleset the same way the
other checks are listed:

1. Open the repository **Settings** > **Rules** > **Rulesets**. Select the
   ruleset for `main` (named `main: CI gate`).
2. Under **Require status checks to pass**, **Add checks**. Choose
   `Documentation site`.
3. Save.

## 5. A custom domain, later

If the site moves off the `github.io` address:

1. Set the DNS records as GitHub documents for a project page. A `CNAME`
   points at `andrewthetechie.github.io`.
2. Open **Settings** > **Pages**. Enter the domain under **Custom domain**.
   GitHub writes the `CNAME` file to the Pages deployment, not to this
   repository.
3. Keep **Enforce HTTPS** on.

The build needs no change. Every link is relative. The 404 page prefix is
the only absolute path. Update `notfound_urls_prefix` in `site/conf.py` when
the path is no longer `/flakeradar/`.

## 6. Take the site down

1. Open **Settings** > **Pages**. Under **GitHub Pages**, next to the
   **Your site is live at** message, open the **⋯** (kebab) menu and select
   **Unpublish site**. The deployment is removed and the site serves 404 from
   then on. (The steps GitHub documents:
   [Unpublishing a GitHub Pages site][unpublishing].)
   `pages.yml` runs still build, but the deploy step fails. That is expected
   while the site is unpublished. A successful run publishes again: trigger
   the workflow from the tag or branch the site should show.
2. To stop building entirely, delete `.github/workflows/pages.yml` in a PR.
   The CI job in `ci.yml` keeps checking the site, so it stays mergeable.
