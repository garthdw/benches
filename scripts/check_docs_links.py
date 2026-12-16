"""Fails on a relative Markdown link or image, in the given files or the
Markdown files under the given folders, whose target file or heading anchor
doesn't exist. Anchors are slugged as GitHub and Hugo's `github` style slug
them.

Usage: check_docs_links.py PATH...
"""
import os
import re
import sys

LINK = re.compile(r"\[[^\]]*\]\(([^)\s]+)\)")
HEADING = re.compile(r"^#{1,6}\s+(.*?)\s*#*\s*$")
FENCE = re.compile(r"^\s*(```|~~~)")
INLINE_CODE = re.compile(r"`[^`]*`")


def slug(heading):
    text = re.sub(r"\[([^\]]*)\]\([^)]*\)", r"\1", heading).replace("`", "")
    text = re.sub(r"[^\w\- ]", "", text.lower())
    return text.replace(" ", "-")


def lines_outside_code(path):
    with open(path, encoding="utf-8") as file:
        fenced = False
        for number, line in enumerate(file, 1):
            if FENCE.match(line):
                fenced = not fenced
            elif not fenced:
                yield number, line


def anchors(path, cache={}):
    if path not in cache:
        counts, found = {}, set()
        for _, line in lines_outside_code(path):
            match = HEADING.match(line)
            if match:
                base = slug(match.group(1))
                count = counts.get(base, 0)
                counts[base] = count + 1
                found.add(f"{base}-{count}" if count else base)
        cache[path] = found
    return cache[path]


def check(path):
    errors = []
    for number, line in lines_outside_code(path):
        for target in LINK.findall(INLINE_CODE.sub("", line)):
            if re.match(r"[a-z]+:", target):
                continue
            file, _, anchor = target.partition("#")
            resolved = os.path.normpath(os.path.join(os.path.dirname(path), file)) if file else path
            if not os.path.exists(resolved):
                errors.append(f"{path}:{number}: no file {target}")
            elif anchor and resolved.endswith(".md") and anchor not in anchors(resolved):
                errors.append(f"{path}:{number}: no heading #{anchor} in {resolved}")
    return errors


def markdown_files(paths):
    for path in paths:
        if os.path.isdir(path):
            for root, _, names in os.walk(path):
                yield from (os.path.join(root, n) for n in sorted(names) if n.endswith(".md"))
        else:
            yield path


errors = [e for path in markdown_files(sys.argv[1:]) for e in check(path)]
if errors:
    sys.exit("\n".join(errors))
