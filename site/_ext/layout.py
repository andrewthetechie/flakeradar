"""Two layout decisions the CSS cannot make, because they depend on content.

Table columns: a column that holds prose is a text column. In a table with one,
every other column is a name column, which the CSS shrinks to what its names
need, so the text gets the rest of the width. Short cells in a name column stay
on one line, and long code may break anywhere.

"On this page": a list with a single entry says nothing, so it is hidden.
"""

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
    if not text or len(text) == columns:
        return
    for row in rows:
        for index, cell in enumerate(row):
            if index in text:
                cell["classes"].append("fr-text")
                continue
            cell["classes"].append("fr-name")
            if len(cell.astext()) <= SHORT_CELL:
                cell["classes"].append("fr-short")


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
    return {"parallel_read_safe": True}
