"""Send links that leave the site to GitHub; fail on a path that does not exist.

MyST turns a Markdown link into a ``pending_xref`` (for ``.md`` targets, even
ones the build does not include) or a ``download_reference`` (for anything
else). Links whose target page is part of this build resolve on their own,
anchors included, and this transform leaves them alone. The ones that leave
the site — ADRs, agent guides, ``samples/`` files, the license — must keep
working for a reader of the built pages, so it rewrites them to ``blob``
URLs on GitHub. A target that does not exist in the checkout is a warning,
which ``-W`` turns into a build failure.

Links point at the tag or branch being built (``SITE_SOURCE_REF``, set by
the publishing workflow), at the checkout commit (``GITHUB_SHA``) when
nothing else is named, and at ``main`` in a local build.
"""

from pathlib import Path
from urllib.parse import unquote, urlsplit

from docutils import nodes
from sphinx.transforms import SphinxTransform
from sphinx.util import logging

from generate import source_ref

LOG = logging.getLogger(__name__)

REPO_SLUG = "andrewthetechie/flakeradar"


def github_ref() -> str:
    """The ref links point at: the built tag or branch, commit, or ``main``."""
    return source_ref()


def github_link(repo: Path, source: Path, target: str) -> str | None:
    """The GitHub ``blob`` URL for a link from ``source`` to ``target``.

    ``target`` is relative to ``source``. Returns ``None`` when the target
    does not exist in the checkout or lies outside it, which the caller
    reports as a warning.
    """
    path = (source.parent / unquote(target.split("#", 1)[0])).resolve()
    try:
        relative = path.relative_to(repo)
    except ValueError:
        return None
    if not path.exists():
        return None
    anchor = urlsplit(target).fragment
    return (
        f"https://github.com/{REPO_SLUG}/blob/{github_ref()}/"
        f"{relative.as_posix()}"
        + (f"#{anchor}" if anchor else "")
    )


class RepoLinks(SphinxTransform):
    """Rewrite links to files outside the build into GitHub links."""

    default_priority = 1

    def apply(self, **kwargs):
        repo = Path(self.config.repo_root).resolve()
        source = Path(self.env.doc2path(self.env.docname)).resolve()
        for node in list(self.document.findall(nodes.Element)):
            if node.get("reftype") != "myst":
                continue
            target = node.get("reftarget", "")
            anchor = node.get("reftargetid") or ""
            if node.tagname == "download_reference":
                self._rewrite(node, repo, source, target)
            elif node.tagname == "pending_xref":
                # MyST hands xref targets over as source-root-relative
                # docnames without the ``.md`` (the anchor alone lives in
                # ``reftargetid``). A target that names a page of this build
                # stays a xref: Sphinx resolves it and checks the anchor. A
                # target outside the build (excluded ADRs, ``samples/``, the
                # license) becomes a GitHub link.
                docname = unquote(target)
                if docname in self.env.found_docs:
                    continue
                # Excluded files (ADRs, agent guides) arrive as absolute paths
                # MyST resolved against the checkout; links the build does
                # not know arrive source-root-relative.
                candidate = (
                    Path(docname)
                    if Path(docname).is_absolute()
                    else Path(self.env.srcdir) / docname
                )
                path = Path(f"{candidate}.md").resolve()
                try:
                    relative = path.relative_to(repo)
                except ValueError:
                    continue  # not a repository file (a URL-shaped myst xref)
                self._replace(node, repo, path, relative, target, anchor)

    def _rewrite(self, node, repo, source, target):
        """Resolve a source-relative link and replace or warn."""
        path = (source.parent / unquote(target.split("#", 1)[0])).resolve()
        try:
            relative = path.relative_to(repo)
        except ValueError:
            relative = None
        self._replace(node, repo, path, relative, target, "")

    def _replace(self, node, repo, path, relative, target, anchor):
        """Replace ``node`` with a GitHub link, or warn when the file is gone."""
        if relative is None or not path.exists():
            LOG.warning(
                "link target does not exist: %s",
                target,
                location=node,
                type="repo_links",
            )
            return
        url = (
            f"https://github.com/{REPO_SLUG}/blob/{github_ref()}/"
            f"{relative.as_posix()}"
            + (f"#{anchor}" if anchor else "")
        )
        link = nodes.reference("", "", refuri=url, internal=False)
        link.extend(node.children)
        node.replace_self(link)


def setup(app):
    app.add_config_value("repo_root", "../..", "env")
    app.add_transform(RepoLinks)
    return {"parallel_read_safe": True}
