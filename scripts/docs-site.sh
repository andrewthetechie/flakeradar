#!/usr/bin/env bash
# Build and check the documentation site (https://andrewthetechie.github.io/flakeradar/).
#
# Usage:
#   scripts/docs-site.sh          generate, build, and check everything
#   scripts/docs-site.sh preview  serve the built site under /flakeradar/
#   scripts/docs-site.sh test     run the Python unit tests for the toolchain
#
# Everything is written under target/; the tracked tree is not touched.
# Requires: uv, cargo, a Python the uv project can use (3.14, pinned in
# site/.python-version).
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$script_dir/.." && pwd)"
cd "$repo_root"

OUT=target/site
GEN=target/site-gen

build() {
  # A stale output must never hide a missing file: start empty.
  rm -rf "$OUT" "$GEN"

  echo "== generating reference pages and assets =="
  python3 site/_ext/generate.py

  echo "== building rustdoc =="
  # rustdoc keeps its own look; only its default theme matches the site's.
  RUSTDOCFLAGS="-D warnings --default-theme dark" cargo doc --no-deps --workspace
  mkdir -p "$OUT"
  rm -rf "$OUT/rustdoc"
  cp -R target/doc "$OUT/rustdoc"
  cp "$GEN/rustdoc-index.html" "$OUT/rustdoc/index.html"

  echo "== building the site =="
  (cd site && uv run --locked sphinx-build -E -W --keep-going -b dirhtml . "../$OUT")

  # dirhtml writes the not-found page as 404/index.html, and GitHub Pages
  # serves only /404.html. Its links are absolute, so a copy works.
  cp "$OUT/404/index.html" "$OUT/404.html"

  echo "== checking the built site =="
  python3 site/check.py
  echo "site built and checked: $OUT"
}

preview() {
  [ -f "$OUT/index.html" ] || { echo "run scripts/docs-site.sh first" >&2; exit 1; }
  # A symlink gives the project-page prefix the published site runs under, so
  # absolute-path surprises show up before a release publishes them.
  mkdir -p target/site-preview
  ln -sfn "../site" target/site-preview/flakeradar
  echo "serving $OUT at http://127.0.0.1:8410/flakeradar/ (Ctrl-C stops)"
  # http.server, but a missing address gets the site's page, as on GitHub Pages.
  exec python3 -I - <<'PY'
import functools
import http.server
from pathlib import Path


class Handler(http.server.SimpleHTTPRequestHandler):
    def send_error(self, code, message=None, explain=None):
        if code != 404:
            return super().send_error(code, message, explain)
        body = Path("target/site/404.html").read_bytes()
        self.send_response(code)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)


handler = functools.partial(Handler, directory="target/site-preview")
http.server.test(HandlerClass=handler, port=8410, bind="127.0.0.1")
PY
}

case "${1:-build}" in
  build) build ;;
  preview) preview ;;
  test)
    (cd site && uv run --locked python -m unittest discover -s tests -v)
    ;;
  *) echo "usage: scripts/docs-site.sh [build|preview|test]" >&2; exit 2 ;;
esac
