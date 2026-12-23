---
orphan: true
---

# Publishing the documentation site

The site at https://andrewthetechie.github.io/flakeradar/ publishes from the
`Publish documentation site` workflow (`.github/workflows/pages.yml`). This
page is the operator runbook for that workflow: switching Pages on, the first
publication, how releases publish, and how to take the site down again. The
build itself is `scripts/docs-site.sh`, described in
[CONTRIBUTING](../CONTRIBUTING.md).

## How publishing works

- A release tag `v[0-9]+.[0-9]+.[0-9]+` publishes that tag's sources. The
  links that leave the site (ADRs, samples, source files) point at the tag.
- `workflow_dispatch` publishes by hand. Use it for the first publication
  only.
- Pushes to `main` never publish. `main` holds unreleased features, so a
  push would show readers things no release ships.
- Pull requests build and check the site in the `Documentation site` CI job
  but never publish.

## 1. Switch GitHub Pages on

One-time, in the repository settings:

1. Open **Settings** > **Pages**.
2. Under **Source**, choose **GitHub Actions**. Do not pick "Deploy from a
   branch"; the workflow is the publisher.
3. Open **Settings** > **Environments** and select the `github-pages`
   environment that the first deployment creates.
4. Under **Deployment branches and tags**, the environment usually allows
   only the default branch. Add a tag rule: **Add deployment branch or tag
   rule** > **Tag** > pattern `v*`. Without it a release tag cannot deploy.

The repository is public, so the site serves to everyone with no extra
access setting.

## 2. Publish the first time, by hand

Do this right after the site merges to `main` and before any unreleased
feature merges. The release that carries the site (v0.5.0) is already cut,
so no tag build exists for it; a dispatch run from `main` fills the gap.
Wait any longer and `main` drifts from the release, and the first published
site would show unreleased work.

1. Open **Actions** > **Publish documentation site**.
2. Select **Run workflow**, branch `main`, **Run workflow**.
3. Wait for the green run, then open
   https://andrewthetechie.github.io/flakeradar/.

If the run fails with "GitHub Pages is not enabled", step 1 above is
missing; the error text names it.

## 3. How releases publish after that

Cutting a release stays exactly as it is: push the tag, `release.yml` does
its job. `pages.yml` triggers on the same tag in parallel, builds the site
from that tag and deploys it. The two workflows share no jobs and no
artifacts, so a site publish cannot break the release, and the release needs
no site setting. A failed site publish never blocks the release.

## 4. Add the check to the `main` ruleset

The `Documentation site` job is required for pull requests, so a docs change
that breaks the build cannot merge. Add it to the ruleset the same way the
other checks are listed:

1. Open the repository **Settings** > **Rules** > **Rulesets** and select
   the ruleset for `main` (named `main: CI gate`).
2. Under **Require status checks to pass**, **Add checks** and choose
   `Documentation site`.
3. Save.

## 5. A custom domain, later

If the site moves off the `github.io` address:

1. Set the DNS records as GitHub documents for a project page (a `CNAME`
   pointing at `andrewthetechie.github.io`).
2. Open **Settings** > **Pages** and enter the domain under **Custom
   domain**. GitHub commits the `CNAME` file to the Pages deployment, not to
   this repository.
3. Keep **Enforce HTTPS** on.

The build needs no change: every link is relative, and the 404 page prefix
is the only absolute path; update `notfound_urls_prefix` in `site/conf.py`
when the path is no longer `/flakeradar/`.

## 6. Take the site down

1. Open **Settings** > **Pages** and switch **Source** back to **Deploy
   from a branch** or remove the source. The site serves 404 from then on.
   `pages.yml` runs still build, but the deploy step fails; that is expected
   while Pages is off, and re-enabling **GitHub Actions** as the source
   restores the latest build on the next tag or dispatch.
2. To stop building entirely, delete `.github/workflows/pages.yml` in a PR.
   The CI job in `ci.yml` keeps checking the site, so it stays mergeable.
