#!/usr/bin/env python3
"""Fail when a model-id literal sits outside the matrix."""

from __future__ import annotations

import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
FILES = (
    "crates/wiremux/src/map/messages.rs",
    "crates/wiremux/src/map/chat.rs",
    "crates/wiremux/src/map/gemini.rs",
    "crates/wiremux/src/map/responses.rs",
    "crates/wiremux/src/map/converse.rs",
    "crates/wiremux/src/map/mod.rs",
)

# Whole strings only. A longer string that starts with one of these still fails.
ALLOW = {
    "o-series and gpt-5 Chat Completions reject temperature",
    "o-series and gpt-5 Chat Completions reject top_p",
    "o3 and o4-mini Chat Completions reject stop",
    "gpt-5 family Chat Completions reject logprobs unless gpt-5.1 or gpt-5.2 reasoning effort is none",
    "gpt-5 family Responses reject temperature unless gpt-5.1 or gpt-5.2 reasoning effort is none",
    "gpt-5 family Responses reject top_p unless gpt-5.1 or gpt-5.2 reasoning effort is none",
    "gpt-5 family Responses reject top_logprobs unless gpt-5.1 or gpt-5.2 reasoning effort is none",
    "claude-opus-4-7",
    "sxs-claude-opus-4-7",
    "myclaude-opus-4-7",
    "sxs-claude-opus-4-70",
    "o3",
    "pre-sxs-o3",
    "o30",
    "o3-",
}

SUBSTRINGS = ("claude-", "gpt-5", "o3", "o4-mini", "o1-", "gemini-")


def is_hit(value: str) -> bool:
    if any(needle in value for needle in SUBSTRINGS):
        return True
    if value in {"o1", "o4"}:
        return True
    return value == "o4-" or value.startswith("o4-")


def _unescape(body: str) -> str:
    out: list[str] = []
    i = 0
    while i < len(body):
        if body[i] != "\\" or i + 1 >= len(body):
            out.append(body[i])
            i += 1
            continue
        nxt = body[i + 1]
        simple = {"n": "\n", "t": "\t", "r": "\r", "\\": "\\", '"': '"', "'": "'", "0": "\0"}
        if nxt in simple:
            out.append(simple[nxt])
            i += 2
            continue
        out.append(nxt)
        i += 2
    return "".join(out)


def _line_at(text: str, index: int) -> int:
    return text.count("\n", 0, index) + 1


def iter_strings(text: str):
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        if ch == "/" and i + 1 < n and text[i + 1] == "/":
            i += 2
            while i < n and text[i] != "\n":
                i += 1
            continue
        if ch == "/" and i + 1 < n and text[i + 1] == "*":
            i += 2
            while i + 1 < n and not (text[i] == "*" and text[i + 1] == "/"):
                i += 1
            i = min(n, i + 2)
            continue
        if i > 0 and (text[i - 1].isalnum() or text[i - 1] == "_"):
            i += 1
            continue
        parsed = _parse_string(text, i)
        if parsed is None:
            i += 1
            continue
        value, end = parsed
        yield _line_at(text, i), value
        i = end


def _parse_string(text: str, i: int):
    prefix = ""
    for candidate in ("br", "cr", "b", "c", "r"):
        if text.startswith(candidate, i):
            prefix = candidate
            break
    rest = i + len(prefix)
    if "r" in prefix:
        hashes = 0
        while rest < len(text) and text[rest] == "#":
            hashes += 1
            rest += 1
        if rest >= len(text) or text[rest] != '"':
            return None
        rest += 1
        start = rest
        closer = '"' + ("#" * hashes)
        while rest < len(text) and not text.startswith(closer, rest):
            rest += 1
        if rest >= len(text):
            return None
        return text[start:rest], rest + len(closer)
    if rest >= len(text) or text[rest] != '"':
        return None
    rest += 1
    start = rest
    while rest < len(text):
        if text[rest] == "\\":
            rest += 2
            continue
        if text[rest] == '"':
            return _unescape(text[start:rest]), rest + 1
        rest += 1
    return None


def main() -> int:
    failures: list[str] = []
    for rel in FILES:
        path = ROOT / rel
        if not path.is_file():
            print(f"{rel}:0:missing file", file=sys.stderr)
            return 1
        text = path.read_text(encoding="utf-8")
        for line, value in iter_strings(text):
            if is_hit(value) and value not in ALLOW:
                failures.append(f"{rel}:{line}:{value}")
    if failures:
        print("\n".join(failures))
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
