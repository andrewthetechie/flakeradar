#!/usr/bin/env python3
"""Compare every Verus proof function body with the source function it copies.

The proof files repeat the executable bodies of functions in flakeradar-core
with Verus specifications around them. This script extracts both functions,
removes the Verus-only constructs from the proof side, and fails when the
remaining token sequences differ. Formatting and comments are ignored.
"""

from __future__ import annotations

import ast
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
CORE = "crates/flakeradar-core/src"
SERVER = "crates/flakeradar/src"
SERVER_FILES = {"app.rs", "multipart.rs", "caller.rs"}


def source_path_for(file_name: str) -> pathlib.Path:
    base = SERVER if file_name in SERVER_FILES else CORE
    return ROOT / base / file_name

# proof file -> source file -> function name -> identifier substitutions applied
# to the proof tokens so the executable copy can use proof-side names.
TARGETS = [
    ("scoring.rs", "scoring.rs", "clean_streak", {}, []),
    ("scoring.rs", "scoring.rs", "fail_streak", {}, []),
    ("scoring.rs", "helpers.rs", "next_flaky_since", {"as_i64": "as_f64"}, []),
    ("scoring.rs", "scoring.rs", "count_proven_flakes", {}, []),
    (
        "scoring.rs",
        "scoring.rs",
        "flip_score",
        {},
        [
            (
                ["relevant_statuses", "(", "statuses", ",", "window", ")"],
                [
                    "statuses", ".", "iter", "(", ")", ".", "take", "(", "window", ")", ".",
                    "copied", "(", ")", ".", "filter", "(", "|", "status", "|", "*", "status",
                    "!=", "ExecutionStatus", "::", "Skipped", ")", ".", "collect", "(", ")",
                ],
            )
        ],
    ),
    ("scoring.rs", "scoring.rs", "count_as_f64", {}, []),
    ("text.rs", "text.rs", "cap", {}, []),
    ("text.rs", "text.rs", "cap_fits", {}, []),
    ("auth.rs", "auth.rs", "covers", {}, []),
    (
        "auth.rs",
        "auth.rs",
        "contains",
        {},
        [
            (
                [
                    "|", "name", "|", "->", "(", "in_scope", ":", "bool", ")", "{",
                    "names", ".", "contains", "(", "&", "name", ")", "}",
                ],
                ["|", "name", "|", "names", ".", "contains", "(", "&", "name", ")"],
            )
        ],
    ),
    ("group_mapping.rs", "group_mapping.rs", "classify_change", {}, []),
    ("app.rs", "app.rs", "hex_digit", {}, []),
    ("app.rs", "app.rs", "percent_decode", {}, []),
    (
        "app.rs", "app.rs", "is_inside_root", {},
        [(
            ["inside_root_bytes", "(", "path", ".", "as_bytes", "(", ")", ")"],
            ["!", "path", ".", "contains", "(", "[", "'\\\\'", ",", "'\\0'", "]", ")",
             "&&", "path", ".", "split", "(", "'/'", ")", ".", "all", "(", "|", "segment", "|",
             "segment", "!=", "\"..\"", ")"],
        )],
    ),
    (
        "app.rs", "app.rs", "leaves_origin", {},
        [(
            ["leaves_origin_bytes", "(", "path", ".", "as_bytes", "(", ")", ")"],
            ["path", ".", "starts_with", "(", "\"//\"", ")", "||", "path", ".", "starts_with", "(", "\"/\\\\\"", ")"],
        )],
    ),
    (
        "multipart.rs", "multipart.rs", "is_token", {},
        [(
            ["|", "byte", "|", "->", "(", "ok", ":", "bool", ")", "{",
             "byte", ".", "is_ascii_alphanumeric", "(", ")", "||", "TOKEN_CHARS", ".",
             "contains", "(", "byte", ")", "}"],
            ["|", "byte", "|", "byte", ".", "is_ascii_alphanumeric", "(", ")", "||", "TOKEN_CHARS", ".", "contains", "(", "byte", ")"],
        )],
    ),
    (
        "multipart.rs", "multipart.rs", "split_once_byte", {},
        [(
            ['let', 'at', '=', 'slice', '.', 'iter', '(', ')', '.', 'position', '(', '|', 'candidate', '|', '->', '(', 'is_match', ':', 'bool', ')', '{', '*', 'candidate', '==', 'byte', '}', ')', '?', ';', 'let', '(', 'head', ',', 'tail', ')', '=', 'slice', '.', 'split_at', '(', 'at', ')', ';', 'let', '(', 'first', ',', 'rest', ')', '=', 'tail', '.', 'split_first', '(', ')', '?', ';', 'Some', '(', '(', 'head', ',', 'rest', ')', ')'],
            ['let', 'at', '=', 'slice', '.', 'iter', '(', ')', '.', 'position', '(', '|', 'candidate', '|', '*', 'candidate', '==', 'byte', ')', '?', ';', 'let', '(', 'head', ',', 'tail', ')', '=', 'slice', '.', 'split_at', '(', 'at', ')', ';', 'tail', '.', 'split_first', '(', ')', '.', 'map', '(', '|', '(', '_', ',', 'rest', ')', '|', '(', 'head', ',', 'rest', ')', ')'],
        )],
    ),
    (
        "multipart.rs", "multipart.rs", "starts_or_closes", {},
        [(["&", "CRLF"], ["CRLF"]), (["&", "CLOSING"], ["CLOSING"])],
    ),
    (
        "multipart.rs", "multipart.rs", "opening", {},
        [
            (["&", "CRLF"], ["CRLF"]),
            (["&", "CLOSING"], ["CLOSING"]),
            (
                [
                    "let", "found", "=", "after", ".", "starts_with", "(", "&", "self", ".", "delimiter", ")",
                    ";", "found", ".", "then_some", "(", "at", ")",
                ],
                [
                    "after", ".", "starts_with", "(", "&", "self", ".", "delimiter", ")",
                    ".", "then_some", "(", "at", ")",
                ],
            ),
            (
                [
                    "let", "after", "=", "body", ".", "get", "(", "at", "..", ")", "?", ";",
                    "after", ".", "starts_with", "(", "&", "self", ".", "delimiter", ")",
                ],
                [
                    "body", ".", "get", "(", "at", "..", ")", "?", ".",
                    "starts_with", "(", "&", "self", ".", "delimiter", ")",
                ],
            ),
        ],
    ),
    (
        "multipart.rs", "multipart.rs", "next_part", {},
        [
            (["&", "CRLF"], ["CRLF"]),
            (["&", "CLOSING"], ["CLOSING"]),
            (
                ["|", "part", "|", "->", "(", "out", ":", "(", "&", "[", "u8", "]", ",", "usize", ")", ")", "{",
                 "(", "part", ",", "part_end", "+", "CRLF", ".", "len", "(", ")", ")", "}"],
                ["|", "part", "|", "(", "part", ",", "part_end", "+", "CRLF", ".", "len", "(", ")", ")"],
            ),
        ],
    ),
    (
        "multipart.rs", "multipart.rs", "next_end", {},
        [
            (["&", "CRLF"], ["CRLF"]),
            (["&", "CLOSING"], ["CLOSING"]),
            (
                [
                    "let", "after", "=", "body", ".", "get", "(", "end", "+", "marker_len", "..", ")", ";",
                    "if", "after", ".", "is_some_and", "(", "starts_or_closes", ")",
                ],
                [
                    "if", "body", ".", "get", "(", "end", "+", "marker_len", "..", ")", ".",
                    "is_some_and", "(", "starts_or_closes", ")",
                ],
            ),
        ],
    ),
    (
        "caller.rs", "caller.rs", "client_ip", {},
        [(
            ['let', 'Some', '(', 'current_peer', ')', '=', 'peer', 'else', '{', 'return', 'None', ';', '}', ';', 'if', '!', 'current_peer', '.', '1', '{', 'return', 'Some', '(', 'current_peer', '.', '0', ')', ';', '}', 'for', 'entry', 'in', 'forwarded', '.', 'iter', '(', ')', '.', 'rev', '(', ')', '{', 'if', '!', 'entry', '.', '1', '{', 'return', 'Some', '(', 'entry', '.', '0', ')', ';', '}', '}', 'Some', '(', 'current_peer', '.', '0', ')'],
            ['let', 'peer', '=', 'peer', '?', '.', 'to_canonical', '(', ')', ';', 'if', '!', 'proxies', '.', 'iter', '(', ')', '.', 'any', '(', '|', 'net', '|', 'net', '.', 'contains', '(', '&', 'peer', ')', ')', '{', 'return', 'Some', '(', 'peer', '.', 'to_string', '(', ')', ')', ';', '}', 'for', 'value', 'in', 'headers', '.', 'get_all', '(', '"x-forwarded-for"', ')', '.', 'iter', '(', ')', '.', 'rev', '(', ')', '{', 'let', 'Some', '(', 'text', ')', '=', 'value', '.', 'to_str', '(', ')', '.', 'ok', '(', ')', 'else', '{', 'return', 'Some', '(', 'peer', '.', 'to_string', '(', ')', ')', ';', '}', ';', 'for', 'entry', 'in', 'text', '.', 'split', '(', "','", ')', '.', 'rev', '(', ')', '{', 'let', 'Some', '(', 'address', ')', '=', 'forwarded_address', '(', 'entry', ')', 'else', '{', 'return', 'Some', '(', 'peer', '.', 'to_string', '(', ')', ')', ';', '}', ';', 'if', '!', 'proxies', '.', 'iter', '(', ')', '.', 'any', '(', '|', 'net', '|', 'net', '.', 'contains', '(', '&', 'address', ')', ')', '{', 'return', 'Some', '(', 'address', '.', 'to_string', '(', ')', ')', ';', '}', '}', '}', 'Some', '(', 'peer', '.', 'to_string', '(', ')', ')'],
        )],
    ),
]

# A proof function that copies a source function under another name:
# (proof file, proof function) -> source function.
SOURCE_NAME = {
    ("text.rs", "cap_fits"): "cap",
}

# String constants copied into a proof: (proof file, source file, const name).
CONSTANTS = [
    ("text.rs", "text.rs", "TRUNCATION_MARKER"),
    ("multipart.rs", "multipart.rs", "CRLF"),
    ("multipart.rs", "multipart.rs", "CLOSING"),
    ("multipart.rs", "multipart.rs", "TOKEN_CHARS"),
]

# Same-named or renamed helper bodies that prove the rules rest on.
BODY_PAIRS = [
    ("scoring.rs", "is_failing", "model.rs", "is_failing"),
    ("scoring.rs", "as_i64", "types.rs", "as_f64"),
]

# Enum variant lists copied into a proof: (proof file, proof enum, source file, source enum).
ENUMS = [
    ("scoring.rs", "ExecutionStatus", "model.rs", "ExecutionStatus"),
]

# Integer constants copied into a proof: (proof file, name, source file, name).
INT_CONSTANTS = [
    ("scoring.rs", "FULL_CONFIDENCE_SAMPLES", "scoring.rs", "FULL_CONFIDENCE_SAMPLES"),
]

VERUS_CLAUSES = {
    "invariant",
    "invariant_except_break",
    "invariant_ensures",
    "ensures",
    "requires",
    "decreases",
    "recommends",
    "opens_invariants",
    "no_unwind",
}


# The `requires` clauses each proven function may carry, as token lists. A function
# that is not listed here must have no precondition. A precondition that is false
# makes every postcondition provable, so a new or changed `requires` fails the
# check until it is reviewed and added here.
# Verified helpers in the proofs that copy no single source function.
EXTRA_REQUIRES_CHECKED = [
    ("scoring.rs", "relevant_statuses"),
    ("app.rs", "inside_root_bytes"),
    ("app.rs", "leaves_origin_bytes"),
    ("multipart.rs", "is_token"),
]

REQUIRES_ALLOWLIST: dict[tuple[str, str], list[list[str]]] = {
    ("auth.rs", "contains"): [["scope_inv", "(", "self", ")"]],
    ("app.rs", "percent_decode"): [
        ["raw", ".", "spec_bytes", "(", ")", ".", "len", "(", ")", "<=", "usize", "::", "MAX", "-", "2"],
    ],
    ("app.rs", "is_inside_root"): [
        ["path", ".", "spec_bytes", "(", ")", ".", "len", "(", ")", "<=", "usize", "::", "MAX", "-", "2"],
    ],
    ("app.rs", "inside_root_bytes"): [
        ["path", "@", ".", "len", "(", ")", "<=", "usize", "::", "MAX", "-", "2"],
    ],
    ("text.rs", "cap_fits"): [
        ["TRUNCATION_MARKER", "@", ".", "len", "(", ")", "<=", "limit", "as", "nat"],
    ],
    ("multipart.rs", "opening"): [["self", ".", "delimiter", "@", ".", "len", "(", ")", ">", "0"]],
    ("multipart.rs", "next_part"): [
        ["delimiter_at", "<=", "body", "@", ".", "len", "(", ")"],
        [
            "body", "@", ".", "len", "(", ")", "+", "CRLF", "@", ".", "len", "(", ")", "+", "self",
            ".", "delimiter", "@", ".", "len", "(", ")", "<=", "usize", "::", "MAX",
        ],
        ["self", ".", "end_marker", ".", "needle", "@", "==", "CRLF", "@", "+", "self", ".", "delimiter", "@"],
    ],
    ("multipart.rs", "next_end"): [
        ["from", "<=", "body", "@", ".", "len", "(", ")"],
        ["self", ".", "end_marker", ".", "needle", "@", "==", "CRLF", "@", "+", "self", ".", "delimiter", "@"],
        [
            "body", "@", ".", "len", "(", ")", "+", "CRLF", "@", ".", "len", "(", ")", "+", "self",
            ".", "delimiter", "@", ".", "len", "(", ")", "<=", "usize", "::", "MAX",
        ],
    ],
}


def function_requires(tokens: list[str], name: str) -> list[list[str]]:
    """The `requires` clauses between the parameter list and the body of `fn name`."""
    start = None
    for i, tok in enumerate(tokens):
        if tok == "fn" and i + 1 < len(tokens) and tokens[i + 1] == name:
            start = i + 2
            break
    if start is None:
        raise ValueError(f"function {name} not found")
    depth = 0
    i = start
    while i < len(tokens):
        if tokens[i] == "(":
            depth += 1
        elif tokens[i] == ")":
            depth -= 1
            if depth == 0:
                i += 1
                break
        i += 1
    header: list[str] = []
    paren = bracket = 0
    while i < len(tokens):
        tok = tokens[i]
        if tok == "(":
            paren += 1
        elif tok == ")":
            paren -= 1
        elif tok == "[":
            bracket += 1
        elif tok == "]":
            bracket -= 1
        elif tok == "{" and paren == 0 and bracket == 0:
            break
        header.append(tok)
        i += 1
    clauses: list[list[str]] = []
    current: list[str] | None = None
    depth = 0
    for tok in header:
        if tok in VERUS_CLAUSES and depth == 0:
            current = [] if tok == "requires" else None
            if current is not None:
                clauses.append(current)
            continue
        if current is None:
            continue
        if tok in ("(", "["):
            depth += 1
        elif tok in (")", "]"):
            depth -= 1
        if tok == "," and depth == 0:
            current = []
            clauses.append(current)
            continue
        current.append(tok)
    return [clause for clause in clauses if clause]


def check_requires(proof_file: str, name: str, proof_tokens: list[str]) -> bool:
    found = function_requires(proof_tokens, name)
    allowed = REQUIRES_ALLOWLIST.get((proof_file, name), [])
    if found == allowed:
        if found:
            print(f"requires ok: {name} ({len(found)} allowed)")
        return True
    print(f"REQUIRES MISMATCH: {name} (proofs/verus/{proof_file})", file=sys.stderr)
    print(f"  allowed: {[show(c) for c in allowed]}", file=sys.stderr)
    print(f"  found:   {[show(c) for c in found]}", file=sys.stderr)
    return False


def tokenize(text: str) -> list[str]:
    tokens: list[str] = []
    i = 0
    n = len(text)
    two = {"->", "=>", "==", "!=", "<=", ">=", "&&", "||", "+=", "-=", "*=", "/=", "%=", "::", "..", "?="}
    while i < n:
        ch = text[i]
        if ch.isspace():
            i += 1
            continue
        if text.startswith("//", i):
            j = text.find("\n", i)
            i = n if j < 0 else j + 1
            continue
        if text.startswith("/*", i):
            depth = 1
            i += 2
            while i < n and depth:
                if text.startswith("/*", i):
                    depth += 1
                    i += 2
                elif text.startswith("*/", i):
                    depth -= 1
                    i += 2
                else:
                    i += 1
            continue
        if ch == '"':
            j = i + 1
            while j < n:
                if text[j] == "\\":
                    j += 2
                elif text[j] == '"':
                    j += 1
                    break
                else:
                    j += 1
            tokens.append(text[i:j])
            i = j
            continue
        if ch == "'":
            # A char literal has a closing quote after one character or escape.
            j = i + 1
            if j < n and text[j] == "\\":
                j += 2
            else:
                j += 1
            if j < n and text[j] == "'":
                tokens.append(text[i : j + 1])
                i = j + 1
                continue
            tokens.append("'")
            i += 1
            continue
        if ch.isalpha() or ch == "_":
            j = i + 1
            while j < n and (text[j].isalnum() or text[j] == "_"):
                j += 1
            tokens.append(text[i:j])
            i = j
            continue
        if ch.isdigit():
            j = i + 1
            while j < n and (text[j].isalnum() or text[j] in "_."):
                if text[j] == "." and j + 1 < n and text[j + 1] == ".":
                    break
                j += 1
            tokens.append(text[i:j])
            i = j
            continue
        if text[i : i + 3] in {"..="}:
            tokens.append(text[i : i + 3])
            i += 3
            continue
        if text[i : i + 2] in two:
            tokens.append(text[i : i + 2])
            i += 2
            continue
        tokens.append(ch)
        i += 1
    return tokens


def find_function_body(tokens: list[str], name: str, proof: bool) -> list[str]:
    start = None
    for i, tok in enumerate(tokens):
        if tok == "fn" and i + 1 < len(tokens) and tokens[i + 1] == name:
            start = i + 2
            break
    if start is None:
        raise ValueError(f"function {name} not found")
    # Skip the parameter list.
    depth = 0
    i = start
    while i < len(tokens):
        tok = tokens[i]
        if tok == "(":
            depth += 1
        elif tok == ")":
            depth -= 1
            if depth == 0:
                i += 1
                break
        i += 1
    # Skip the return type and specification clauses to the body's opening brace.
    paren = bracket = 0
    while i < len(tokens):
        tok = tokens[i]
        if tok == "(":
            paren += 1
        elif tok == ")":
            paren -= 1
        elif tok == "[":
            bracket += 1
        elif tok == "]":
            bracket -= 1
        elif tok == "{" and paren == 0 and bracket == 0:
            break
        i += 1
    if i >= len(tokens):
        raise ValueError(f"body of {name} not found")
    depth = 1
    i += 1
    body: list[str] = []
    while i < len(tokens):
        tok = tokens[i]
        if tok == "{":
            depth += 1
        elif tok == "}":
            depth -= 1
            if depth == 0:
                return body
        body.append(tok)
        i += 1
    raise ValueError(f"unbalanced body of {name}")


def strip_proof_blocks(body: list[str]) -> list[str]:
    out: list[str] = []
    i = 0
    while i < len(body):
        if body[i] == "proof" and i + 1 < len(body) and body[i + 1] == "{":
            depth = 1
            i += 2
            while i < len(body) and depth:
                if body[i] == "{":
                    depth += 1
                elif body[i] == "}":
                    depth -= 1
                i += 1
            continue
        out.append(body[i])
        i += 1
    return out


def strip_loop_clauses(body: list[str]) -> list[str]:
    out: list[str] = []
    i = 0
    while i < len(body):
        tok = body[i]
        if tok in VERUS_CLAUSES:
            paren = bracket = 0
            i += 1
            while i < len(body):
                t = body[i]
                if t == "(":
                    paren += 1
                elif t == ")":
                    paren -= 1
                elif t == "[":
                    bracket += 1
                elif t == "]":
                    bracket -= 1
                elif t == "{" and paren == 0 and bracket == 0:
                    break
                i += 1
            continue
        out.append(tok)
        i += 1
    return out


def strip_iter_binding(body: list[str]) -> list[str]:
    out: list[str] = []
    i = 0
    while i < len(body):
        tok = body[i]
        out.append(tok)
        if (
            tok == "in"
            and i + 3 < len(body)
            and body[i + 1][0].isalpha()
            and body[i + 2] == ":"
        ):
            i += 3
        else:
            i += 1
    return out


def apply_rewrites(tokens: list[str], rewrites: list[tuple[list[str], list[str]]]) -> list[str]:
    for find, replace in rewrites:
        out: list[str] = []
        i = 0
        while i < len(tokens):
            if tokens[i : i + len(find)] == find:
                out.extend(replace)
                i += len(find)
            else:
                out.append(tokens[i])
                i += 1
        tokens = out
    return tokens


def normalize_proof_body(
    body: list[str],
    rename: dict[str, str],
    rewrites: list[tuple[list[str], list[str]]],
) -> list[str]:
    body = strip_proof_blocks(body)
    body = strip_loop_clauses(body)
    body = strip_iter_binding(body)
    body = [rename.get(tok, tok) for tok in body]
    return apply_rewrites(body, rewrites)


def show(tokens: list[str]) -> str:
    return " ".join(tokens)


def const_value_in_source(text: str, name: str) -> str:
    # `pub const NAME: &str = "...";`
    pos = text.find(f"const {name}")
    if pos < 0:
        raise ValueError(f"const {name} not found")
    eq = text.index("=", pos)
    start = text.index('"', eq)
    i = start + 1
    while i < len(text):
        if text[i] == "\\":
            i += 2
        elif text[i] == '"':
            break
        else:
            i += 1
    return ast.literal_eval(text[start : i + 1])


def const_value_in_proof(tokens: list[str], name: str) -> str:
    # `pub const NAME: [char; N] = ['a', 'b', ...];`
    for i, tok in enumerate(tokens):
        if tok == "const" and i + 1 < len(tokens) and tokens[i + 1] == name:
            j = i + 2
            while j < len(tokens) and tokens[j] != "=":
                j += 1
            if j >= len(tokens):
                break
            j += 1
            if tokens[j] != "[":
                break
            j += 1
            chars: list[str] = []
            while j < len(tokens) and tokens[j] != "]":
                if tokens[j] == ",":
                    j += 1
                    continue
                if tokens[j].startswith("'"):
                    value = ast.literal_eval(tokens[j])
                    if not isinstance(value, str):
                        raise ValueError(f"bad char literal {tokens[j]}")
                    chars.append(value)
                j += 1
            return "".join(chars)
    raise ValueError(f"const {name} not found in proof")



def enum_variants(tokens: list[str], name: str) -> list[str]:
    for i, tok in enumerate(tokens):
        if tok == "enum" and i + 1 < len(tokens) and tokens[i + 1] == name:
            j = i + 2
            while j < len(tokens) and tokens[j] != "{":
                j += 1
            j += 1
            depth = 1
            variants: list[str] = []
            expect_name = True
            while j < len(tokens) and depth:
                t = tokens[j]
                if t == "{":
                    depth += 1
                elif t == "}":
                    depth -= 1
                    if depth == 0:
                        break
                elif depth == 1:
                    if t == ",":
                        expect_name = True
                    elif expect_name and re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", t):
                        variants.append(t)
                        expect_name = False
                    else:
                        expect_name = False
                j += 1
            return variants
    raise ValueError(f"enum {name} not found")


def int_const(tokens: list[str], name: str) -> str:
    for i, tok in enumerate(tokens):
        if tok == "const" and i + 1 < len(tokens) and tokens[i + 1] == name:
            j = i + 2
            while j < len(tokens) and tokens[j] != "=":
                j += 1
            if j + 1 < len(tokens):
                return tokens[j + 1]
    raise ValueError(f"const {name} not found")


def main() -> int:
    if sys.argv[1:] == ["--print-requires"]:
        # Prints the `requires` clauses of every proven function, to fill REQUIRES_ALLOWLIST.
        for proof_file, _source_file, name, _rename, _rewrites in TARGETS:
            tokens = tokenize((ROOT / "proofs" / "verus" / proof_file).read_text())
            for clause in function_requires(tokens, name):
                print(f'    ("{proof_file}", "{name}"): ... {show(clause)}')
        return 0
    failed = False
    for proof_file, source_file, name, rename, rewrites in TARGETS:
        proof_path = ROOT / "proofs" / "verus" / proof_file
        source_path = source_path_for(source_file)
        proof_tokens = tokenize(proof_path.read_text())
        source_tokens = tokenize(source_path.read_text())
        try:
            proof_body = normalize_proof_body(
                find_function_body(proof_tokens, name, proof=True), rename, rewrites
            )
            source_name = SOURCE_NAME.get((proof_file, name), name)
            source_body = find_function_body(source_tokens, source_name, proof=False)
        except ValueError as error:
            failed = True
            print(f"NOT FOUND: {error} ({name}, {source_file} -> proofs/verus/{proof_file})", file=sys.stderr)
            continue
        if not check_requires(proof_file, name, proof_tokens):
            failed = True
        if proof_body == source_body:
            print(f"copy ok: {name} ({source_file} -> proofs/verus/{proof_file})")
        else:
            failed = True
            print(
                f"COPY MISMATCH: {name} ({source_file} -> proofs/verus/{proof_file})",
                file=sys.stderr,
            )
            print(f"  source: {show(source_body)}", file=sys.stderr)
            print(f"  proof:  {show(proof_body)}", file=sys.stderr)
    # Verified helpers that are not copies of one source function carry no precondition either.
    for proof_file, name in EXTRA_REQUIRES_CHECKED:
        tokens = tokenize((ROOT / "proofs" / "verus" / proof_file).read_text())
        try:
            if not check_requires(proof_file, name, tokens):
                failed = True
        except ValueError as error:
            failed = True
            print(f"NOT FOUND: {error} (proofs/verus/{proof_file})", file=sys.stderr)

    for proof_file, source_file, name in CONSTANTS:
        proof_path = ROOT / "proofs" / "verus" / proof_file
        source_path = source_path_for(source_file)
        try:
            source_value = const_value_in_source(source_path.read_text(), name)
            proof_value = const_value_in_proof(tokenize(proof_path.read_text()), name)
        except ValueError as error:
            failed = True
            print(f"NOT FOUND: {error} ({name}, {source_file} -> proofs/verus/{proof_file})", file=sys.stderr)
            continue
        if source_value == proof_value:
            print(f"const ok: {name} ({source_file} -> proofs/verus/{proof_file})")
        else:
            failed = True
            print(
                f"CONST MISMATCH: {name} ({source_file} -> proofs/verus/{proof_file})",
                file=sys.stderr,
            )
            print(f"  source: {source_value!r}", file=sys.stderr)
            print(f"  proof:  {proof_value!r}", file=sys.stderr)
    for proof_file, proof_name, source_file, source_name in BODY_PAIRS:
        proof_tokens = tokenize((ROOT / "proofs" / "verus" / proof_file).read_text())
        source_tokens = tokenize(source_path_for(source_file).read_text())
        try:
            proof_body = find_function_body(proof_tokens, proof_name, proof=True)
            source_body = find_function_body(source_tokens, source_name, proof=False)
        except ValueError as error:
            failed = True
            print(f"NOT FOUND: {error} ({proof_name} vs {source_file}:{source_name})", file=sys.stderr)
            continue
        if proof_body == source_body:
            print(f"helper body ok: {proof_name} ({source_file}:{source_name} -> proofs/verus/{proof_file})")
        else:
            failed = True
            print(f"HELPER MISMATCH: {proof_name} vs {source_file}:{source_name}", file=sys.stderr)
            print(f"  source: {show(source_body)}", file=sys.stderr)
            print(f"  proof:  {show(proof_body)}", file=sys.stderr)
    for proof_file, proof_enum, source_file, source_enum in ENUMS:
        try:
            proof_variants = enum_variants(tokenize((ROOT / "proofs" / "verus" / proof_file).read_text()), proof_enum)
            source_variants = enum_variants(tokenize(source_path_for(source_file).read_text()), source_enum)
        except ValueError as error:
            failed = True
            print(f"NOT FOUND: {error} ({proof_enum} vs {source_file}:{source_enum})", file=sys.stderr)
            continue
        if proof_variants == source_variants:
            print(f"enum ok: {proof_enum} ({source_file}:{source_enum} -> proofs/verus/{proof_file})")
        else:
            failed = True
            print(f"ENUM MISMATCH: {proof_enum} vs {source_file}:{source_enum}", file=sys.stderr)
            print(f"  source: {source_variants}", file=sys.stderr)
            print(f"  proof:  {proof_variants}", file=sys.stderr)
    for proof_file, proof_name, source_file, source_name in INT_CONSTANTS:
        try:
            proof_value = int_const(tokenize((ROOT / "proofs" / "verus" / proof_file).read_text()), proof_name)
            source_value = int_const(tokenize(source_path_for(source_file).read_text()), source_name)
        except ValueError as error:
            failed = True
            print(f"NOT FOUND: {error} ({proof_name} vs {source_file}:{source_name})", file=sys.stderr)
            continue
        if proof_value == source_value:
            print(f"int const ok: {proof_name} ({source_file}:{source_name} -> proofs/verus/{proof_file})")
        else:
            failed = True
            print(f"INT CONST MISMATCH: {proof_name} vs {source_file}:{source_name}", file=sys.stderr)
            print(f"  source: {source_value}", file=sys.stderr)
            print(f"  proof:  {proof_value}", file=sys.stderr)
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
