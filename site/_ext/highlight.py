"""Syntax colours that follow the header's theme, with or without JavaScript.

Furo chooses its Pygments colours from ``<body data-theme>`` and the system's
colour scheme. The site is dark unless the reader asked for light, so this
writes its own rules, keyed on ``<html data-theme>``, over Furo's. Both styles
keep at least 4.5:1 contrast on the dashboard's backgrounds.
"""

from pathlib import Path

from pygments.formatters import HtmlFormatter

DARK_STYLE = "a11y-dark"
LIGHT_STYLE = "a11y-light"


def rules(style: str, prefix: str) -> list[str]:
    """One CSS rule per token of ``style``, under ``prefix``."""
    formatter = HtmlFormatter(style=style)
    return formatter.get_token_style_defs(f"{prefix} .highlight")


def stylesheet() -> str:
    """Dark unless ``<html>`` says light; print is always light."""
    return "\n".join(
        [
            "@media not print {",
            *rules(DARK_STYLE, 'html:not([data-theme="light"])'),
            *rules(LIGHT_STYLE, 'html[data-theme="light"]'),
            "}",
            "@media print {",
            *rules(LIGHT_STYLE, "html:root"),
            "}",
            "",
        ]
    )


def write_stylesheet(app, exception):
    """Add the rules to the built site."""
    if exception is None and app.builder.format == "html":
        path = Path(app.outdir) / "_static/flakeradar-highlight.css"
        path.write_text(stylesheet(), encoding="utf-8")


def add_stylesheet(app):
    app.add_css_file("flakeradar-highlight.css", priority=900)


def setup(app):
    app.connect("builder-inited", add_stylesheet)
    app.connect("build-finished", write_stylesheet)
    return {"parallel_read_safe": True}
