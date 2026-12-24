#!/usr/bin/env python3
"""Check the built documentation site in ``target/site``.

Fails (exit 1, one line per finding) when:

- an expected page is missing: the landing page, the not-found page, the API
  page, the rustdoc entry page;
- a local ``href``/``src`` in any HTML file does not resolve to a built file.
  The rustdoc tree is cargo's own output; a `--no-deps` build inlines doc
  text from dependencies whose relative links cannot resolve, so its pages
  are not link-checked. The generated ``rustdoc/index.html`` entry page is
  ours and is checked like any other page;
- an external ``<script>`` or stylesheet sneaks in — the site must not
  request another host.

External links in text stay allowed; only embedded resources are checked,
plus every local reference must exist. Run from anywhere:

    python3 site/check.py

The site directory defaults to ``target/site`` under the repository root and
can be overridden with ``FLAKERADAR_SITE_OUT``.
"""

import os
import sys
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import unquote, urlsplit

REPO = Path(__file__).resolve().parent.parent
OUT = Path(os.environ.get("FLAKERADAR_SITE_OUT", REPO / "target/site"))

# Pages the build owes us, relative to the output root. The API spec is
# fetched by the page's inline script from the root (`../openapi.json`
# against reference/http-api.html), so the HTML scan cannot see it; it is
# expected here to be checked the same way.
EXPECTED = [
    "index.html",
    # GitHub Pages answers a missing address with this file only.
    "404.html",
    "reference/http-api.html",
    "reference/tracker-plugin.html",
    "openapi.json",
    "tracker-plugin-v1.openapi.json",
    "redoc.standalone.js",
    "rustdoc/index.html",
]

# Attributes that load a resource or navigate; anything else is ignored.
LINK_ATTRS = {"href", "src"}


class Collector(HTMLParser):
    """The (tag, attribute, value) triples that reference anything."""

    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.refs = []

    def handle_starttag(self, tag, attrs):
        for name, value in attrs:
            if value and name in LINK_ATTRS:
                self.refs.append((tag, name, value))


def is_external(url: str) -> bool:
    """Whether ``url`` names another host (or no host at all, like ``data:``)."""
    parsed = urlsplit(url)
    return bool(parsed.scheme and parsed.scheme not in {"", "file"}) or url.startswith("//")


def local_target(out: Path, html_file: Path, url: str) -> Path | None:
    """The built file a local ``url`` must resolve to, or ``None``."""
    parsed = urlsplit(url)
    if parsed.scheme or parsed.netloc:
        return None
    path = unquote(parsed.path)
    if not path:
        return None
    target = (html_file.parent / path).resolve()
    try:
        target.relative_to(out.resolve())
    except ValueError:
        return None  # escapes the output tree; treated as external
    if target.is_dir():
        target = target / "index.html"
    return target


def check(out: Path) -> list[str]:
    """Every problem found in the build at ``out``, as human-readable lines."""
    problems = []
    for page in EXPECTED:
        if not (out / page).is_file():
            problems.append(f"missing page: {page}")

    for html_file in sorted(out.rglob("*.html")):
        # cargo's own pages are not checked; the generated entry page is
        # ours (the crate list), so its links are checked like any page.
        if "rustdoc" in html_file.relative_to(out).parts and (
            html_file != out / "rustdoc" / "index.html"
        ):
            continue
        collector = Collector()
        collector.feed(html_file.read_text(encoding="utf-8"))
        for tag, attr, url in collector.refs:
            if is_external(url):
                if tag in {"script", "link", "img", "iframe"}:
                    problems.append(
                        f"{html_file.relative_to(out)}: external {tag} {attr}: {url}"
                    )
                continue
            target = local_target(out, html_file, url)
            if target is not None and not target.exists():
                problems.append(
                    f"{html_file.relative_to(out)}: broken {tag} {attr}: {url}"
                )
    return problems


def main() -> int:
    out = OUT.resolve()
    if not out.is_dir():
        print(f"site output not found: {out}", file=sys.stderr)
        return 1
    problems = check(out)
    for problem in problems:
        print(problem, file=sys.stderr)
    if problems:
        print(f"site check failed: {len(problems)} problem(s)", file=sys.stderr)
        return 1
    print(f"site check passed: {out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
