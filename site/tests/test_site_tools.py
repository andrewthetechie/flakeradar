"""Unit tests for the site toolchain: generate, check, repo_links.

Run with: python3 -m unittest discover -s site/tests -v
(from the repository root, or through `scripts/docs-site.sh test`).
"""

import importlib.util
import json
import os
import re
import sys
import tempfile
import unittest
from html.parser import HTMLParser
from pathlib import Path

from docutils import nodes

REPO = Path(__file__).resolve().parent.parent.parent
sys.path.insert(0, str(REPO / "site/_ext"))


def load(name, directory="_ext"):
    """Import a module from site/ (or site/_ext) by file path."""
    spec = importlib.util.spec_from_file_location(
        name, REPO / "site" / directory / f"{name}.py"
    )
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


generate = load("generate")
check = load("check", ".")
repo_links = load("repo_links")
layout = load("layout")


class GenerateTests(unittest.TestCase):
    """The generators turn recorded inputs into stable Markdown and assets."""

    def test_http_api_endpoints_lists_each_operation(self):
        openapi = {
            "openapi": "3.1.0",
            "paths": {
                "/api/ingest": {
                    "post": {"summary": "Upload a JUnit report"},
                },
                "/api/health": {
                    "get": {"summary": "Liveness check"},
                },
            },
        }
        page = generate.http_api_endpoints(openapi, "1.2.3")
        self.assertIn("# HTTP API endpoints", page)
        self.assertIn("| POST | `/api/ingest` | Upload a JUnit report |", page)
        self.assertIn("| GET | `/api/health` | Liveness check |", page)
        self.assertIn("FlakeRadar 1.2.3", page)

    def test_http_api_endpoints_escapes_pipes_in_summaries(self):
        openapi = {"paths": {"/x": {"get": {"summary": "a | b"}}}}
        page = generate.http_api_endpoints(openapi, "0.0.1")
        self.assertIn("a \\| b", page)

    def test_http_api_endpoints_names_security_schemes(self):
        openapi = {
            "paths": {
                "/x": {"get": {"summary": "s", "security": [{"api_key": []}]}}
            }
        }
        page = generate.http_api_endpoints(openapi, "0.0.1")
        self.assertIn("| api_key |", page)

    def test_mcp_tools_page_covers_every_tool(self):
        tools = [
            {"name": "list_repos", "description": "List every Repo."},
            {"name": "quarantine_test", "title": "Quarantine a Test"},
        ]
        page = generate.mcp_tools_page(tools, "0.5.0")
        self.assertIn("## Quarantine a Test", page)
        self.assertIn("`quarantine_test`", page)
        self.assertIn("`list_repos`", page)
        self.assertIn("List every Repo.", page)

    def test_cli_page_wraps_help_in_a_literal_block(self):
        page = generate.cli_page("Usage: flakeradar\n", "0.5.0")
        self.assertIn("````text", page)
        self.assertIn("Usage: flakeradar", page)
        self.assertIn("crates/flakeradar/tests/cli_help.rs", page)
        self.assertIn("FlakeRadar 0.5.0.", page)

    def test_patched_redoc_removes_the_cdn_logo(self):
        patched = generate.patched_redoc()
        self.assertNotIn(generate.CDN_LOGO, patched)
        self.assertIn(generate.EMPTY_LOGO, patched)

    def test_release_version_matches_the_workspace(self):
        self.assertRegex(generate.release_version(), r"^\d+\.\d+\.\d+$")

    def test_rustdoc_index_links_each_crate(self):
        page = generate.rustdoc_index(generate.CRATES)
        for crate in generate.CRATES:
            self.assertIn(f'href="{crate}/index.html"', page)


class TokenTests(unittest.TestCase):
    """The site's colours come from the dashboard stylesheet and nowhere else."""

    def stylesheet(self, dark, light):
        def body(names):
            return "".join(f"  --{name}: #{index:06x};\n" for index, name in names)

        return (
            '@import "tailwindcss";\n'
            "/* a comment with { braces } */\n"
            f':root,\n:root[data-theme="dark"] {{\n{body(dark)}}}\n'
            f':root[data-theme="light"] {{\n{body(light)}}}\n'
            "@layer base { body { color: red; } }\n"
        )

    def setUp(self):
        self.all = list(enumerate(generate.NEEDED_TOKENS))

    def test_both_theme_blocks_are_read(self):
        themes = generate.read_tokens(self.stylesheet(self.all, self.all[::-1]))
        self.assertEqual(themes["dark"]["page"], "#000000")
        self.assertEqual(set(themes["light"]), set(generate.NEEDED_TOKENS))

    def test_a_missing_token_is_named_with_its_theme(self):
        light = [pair for pair in self.all if pair[1] != "signal"]
        with self.assertRaisesRegex(ValueError, "light theme lacks --signal"):
            generate.read_tokens(self.stylesheet(self.all, light))

    def test_a_missing_theme_block_fails(self):
        with self.assertRaisesRegex(ValueError, 'data-theme="dark"'):
            generate.read_tokens(":root { --page: #000; }")

    def test_the_dashboard_stylesheet_has_every_token(self):
        themes = generate.read_tokens(generate.STYLES.read_text(encoding="utf-8"))
        self.assertNotEqual(themes["dark"]["page"], themes["light"]["page"])

    def test_the_css_is_dark_by_default_and_light_in_print(self):
        themes = generate.read_tokens(self.stylesheet(self.all, self.all[::-1]))
        css = generate.tokens_css(themes)
        self.assertTrue(css.split(":root {")[1].startswith("\n  color-scheme: dark;"))
        self.assertIn("color-scheme: light;", css.split("@media print")[1])

    def test_the_favicon_is_the_dashboards(self):
        html = '<link rel="icon" href="data:image/svg+xml,%3Csvg%3E%3C/svg%3E" />'
        self.assertEqual(generate.favicon_svg(html), "<svg></svg>\n")
        with self.assertRaisesRegex(ValueError, "favicon"):
            generate.favicon_svg("<html></html>")

    def test_the_api_page_carries_both_themes(self):
        themes = generate.read_tokens(generate.STYLES.read_text(encoding="utf-8"))
        page = generate.http_api_page(themes)
        self.assertIn(themes["dark"]["page"], page)
        self.assertIn(themes["light"]["page"], page)

    def test_the_tracker_plugin_page_loads_its_contract(self):
        themes = generate.read_tokens(generate.STYLES.read_text(encoding="utf-8"))
        page = generate.tracker_plugin_page(themes)
        self.assertIn("FlakeRadar Tracker plugin API", page)
        self.assertIn('Redoc.init("../tracker-plugin-v1.openapi.json"', page)
        self.assertIn('../tracker-plugin-v1.openapi.json', page)
        self.assertIn(themes["dark"]["page"], page)

    def test_the_plugin_contract_has_every_operation(self):
        contract = json.loads(generate.PLUGIN_OPENAPI.read_text(encoding="utf-8"))
        self.assertEqual(contract["openapi"], "3.1.0")
        self.assertEqual(
            sorted(contract["paths"]),
            [
                "/v1/describe",
                "/v1/issues",
                "/v1/issues/close",
                "/v1/issues/comment",
                "/v1/issues/find",
                "/v1/issues/reopen",
                "/v1/issues/states",
            ],
        )

    def test_the_site_has_no_colour_of_its_own(self):
        for path in sorted((REPO / "site").glob("_*/*")):
            if path.suffix in {".css", ".js", ".html", ".py"}:
                with self.subTest(path=path.name):
                    text = path.read_text(encoding="utf-8")
                    self.assertNotRegex(text, r"#[0-9a-fA-F]{6}\b|rgba?\(")

    def test_each_font_the_css_names_is_in_the_tree(self):
        static = REPO / "site/_static"
        css = (static / "flakeradar-base.css").read_text(encoding="utf-8")
        named = re.findall(r'url\("([^"]+)"\)', css)
        self.assertEqual(len(named), 4)
        for name in named:
            self.assertTrue((static / name).is_file(), name)


class LayoutTests(unittest.TestCase):
    """Table columns and the one-entry contents list."""

    def table(self, *rows):
        def row(cells):
            node = nodes.row()
            for text, code in cells:
                paragraph = nodes.paragraph()
                paragraph += nodes.literal(text=text) if code else nodes.Text(text)
                node += nodes.entry("", paragraph)
            return node

        head, *body = rows
        table = nodes.table()
        table += nodes.thead("", row(head))
        table += nodes.tbody("", *[row(cells) for cells in body])
        layout.classify_table(table)
        self.kind = table["classes"]
        return [entry["classes"] for entry in table.findall(nodes.entry)]

    def test_the_prose_column_gets_the_width(self):
        classes = self.table(
            [("Variable", False), ("Meaning", False)],
            [("PUBLIC_URL", True), ("The public origin of this instance. " * 3, False)],
        )
        self.assertEqual(classes[2], ["fr-name", "fr-short", "fr-key"])
        self.assertEqual(classes[3], ["fr-text", "fr-more"])
        self.assertEqual(self.kind, ["fr-prose"])

    def test_long_code_does_not_make_a_text_column(self):
        classes = self.table(
            [("Endpoint", False), ("Purpose", False)],
            [("GET /api/tests?" + "x=&" * 30, True), ("The leaderboard. " * 4, False)],
        )
        self.assertEqual(classes[2], ["fr-name", "fr-key"])

    def test_a_long_text_cell_makes_a_list_and_labels_the_other_values(self):
        classes = self.table(
            [("Variable", False), ("Default", False), ("Meaning", False)],
            [("PUBLIC_URL", True), ("empty", False), ("A long sentence. " * 30, False)],
        )
        self.assertEqual(self.kind, ["fr-prose", "fr-list"])
        self.assertEqual(classes[4], ["fr-name", "fr-short", "fr-meta", "fr-label"])

    def test_a_method_and_its_path_name_the_row_together(self):
        classes = self.table(
            [("Method", False), ("Path", False), ("Summary", False)],
            [("GET", False), ("/api/health", True), ("Says whether it is up. " * 3, False)],
        )
        self.assertIn("fr-key", classes[3])
        self.assertIn("fr-key", classes[4])

    def test_a_second_column_that_is_not_all_code_is_a_labelled_value(self):
        table = [("Caller", False), ("Credential", False)]
        classes = self.table(
            table,
            [("API token", False), ("X-API-Key header, or a bearer token", True)],
            [("User", False), ("Session cookie from a password sign-in", False)],
        )
        self.assertNotIn("fr-key", classes[3])
        self.assertIn("fr-label", classes[3])

    def test_an_empty_value_gets_no_label(self):
        classes = self.table(
            [("Path", False), ("Caller", False)],
            [("/.well-known/oauth-authorization-server", True), ("", False)],
        )
        self.assertNotIn("fr-label", classes[3])

    def test_a_list_table_keeps_its_roles_and_gets_labels(self):
        page = layout.mark_lists(
            '<table class="docutils fr-prose"><thead><tr><th><p>Name</p></th>'
            "<th><p>A &amp; B</p></th></tr></thead><tbody><tr><td><p>x</p></td>"
            '<td class="fr-label"><p>y</p></td></tr></tbody></table>'
            '<table class="docutils"><tbody><tr><td>z</td></tr></tbody></table>'
        )
        listed, plain = page.split("</table>", 1)
        for role in ('"table"', '"rowgroup"', '"row"', '"columnheader"', '"cell"'):
            self.assertIn(f"role={role}", listed)
        self.assertEqual(listed.count("data-label="), 1)
        self.assertIn('data-label="A &amp; B" class="fr-label"', listed)
        self.assertNotIn("role=", plain)

    def test_the_list_rules_name_their_table_everywhere(self):
        css = layout.list_stylesheet()
        self.assertNotRegex(css, r"(?m)^T[ ,.]")
        self.assertIn("article table.docutils.fr-list tbody tr", css)
        self.assertIn("article table.docutils.fr-prose tbody tr", css)

    def test_a_wide_cell_alone_makes_a_phone_list_and_no_column_widths(self):
        classes = self.table(
            [("Target", False), ("Runs on", False)],
            [("x86_64-unknown-linux-musl", True), ("Linux x86-64 (statically linked)", False)],
        )
        self.assertEqual(self.kind, ["fr-prose"])
        self.assertEqual(classes[2:], [["fr-key"], ["fr-meta", "fr-label"]])

    def test_a_path_stays_whole_and_a_url_may_break(self):
        table = nodes.table()
        path = nodes.literal(text="/api/account/mcp-clients")
        url = nodes.literal(text="http://localhost:5173")
        row = nodes.row()
        for literal in (path, url):
            row += nodes.entry("", nodes.paragraph("", "", literal))
        table += nodes.tbody("", row)
        layout.classify_table(table)
        self.assertNotIn("fr-long", path["classes"])
        self.assertIn("fr-long", url["classes"])

    def test_a_table_of_short_cells_is_left_alone(self):
        classes = self.table([("A", False), ("B", False)], [("a", False), ("b", False)])
        self.assertEqual(classes, [[], [], [], []])

    def test_one_heading_is_not_a_contents_list(self):
        self.assertTrue(layout.has_one_entry('<a href="#">T</a><a href="#a">A</a>'))
        self.assertFalse(
            layout.has_one_entry('<a href="#">T</a><a href="#a">A</a><a href="#b">B</a>')
        )


class HeaderTests(unittest.TestCase):
    """The hand-written pages carry a copy of the Sphinx header."""

    class Elements(HTMLParser):
        def __init__(self):
            super().__init__()
            self.found = []

        def handle_starttag(self, tag, attrs):
            self.found.append((tag, dict(attrs)))

        def handle_data(self, data):
            if data.strip():
                self.found.append(("text", data.strip()))

    def elements(self, markup):
        parser = self.Elements()
        parser.feed(re.sub(r"\{#.*?#\}|\{%.*?%\}", "", markup, flags=re.DOTALL))
        return parser.found

    def test_the_copy_says_what_the_template_says(self):
        template = self.elements(
            (REPO / "site/_templates/page.html").read_text(encoding="utf-8")
        )
        copy = self.elements(generate._PAGE_HEADER)
        # The template has more (search, menu buttons, skip link); everything
        # in the copy must appear in it, in the same order. Only relative
        # links differ.
        position = 0
        for tag, value in copy:
            if tag != "text" and value.get("href", "").startswith(".."):
                value = {k: v for k, v in value.items() if k != "href"}
                matches = lambda t, v: t == tag and {
                    k: x for k, x in v.items() if k != "href"
                } == value
            else:
                matches = lambda t, v: t == tag and v == value
            while position < len(template) and not matches(*template[position]):
                position += 1
            self.assertLess(position, len(template), f"template lacks {tag} {value}")
            position += 1


class CheckTests(unittest.TestCase):
    """The site check finds broken local links and external resources."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.out = Path(self.tmp.name)
        for page in check.EXPECTED:
            path = self.out / page
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("<html></html>", encoding="utf-8")

    def tearDown(self):
        self.tmp.cleanup()

    def test_a_clean_tree_passes(self):
        self.assertEqual(check.check(self.out), [])

    def test_a_missing_expected_page_fails(self):
        (self.out / "reference/http-api.html").unlink()
        problems = check.check(self.out)
        self.assertTrue(any("missing page" in p for p in problems))

    def test_a_missing_not_found_page_fails(self):
        (self.out / "404.html").unlink()
        self.assertIn("missing page: 404.html", check.check(self.out))

    def test_a_broken_local_link_fails(self):
        (self.out / "index.html").write_text(
            '<a href="no-such-page/">x</a>', encoding="utf-8"
        )
        problems = check.check(self.out)
        self.assertTrue(any("broken a href: no-such-page/" in p for p in problems))

    def test_an_external_script_fails(self):
        (self.out / "index.html").write_text(
            '<script src="https://example.com/x.js"></script>', encoding="utf-8"
        )
        problems = check.check(self.out)
        self.assertTrue(any("external script" in p for p in problems))

    def test_an_external_text_link_is_allowed(self):
        (self.out / "index.html").write_text(
            '<a href="https://example.com/">x</a>', encoding="utf-8"
        )
        self.assertEqual(check.check(self.out), [])

    def test_a_fragment_only_link_is_ignored(self):
        (self.out / "index.html").write_text('<a href="#here">x</a>', encoding="utf-8")
        self.assertEqual(check.check(self.out), [])


class SourceRefTests(unittest.TestCase):
    """The link ref prefers SITE_SOURCE_REF, then GITHUB_SHA, then main."""

    def setUp(self):
        self._saved = {
            name: os.environ.get(name)
            for name in ["SITE_SOURCE_REF", "GITHUB_SHA"]
        }

    def tearDown(self):
        for name, value in self._saved.items():
            if value is None:
                os.environ.pop(name, None)
            else:
                os.environ[name] = value

    def test_site_source_ref_wins(self):
        os.environ["SITE_SOURCE_REF"] = "v1.2.3"
        os.environ["GITHUB_SHA"] = "abc123"
        self.assertEqual(generate.source_ref(), "v1.2.3")

    def test_github_sha_is_the_fallback(self):
        os.environ.pop("SITE_SOURCE_REF", None)
        os.environ["GITHUB_SHA"] = "abc123"
        self.assertEqual(generate.source_ref(), "abc123")

    def test_main_is_the_local_default(self):
        os.environ.pop("SITE_SOURCE_REF", None)
        os.environ.pop("GITHUB_SHA", None)
        self.assertEqual(generate.source_ref(), "main")


class RepoLinksTests(unittest.TestCase):
    """The GitHub link builder resolves targets against the checkout."""

    def setUp(self):
        # The link ref comes from the environment; these tests pin the local
        # default, so no SITE_SOURCE_REF or GITHUB_SHA may leak in (GitHub
        # Actions sets the latter on every run).
        self._saved = {
            name: os.environ.get(name)
            for name in ["SITE_SOURCE_REF", "GITHUB_SHA"]
        }
        os.environ.pop("SITE_SOURCE_REF", None)
        os.environ.pop("GITHUB_SHA", None)
        self.tmp = tempfile.TemporaryDirectory()
        self.repo = Path(self.tmp.name)
        (self.repo / "docs").mkdir()
        (self.repo / "docs/adr").mkdir()
        (self.repo / "docs/concepts.md").write_text("# c", encoding="utf-8")
        (self.repo / "docs/adr/0001-x.md").write_text("# a", encoding="utf-8")

    def tearDown(self):
        self.tmp.cleanup()
        for name, value in self._saved.items():
            if value is None:
                os.environ.pop(name, None)
            else:
                os.environ[name] = value

    def test_existing_target_gets_a_blob_url(self):
        url = repo_links.github_link(
            self.repo, self.repo / "docs/page.md", "adr/0001-x.md"
        )
        self.assertEqual(
            url,
            f"https://github.com/{repo_links.REPO_SLUG}/blob/main/docs/adr/0001-x.md",
        )

    def test_anchor_is_appended(self):
        url = repo_links.github_link(
            self.repo, self.repo / "docs/page.md", "adr/0001-x.md#why"
        )
        self.assertTrue(url.endswith("#why"))

    def test_missing_target_returns_none(self):
        self.assertIsNone(
            repo_links.github_link(self.repo, self.repo / "docs/page.md", "gone.md")
        )

    def test_target_outside_the_repo_returns_none(self):
        self.assertIsNone(
            repo_links.github_link(
                self.repo, self.repo / "docs/page.md", "../../../../etc/passwd"
            )
        )


if __name__ == "__main__":
    unittest.main()
