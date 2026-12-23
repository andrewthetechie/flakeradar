"""Unit tests for the site toolchain: generate, check, repo_links.

Run with: python3 -m unittest discover -s site/tests -v
(from the repository root, or through `scripts/docs-site.sh test`).
"""

import importlib.util
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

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
