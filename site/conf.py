# Sphinx configuration for the FlakeRadar documentation site.
#
# The sources are the repository's own Markdown: `index.md`, the `docs` symlink
# to `../docs`, and the generated pages under `../target/site-gen` (reached
# through the `generated` symlink, so build output never lives in the tracked
# tree). Build with:
#
#   uv run --locked sphinx-build -E -W --keep-going -b dirhtml site target/site
#
# `scripts/docs-site.sh` runs that together with the generators and the
# checks; CI calls the same script.

import os
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(Path(__file__).resolve().parent / "_ext"))

# The release version comes from the workspace manifest, the same single
# source the binary and the OpenAPI document use.
_RELEASE = next(
    line.split('"')[1]
    for line in (_REPO / "Cargo.toml").read_text(encoding="utf-8").splitlines()
    if line.startswith("version =")
)

project = "FlakeRadar"
# NOTICE names the project and its copyright holders, LICENSE is Apache-2.0.
# One footer line carries both, without restating personal names.
copyright = "FlakeRadar contributors. Documentation under the Apache License 2.0."
release = _RELEASE
version = _RELEASE

extensions = [
    "myst_parser",
    "sphinx_copybutton",
    "notfound.extension",
    # Our own: sends links that leave the site (ADRs, samples, source files)
    # to GitHub, and fails the build on a link target that does not exist.
    "repo_links",
    # Our own: syntax colours for both themes, chosen by the header's theme.
    "highlight",
    # Our own: table column widths, and no one-entry "On this page".
    "layout",
]

# No ```mermaid fence exists in the docs today, so no Mermaid extension is
# loaded: sphinxcontrib-mermaid pulls its runtime from jsDelivr, which the
# site must not request. When the first diagram lands, add the extension
# back with `mermaid_use_local` pointing at a vendored copy.

html_theme = "furo"

# The site is a GitHub Pages *project* page: everything lives under
# /flakeradar/. Relative links in the Markdown keep working there; the 404
# page needs the prefix because it cannot be relative.
notfound_urls_prefix = "/flakeradar/"
# The not-found page links the landing page with this: its `pathto` answers
# "#" there.
html_context = {"site_root": notfound_urls_prefix}

# MyST gives every heading an anchor, so both GitHub and the site resolve
# `#fragment` links the same way. `deflist` parses definition lists, which
# `site/index.md` uses; without it their colons leak into the text.
myst_heading_anchors = 4
myst_enable_extensions = ["deflist"]

# ADRs, agent guides, perf notes and research stay GitHub-only; the site
# links to them on GitHub through the `repo_links` extension. `runbooks/`
# is part of the site.
exclude_patterns = [
    "docs/adr/**",
    "docs/agents/**",
    "docs/research/**",
    "docs/perf/**",
    ".venv/**",
]

# Generated assets prepared by `_ext/generate.py`: the patched Redoc bundle
# and the OpenAPI document with the release version in place of `<version>`.
_STATIC = Path(
    os.environ.get("FLAKERADAR_SITE_STATIC", _REPO / "target/site-static")
)
html_extra_path = [str(_STATIC)]

# The site looks like the dashboard: templates for the header, CSS over Furo,
# and the fonts the dashboard uses, served from this site. The colour tokens
# and the favicon come from the dashboard's sources through generate.py.
_THEME = _REPO / "target/site-theme"
templates_path = ["_templates"]
html_static_path = ["_static", str(_THEME)]
html_favicon = str(_THEME / "favicon.svg")
html_css_files = ["flakeradar-tokens.css", "flakeradar-base.css", "flakeradar.css"]
# The header holds the brand and the search box, so the sidebar is the tree.
html_sidebars = {
    "**": [
        "sidebar/scroll-start.html",
        "sidebar/navigation.html",
        "sidebar/scroll-end.html",
    ]
}

html_title = "FlakeRadar documentation"

# `repo_links` resolves outside-the-site links against the checkout root.
repo_root = str(_REPO)

# The rustdoc copy lands in rustdoc/ next to the Sphinx output; no request
# ever leaves the host the site is served from.
