"""Layout decisions the CSS cannot make, because they depend on content.

Table columns: a column that holds prose is a text column. In a table with one,
every other column is a name column, which the CSS shrinks to what its names
need, so the text gets the rest of the width. Short cells in a name column stay
on one line, and long code may break anywhere.

Tables as lists: a text column squeezed between others makes tall rows, and on
a phone it leaves the screen. Each row of such a table becomes a block, with
the name (and the other short values, each with its label) on the first line
and the text below at full width. That happens at any width when a text cell
is long, and on a phone for every table with a text column or a wide cell. Changing how a
table displays can drop its roles, so they are written into the HTML.

"On this page": a list with a single entry says nothing, so it is hidden.
"""

import html
import re
from pathlib import Path

from docutils import nodes

# A column with more prose than this in one cell, code aside, is a text column.
PROSE = 40
# A name cell up to this many characters stays on one line.
SHORT_CELL = 24
# Inline code longer than this may break inside a table: a name (a setting, a
# path) stays whole to the first limit; a URL, or code in a text column, gives
# way at the second.
LONG_NAME = 32
LONG_CODE = 20
# A table whose text column holds a cell longer than this is a list at any width.
LONG_TEXT = 300
# A cell longer than this, code included, also makes its table a list on a
# phone, text column or not: its row would not fit the screen.
WIDE = 30
# The widest screen that shows every table with a text column as a list.
PHONE = "46em"


def prose_length(cell: nodes.Element) -> int:
    """The characters in ``cell`` that are not code."""
    code = sum(len(node.astext()) for node in cell.findall(nodes.literal))
    return len(cell.astext()) - code


def classify_table(table: nodes.table) -> None:
    """Add the classes the CSS sizes the columns by."""
    rows = [list(row.findall(nodes.entry)) for row in table.findall(nodes.row)]
    body = [
        list(row.findall(nodes.entry))
        for tbody in table.findall(nodes.tbody)
        for row in tbody.findall(nodes.row)
    ]
    columns = max((len(row) for row in rows), default=0)
    text = {
        index
        for row in body
        for index, cell in enumerate(row)
        if prose_length(cell) > PROSE
    }
    for row in rows:
        for index, cell in enumerate(row):
            for literal in cell.findall(nodes.literal):
                code = literal.astext()
                limit = LONG_CODE if index in text or "://" in code else LONG_NAME
                if len(code) > limit:
                    literal["classes"].append("fr-long")
    if not text and not any(len(cell.astext()) > WIDE for row in body for cell in row):
        return
    table["classes"].append("fr-prose")
    if any(
        len(row[index].astext()) > LONG_TEXT
        for row in body
        for index in text
        if index < len(row)
    ):
        table["classes"].append("fr-list")
    keys = key_columns(body, text)
    labelled_text = len(text - keys) > 1
    for row in rows:
        for index, cell in enumerate(row):
            if index in text:
                cell["classes"].append("fr-text")
                if index not in keys:
                    cell["classes"].append("fr-more")
                    if labelled_text and cell.astext().strip():
                        cell["classes"].append("fr-label")
            else:
                # Only a text column has width to take from the others.
                if text:
                    cell["classes"].append("fr-name")
                    if len(cell.astext()) <= SHORT_CELL:
                        cell["classes"].append("fr-short")
                if index not in keys:
                    cell["classes"].append("fr-meta")
                    # A label with no value after it would say nothing.
                    if cell.astext().strip():
                        cell["classes"].append("fr-label")
            if index in keys:
                cell["classes"].append("fr-key")


def key_columns(body: list, text: set[int]) -> set[int]:
    """The columns that name a row: the first, and the second when the first is
    a plain word and every cell of the second is code (a method and a path).
    """

    def has_code(row, index):
        return index < len(row) and any(row[index].findall(nodes.literal))

    if (
        not text & {0, 1}
        and body
        and not any(has_code(row, 0) for row in body)
        and all(has_code(row, 1) for row in body)
    ):
        return {0, 1}
    return {0}


def list_markup(table: str) -> str:
    """Give one rendered table its roles, and its cells their column's label."""
    labels = [
        html.escape(html.unescape(re.sub(r"<[^>]+>", "", cell)).strip())
        for cell in re.findall(r"<th\b[^>]*>(.*?)</th>", table, flags=re.DOTALL)
    ]

    def label_row(row):
        column = -1

        def label(cell):
            nonlocal column
            column += 1
            if "fr-label" not in cell.group(1) or column >= len(labels):
                return cell.group(0)
            return f'<td data-label="{labels[column]}"{cell.group(1)}>'

        return re.sub(r"<td\b([^>]*)>", label, row.group(0))

    table = re.sub(r"<tr\b.*?</tr>", label_row, table, flags=re.DOTALL)
    for tag, role in (
        ("table", "table"),
        ("thead", "rowgroup"),
        ("tbody", "rowgroup"),
        ("tr", "row"),
        ("th", "columnheader"),
        ("td", "cell"),
    ):
        table = re.sub(rf"<{tag}\b", f'<{tag} role="{role}"', table)
    return table


def mark_lists(body: str) -> str:
    """Apply ``list_markup`` to every table that can show as a list."""
    return re.sub(
        r'<table class="[^"]*\bfr-prose\b.*?</table>',
        lambda match: list_markup(match.group(0)),
        body,
        flags=re.DOTALL,
    )


# ``T`` stands for the table's selector.
LIST_RULES = """
T, T tbody {
  display: block;
}

/* Out of sight, still read out as the column names. */
T thead {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip-path: inset(50%);
  white-space: nowrap;
}

T tbody tr {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 0.25rem 0.75rem;
  padding: 0.75rem;
  border-bottom: 1px solid var(--line);
}

T tbody tr:last-child {
  border-bottom: 0;
}

T tbody td {
  display: block;
  order: 2;
  width: auto;
  min-width: 0;
  max-width: 100%;
  padding: 0;
  border: 0;
  white-space: normal;
  overflow-wrap: anywhere;
}

T tbody td.fr-key {
  order: 1;
  font-weight: 600;
}

T tbody td.fr-more {
  order: 3;
  flex-basis: 100%;
}

T tbody td.fr-key.fr-text {
  flex-basis: 100%;
}

T tbody td.fr-meta {
  color: var(--muted);
  font-size: 12px;
}

T td p {
  margin: 0;
}

T td[data-label]::before {
  content: attr(data-label) ": ";
  content: attr(data-label) ": " / "";
  color: var(--muted);
  font-size: 12px;
}

T td[data-label] > p:first-child {
  display: inline;
}

T code.literal,
T code.literal .pre {
  white-space: normal;
}

T td code.literal.fr-long {
  display: inline;
  min-width: 0;
}
"""


def list_stylesheet() -> str:
    """The list form: at any width for long text, on a phone for any text."""

    def rules(kind):
        # A selector list repeats the table's selector in each place.
        selector = f"article table.docutils.{kind}"
        return re.sub(r"\bT\b(?=[ ,.])", selector, LIST_RULES)

    return (
        rules("fr-list")
        + f"\n@media (max-width: {PHONE}) {{\n"
        + rules("fr-prose")
        + "}\n"
    )


def mark_page(app, pagename, templatename, context, doctree):
    if "body" in context:
        context["body"] = mark_lists(context["body"])


def add_stylesheet(app):
    app.add_css_file("flakeradar-lists.css", priority=900)


def write_stylesheet(app, exception):
    if exception is None and app.builder.format == "html":
        path = Path(app.outdir) / "_static/flakeradar-lists.css"
        path.write_text(list_stylesheet(), encoding="utf-8")


def classify_tables(app, doctree, docname):
    for table in doctree.findall(nodes.table):
        classify_table(table)


def has_one_entry(toc: str) -> bool:
    """Whether the page's contents list at most one heading below its title."""
    return toc.count("<a ") <= 2


def hide_short_toc(app, pagename, templatename, context, doctree):
    if has_one_entry(context.get("toc", "")):
        context["furo_hide_toc"] = True


def setup(app):
    app.connect("doctree-resolved", classify_tables)
    # After Furo's own handler, which sets furo_hide_toc.
    app.connect("html-page-context", hide_short_toc, priority=900)
    app.connect("html-page-context", mark_page)
    app.connect("builder-inited", add_stylesheet)
    app.connect("build-finished", write_stylesheet)
    return {"parallel_read_safe": True}
