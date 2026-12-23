#!/usr/bin/env python3
"""Generate the site's reference pages and assets before the Sphinx build.

Runs from the repository root and writes only under ``target/``:

- ``target/site-gen/http-api-endpoints.md`` — one row per OpenAPI operation
  (method, path, summary, caller), so the site search indexes the API.
- ``target/site-gen/reference/mcp-tools.md`` — one section per MCP tool from
  the recorded ``tools/list`` answer.
- ``target/site-gen/reference/cli.md`` — the CLI help from the recorded
  snapshot, kept true by a Rust test.
- ``target/site-static/`` — the Redoc bundle with its CDN logo removed and
  the OpenAPI document with the release version in place of ``<version>``.
  Sphinx copies this directory into the output root, so the static page
  ``reference/http-api.html`` and its ``../redoc.standalone.js`` and
  ``../openapi.json`` loads with relative links that also work under the
  ``/flakeradar/`` project-page prefix. ``rustdoc-index.html`` (in
  ``target/site-gen/``) is copied to ``rustdoc/index.html`` by the build
  script as the rustdoc entry page.

The pages are MyST; the Sphinx source tree reaches them through the
``site/generated`` and ``site/reference/generated`` symlinks.

Run ``python3 site/_ext/generate.py --check`` in CI to fail when a committed
input changed without a rebuild, or plain to write the files.
"""

import argparse
import json
import os
import re
import shutil
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent.parent
GEN = REPO / "target/site-gen"
STATIC = REPO / "target/site-static"

OPENAPI = REPO / "frontend/openapi.json"
MCP_TOOLS = REPO / "crates/flakeradar/tests/fixtures/mcp-tools-list.json"
CLI_HELP = REPO / "crates/flakeradar/tests/fixtures/cli-help.txt"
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


def http_api_page() -> str:
    """The static Redoc page; every resource is a relative, same-site link."""
    return """<!DOCTYPE html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <title>FlakeRadar HTTP API</title>
    <style>
      body { margin: 0; padding: 0; }
    </style>
  </head>
  <body>
    <div id="redoc-container"></div>
    <script src="../redoc.standalone.js"></script>
    <script>
      // The spec is the generated copy next to this page; the theme hides the
      // download button because the site must not request another host.
      Redoc.init("../openapi.json", { hideDownloadButton: true },
        document.getElementById("redoc-container"));
    </script>
  </body>
</html>
"""


def rustdoc_index(crates: list[str]) -> str:
    """The entry page for the copied rustdoc, one link per crate."""
    items = "\n".join(
        f'    <li><a href="{crate}/index.html"><code>{crate}</code></a></li>'
        for crate in crates
    )
    return f"""<!DOCTYPE html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <title>FlakeRadar Rust API</title>
  </head>
  <body>
    <h1>FlakeRadar Rust API</h1>
    <p>Rustdoc for the workspace crates.</p>
    <ul>
{items}
    </ul>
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
    write(STATIC / "redoc.standalone.js", patched_redoc(), check)
    write(STATIC / "reference/http-api.html", http_api_page(), check)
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
    if not args.check and STATIC.exists():
        shutil.rmtree(STATIC)
    generate(args.check)


if __name__ == "__main__":
    main()
