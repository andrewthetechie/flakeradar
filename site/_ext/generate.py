#!/usr/bin/env python3
"""Generate the site's reference pages and assets before the Sphinx build.

Runs from the repository root and writes only under ``target/``:

- ``target/site-gen/http-api-endpoints.md`` — one row per OpenAPI operation
  (method, path, summary, caller), so the site search indexes the API.
- ``target/site-gen/reference/mcp-tools.md`` — one section per MCP tool from
  the recorded ``tools/list`` answer.
- ``target/site-gen/reference/cli.md`` — the CLI help from the recorded
  snapshot, kept true by a Rust test.
- ``target/site-static/`` — the Redoc bundle with its CDN logo removed, the
  OpenAPI document with the release version in place of ``<version>``, and the
  tracker plugin contract with its Redoc page. Sphinx copies this directory
  into the output root, so ``reference/http-api.html``, ``../openapi.json``,
  ``reference/tracker-plugin.html`` and ``../tracker-plugin-v1.openapi.json``
  load with relative links that also work under the ``/flakeradar/``
  project-page prefix. ``rustdoc-index.html`` (in ``target/site-gen/``) is
  copied to ``rustdoc/index.html`` by the build script as the rustdoc entry
  page.

The pages are MyST; the Sphinx source tree reaches them through the
``site/generated`` and ``site/reference/generated`` symlinks.

- ``target/site-theme/`` — the dashboard's colour tokens and favicon, read
  from ``frontend/src/styles.css`` and ``frontend/index.html``, so the site
  has no copy of either. Sphinx takes it as a static directory.

Run ``python3 site/_ext/generate.py --check`` in CI to fail when a committed
input changed without a rebuild, or plain to write the files.
"""

import argparse
import json
import os
import re
import shutil
import sys
import urllib.parse
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent.parent
GEN = REPO / "target/site-gen"
STATIC = REPO / "target/site-static"
THEME = REPO / "target/site-theme"

STYLES = REPO / "frontend/src/styles.css"
DASHBOARD_HTML = REPO / "frontend/index.html"

# The colour tokens the site's CSS and the API page use. Both theme blocks of
# the dashboard stylesheet must define each one.
NEEDED_TOKENS = (
    "page",
    "surface",
    "surface-2",
    "line",
    "baseline",
    "text",
    "text-2",
    "muted",
    "signal",
    "link",
    "status-good",
    "status-critical",
    "scrim",
)

OPENAPI = REPO / "frontend/openapi.json"
PLUGIN_OPENAPI = REPO / "docs/tracker-plugin-v1.openapi.json"
MCP_TOOLS = REPO / "crates/flakeradar/tests/fixtures/mcp-tools-list.json"
CLI_HELP = REPO / "crates/flakeradar/tests/fixtures/cli/help.txt"
REDOC_BUNDLE = REPO / "crates/flakeradar/assets/redoc.standalone.js"
CARGO_TOML = REPO / "Cargo.toml"

# The Redoc bundle fetches its branding logo from this fixed CDN URL; the
# documentation site must not request another host, so the bundle gets a
# same-length-free replacement (an inline data URI is not needed; an empty
# SVG data URI keeps the image element valid).
CDN_LOGO = "https://cdn.redoc.ly/redoc/logo-mini.svg"
EMPTY_LOGO = "data:image/gif;base64,R0lGODlhAQABAAAAACw="

# The workspace crates rustdoc documents, in dependency order.
CRATES = ["flakeradar", "flakeradar_core", "flakeradar_db", "flakeradar_test_support"]


def source_ref() -> str:
    """The ref that links to sources point at.

    The workflow sets ``SITE_SOURCE_REF`` to the tag or branch it builds;
    ``GITHUB_SHA`` covers CI builds that set neither, and a local build links
    to ``main``.
    """
    return (
        os.environ.get("SITE_SOURCE_REF")
        or os.environ.get("GITHUB_SHA")
        or "main"
    )


def release_version() -> str:
    """The workspace version from ``Cargo.toml``."""
    for line in CARGO_TOML.read_text(encoding="utf-8").splitlines():
        if line.startswith("version ="):
            return line.split('"')[1]
    raise ValueError("Cargo.toml has no [workspace.package] version line")


def caller_of(operation: dict) -> str:
    """Who may call an operation, from its OpenAPI ``security`` or summary."""
    security = operation.get("security")
    if security:
        names = sorted({scheme for group in security for scheme in group})
        return ", ".join(names)
    return ""


def http_api_endpoints(openapi: dict, version: str) -> str:
    """The Markdown page listing every OpenAPI operation, for site search."""
    lines = [
        "# HTTP API endpoints",
        "",
        "Generated from the OpenAPI document the server serves. The rendered",
        "reference with request and response schemas lives on the interactive",
        '<a href="../http-api.html">API page</a>.',
        "",
        "| Method | Path | Summary | Caller |",
        "|---|---|---|---|",
    ]
    for path, methods in sorted(openapi["paths"].items()):
        for method, operation in sorted(methods.items()):
            summary = (operation.get("summary") or "").replace("|", "\\|")
            lines.append(
                f"| {method.upper()} | `{path}` | {summary} "
                f"| {caller_of(operation)} |"
            )
    lines += [
        "",
        f"OpenAPI `{openapi.get('openapi', '?')}`, FlakeRadar {version}.",
        "",
    ]
    return "\n".join(lines)


def mcp_tools_page(tools: list, version: str) -> str:
    """One MyST section per MCP tool, from the recorded ``tools/list`` answer."""
    lines = [
        "# MCP tools",
        "",
        "Generated from the recorded `tools/list` answer the server gives an",
        "MCP client. Each tool is one section; schemas stay in the recorded",
        "JSON, linked from the repository.",
        "",
    ]
    for tool in sorted(tools, key=lambda item: item["name"]):
        title = tool.get("title") or tool["name"]
        lines += [
            f"## {title}",
            "",
            f"`{tool['name']}`",
            "",
            tool.get("description", ""),
            "",
        ]
    lines += [f"FlakeRadar {version}.", ""]
    return "\n".join(lines)


def cli_page(help_text: str, version: str) -> str:
    """The CLI help inside a literal MyST block."""
    fence = "````text"
    return "\n".join(
        [
            "# Command line",
            "",
            "The one binary serves, checks its own health and administers",
            "Users. Generated from a recorded `--help` snapshot, kept true by a",
            "Rust test in `crates/flakeradar/tests/cli_help.rs`.",
            "",
            fence,
            help_text.rstrip("\n"),
            "````",
            "",
            f"FlakeRadar {version}.",
            "",
        ]
    )


def read_tokens(css: str) -> dict[str, dict[str, str]]:
    """The ``dark`` and ``light`` custom properties of the dashboard stylesheet.

    Raises ``ValueError`` when a theme block or a token in ``NEEDED_TOKENS`` is
    missing.
    """
    themes = {}
    css = re.sub(r"/\*.*?\*/", "", css, flags=re.DOTALL)
    for selector, body in re.findall(r"([^{};]+)\{([^{}]*)\}", css):
        for theme in ("dark", "light"):
            if f':root[data-theme="{theme}"]' in [p.strip() for p in selector.split(",")]:
                themes[theme] = {
                    name: value.strip()
                    for name, value in re.findall(r"--([\w-]+)\s*:\s*([^;]+);", body)
                }
    for theme in ("dark", "light"):
        if theme not in themes:
            raise ValueError(
                f'frontend/src/styles.css has no :root[data-theme="{theme}"] '
                "block; the documentation site reads its colours from it"
            )
        missing = [name for name in NEEDED_TOKENS if name not in themes[theme]]
        if missing:
            names = ", ".join(f"--{name}" for name in missing)
            raise ValueError(
                f"frontend/src/styles.css: the {theme} theme lacks {names}; "
                "the documentation site needs it"
            )
    return themes


def tokens_css(themes: dict[str, dict[str, str]]) -> str:
    """The site's CSS variables: dark by default, light on request and in print."""

    def block(selector: str, theme: str) -> str:
        lines = [f"  color-scheme: {theme};"]
        lines += [f"  --{name}: {value};" for name, value in themes[theme].items()]
        return "\n".join([f"{selector} {{", *lines, "}"])

    return "\n".join(
        [
            "/* Generated from frontend/src/styles.css by site/_ext/generate.py. */",
            block(":root", "dark"),
            block(':root[data-theme="light"]', "light"),
            "@media print {",
            block(':root, :root[data-theme="dark"]', "light"),
            "}",
            "",
        ]
    )


def favicon_svg(index_html: str) -> str:
    """The dashboard's favicon, decoded from the data URI in its ``index.html``."""
    match = re.search(r'rel="icon"\s+href="data:image/svg\+xml,([^"]+)"', index_html)
    if not match:
        raise ValueError("frontend/index.html no longer has an inline SVG favicon")
    return urllib.parse.unquote(match.group(1)) + "\n"


# The same mark, theme button and GitHub link as the header the Sphinx pages
# get from site/_templates/page.html.
_PAGE_HEADER = """<div class="fr-bar">
      <div class="fr-header" role="banner">
        <a class="fr-brand" href="../">
          <svg width="22" height="22" viewBox="0 0 16 16" aria-hidden="true">
            <circle cx="8" cy="8" r="6.5" fill="none" stroke="currentColor" stroke-width="1.25" opacity="0.45"/>
            <circle cx="8" cy="8" r="3.75" fill="none" stroke="currentColor" stroke-width="1.25" opacity="0.7"/>
            <circle cx="8" cy="8" r="1.6" fill="currentColor"/>
          </svg>
          <span>FlakeRadar</span>
        </a>
        <a class="fr-sub" href="../">documentation</a>
        <span class="fr-spacer"></span>
        <button type="button" class="fr-btn fr-icon" data-fr-theme aria-label="Switch theme">
          <svg class="fr-sun" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" aria-hidden="true"><circle cx="8" cy="8" r="3"/><path d="M8 1v1.5M8 13.5V15M1 8h1.5M13.5 8H15M3 3l1 1M12 12l1 1M3 13l1-1M12 4l1-1"/></svg>
          <svg class="fr-moon" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linejoin="round" aria-hidden="true"><path d="M13.5 9.5A5.5 5.5 0 0 1 6.5 2.5a5.5 5.5 0 1 0 7 7Z"/></svg>
        </button>
        <a class="fr-btn" href="https://github.com/andrewthetechie/flakeradar">GitHub</a>
      </div>
    </div>"""


def _page_head(title: str) -> str:
    """The head of a hand-written page one directory below the site root."""
    return f"""<head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <title>{title}</title>
    <link rel="icon" href="../_static/favicon.svg" />
    <link rel="stylesheet" href="../_static/flakeradar-tokens.css" />
    <link rel="stylesheet" href="../_static/flakeradar-base.css" />
    <script src="../_static/flakeradar-theme.js"></script>
  </head>"""


def redoc_page(
    title: str, spec: str, noscript: str, themes: dict[str, dict[str, str]]
) -> str:
    """A static Redoc page whose resources are relative and same-site."""
    tokens = json.dumps(themes, sort_keys=True).replace("<", "\\u003c")
    init = _REDOC_INIT.replace('"../openapi.json"', json.dumps(spec))
    return f"""<!DOCTYPE html>
<html lang="en" class="no-js">
  {_page_head(title)}
  <body class="fr-api">
    {_PAGE_HEADER}
    <noscript>
      <p class="fr-page">This page needs JavaScript.
        {noscript}</p>
    </noscript>
    <div id="redoc-container"></div>
    <script src="../redoc.standalone.js"></script>
    <script>
      const TOKENS = {tokens};
      {init}
    </script>
  </body>
</html>
"""


def http_api_page(themes: dict[str, dict[str, str]]) -> str:
    """The static Redoc page for the server HTTP API."""
    return redoc_page(
        "FlakeRadar HTTP API",
        "../openapi.json",
        '<a href="http-api-endpoints/">Read the endpoint list instead.</a>',
        themes,
    )


def tracker_plugin_page(themes: dict[str, dict[str, str]]) -> str:
    """The static Redoc page for the Tracker plugin contract."""
    return redoc_page(
        "FlakeRadar Tracker plugin API",
        "../tracker-plugin-v1.openapi.json",
        '<a href="../tracker-plugin-v1.openapi.json">Open the plugin contract JSON instead.</a>',
        themes,
    )


_REDOC_INIT = """// Redoc computes shades from these colours, so it gets the token
      // values themselves, not CSS variables.
      const t = TOKENS[document.documentElement.dataset.theme];
      const sans = '"IBM Plex Sans Variable", system-ui, sans-serif';
      const mono = '"IBM Plex Mono", ui-monospace, monospace';
      const answer = (color) =>
        ({ color: color, backgroundColor: t["surface-2"], tabTextColor: color });
      const theme = {
        colors: {
          primary: { main: t.link },
          success: { main: t["status-good"] },
          warning: { main: t.signal },
          error: { main: t["status-critical"] },
          gray: { 50: t["surface-2"], 100: t.line },
          text: { primary: t.text, secondary: t["text-2"] },
          border: { dark: t.line, light: t.line },
          responses: {
            success: answer(t["status-good"]), error: answer(t["status-critical"]),
            redirect: answer(t.signal), info: answer(t.link)
          },
          http: {
            get: t.link, post: t["status-good"], put: t.signal, patch: t.signal,
            delete: t["status-critical"], options: t.muted, head: t.muted,
            basic: t.muted, link: t.link
          }
        },
        schema: {
          linesColor: t.baseline, typeNameColor: t["text-2"], typeTitleColor: t.muted,
          requireLabelColor: t["status-critical"], nestedBackground: t.page,
          arrow: { color: t.muted }
        },
        typography: {
          fontSize: "14px", fontFamily: sans, smoothing: "antialiased",
          headings: { fontFamily: sans, fontWeight: "600" },
          code: {
            fontSize: "13px", fontFamily: mono, color: t.text,
            backgroundColor: t["surface-2"], wrap: true
          },
          links: { color: t.link, visited: t.link, hover: t.link }
        },
        sidebar: {
          backgroundColor: t.page, textColor: t["text-2"], activeTextColor: t.text,
          groupItems: { textTransform: "none" }, level1Items: { textTransform: "none" },
          arrow: { color: t.muted }
        },
        rightPanel: { backgroundColor: t.surface, textColor: t.text },
        codeBlock: { backgroundColor: t.page },
        fab: { backgroundColor: t.surface, color: t.text }
      };
      // Redoc takes its theme once, so a theme change reloads the page.
      document.addEventListener("fr-theme", () => location.reload());
      // The spec is the generated copy next to this page; the download button
      // stays hidden because the site must not request another host.
      Redoc.init("../openapi.json", { hideDownloadButton: true, theme: theme },
        document.getElementById("redoc-container"));"""


def rustdoc_index(crates: list[str]) -> str:
    """The entry page for the copied rustdoc, one link per crate."""
    items = "\n".join(
        f'      <li><a href="{crate}/index.html"><code>{crate}</code></a></li>'
        for crate in crates
    )
    return f"""<!DOCTYPE html>
<html lang="en" class="no-js">
  {_page_head("FlakeRadar Rust API")}
  <body>
    {_PAGE_HEADER}
    <main class="fr-page">
      <h1>FlakeRadar Rust API</h1>
      <p>Rustdoc for the workspace crates.</p>
      <ul class="fr-list">
{items}
      </ul>
    </main>
  </body>
</html>
"""


def patched_redoc() -> str:
    """The Redoc bundle with the CDN logo URL replaced by an inline one."""
    bundle = REDOC_BUNDLE.read_text(encoding="utf-8")
    if CDN_LOGO not in bundle:
        raise ValueError(f"the Redoc bundle no longer names {CDN_LOGO}")
    return bundle.replace(CDN_LOGO, EMPTY_LOGO)


def write(path: Path, content: str, check: bool) -> None:
    """Write ``content`` to ``path``, or compare when ``check`` is set."""
    if check:
        try:
            if path.read_text(encoding="utf-8") == content:
                return
        except FileNotFoundError:
            pass
        print(f"stale generated file: {path}", file=sys.stderr)
        sys.exit(1)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")
    print(f"wrote {path.relative_to(REPO)}")


def generate(check: bool) -> None:
    """Regenerate (or verify) every generated page and asset."""
    version = release_version()
    openapi = json.loads(OPENAPI.read_text(encoding="utf-8"))
    write(
        GEN / "reference/http-api-endpoints.md",
        http_api_endpoints(openapi, version),
        check,
    )
    spec = json.dumps(openapi).replace("<version>", version)
    write(STATIC / "openapi.json", json.dumps(json.loads(spec), indent=2) + "\n", check)
    plugin_spec = json.loads(PLUGIN_OPENAPI.read_text(encoding="utf-8"))
    write(
        STATIC / "tracker-plugin-v1.openapi.json",
        json.dumps(plugin_spec, indent=2) + "\n",
        check,
    )
    write(STATIC / "redoc.standalone.js", patched_redoc(), check)
    themes = read_tokens(STYLES.read_text(encoding="utf-8"))
    write(THEME / "flakeradar-tokens.css", tokens_css(themes), check)
    write(
        THEME / "favicon.svg",
        favicon_svg(DASHBOARD_HTML.read_text(encoding="utf-8")),
        check,
    )
    write(STATIC / "reference/http-api.html", http_api_page(themes), check)
    write(
        STATIC / "reference/tracker-plugin.html",
        tracker_plugin_page(themes),
        check,
    )
    write(GEN / "rustdoc-index.html", rustdoc_index(CRATES), check)

    tools = json.loads(MCP_TOOLS.read_text(encoding="utf-8"))["tools"]
    write(
        GEN / "reference/mcp-tools.md",
        mcp_tools_page(tools, version),
        check,
    )
    write(
        GEN / "reference/cli.md",
        cli_page(CLI_HELP.read_text(encoding="utf-8"), version),
        check,
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--check",
        action="store_true",
        help="fail when a generated file differs instead of writing it",
    )
    args = parser.parse_args()
    if not args.check:
        for directory in (STATIC, THEME):
            shutil.rmtree(directory, ignore_errors=True)
    try:
        generate(args.check)
    except ValueError as error:
        sys.exit(f"generate.py: {error}")


if __name__ == "__main__":
    main()
