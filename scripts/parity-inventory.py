"""Write a one-row-per-SHA inventory of an upstream Pi package range."""

import argparse
from collections import Counter
import csv
import json
from pathlib import Path
import re
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[1]
AREAS = (
    ("Model catalog", r"/catalog/|model[-_]data|models-dev|models\.extra|/models(?:\.|/)"),
    ("Provider changes", r"^packages/ai/.*(?:/providers?/|/api/|auth|request|stream)|/providers?/"),
    ("Extension changes", r"extension|plugin|package-manager|/skills/|/virtual-modules"),
    ("Session changes", r"session|compaction|transcript|/conversation"),
    ("Tool changes", r"/tools?/|codemode|^packages/env/|/mcp/"),
    ("API changes", r"/api/|/rpc/|/protocol/|settings-schema|/types\.[cm]?ts|public-api"),
)


def git(directory, *args):
    return subprocess.run(
        ["git", "-C", str(directory), *args], check=True, capture_output=True, encoding="utf-8"
    ).stdout


def path_kind(path):
    if re.search(r"(?:^|/)(?:test|tests|__tests__|fixtures)(?:/|$)|\.(?:test|spec)\.", path):
        return "Tests"
    if re.search(r"\.mdx?$|(?:^|/)docs/", path):
        return "Documentation"
    return "code"


def classify(subject, paths):
    kinds = {path_kind(path) for path in paths}
    if kinds and "code" not in kinds:
        category = "Tests" if "Tests" in kinds else "Documentation"
        return category, []

    code = [path for path in paths if path_kind(path) == "code"]
    areas = [name for name, pattern in AREAS if any(re.search(pattern, path) for path in code)]
    kind = re.match(r"^([a-z]+)(?:\([^)]*\))?!?:", subject, re.IGNORECASE)
    kind = kind[1].lower() if kind else ""
    if kind == "fix" or subject.startswith("Revert "):
        return "Bug fixes", areas
    if kind in {"refactor", "perf", "build", "ci", "chore", "style"} or subject.startswith("Release v"):
        return "Refactoring / maintenance", areas
    return areas[0] if areas else "Runtime features", areas


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("upstream", type=Path)
    parser.add_argument("revision", help="Release tag or exact upstream revision")
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    parity = ROOT / "docs" / "parity"
    pin = json.loads((parity / "upstream.json").read_text(encoding="utf-8"))["syncedCommit"]
    allowlist = json.loads((parity / "allowlist.json").read_text(encoding="utf-8"))
    allowed = {entry["item"] for entry in allowlist["commits"]}
    markers = set(re.findall(r"\bupstream ([a-f0-9]{9})(?![a-f0-9])", git(ROOT, "log", "--format=%B").lower()))
    target = git(args.upstream, "rev-parse", "--verify", f"{args.revision}^{{commit}}").strip()
    git(args.upstream, "merge-base", "--is-ancestor", pin, target)
    history = git(
        args.upstream, "log", "--no-merges", "--no-renames", "--name-only",
        "--format=%x1e%H%x09%s%x1f%b%x1f", f"{pin}..{target}", "--", "packages",
    )

    counts = Counter()
    seen = set()
    with args.output.open("w", encoding="utf-8", newline="") as stream:
        output = csv.writer(stream, delimiter="\t", lineterminator="\n")
        output.writerow(["sha", "category", "affected areas", "commit evidence", "reverts", "subject"])
        for record in history.split("\x1e")[1:]:
            title, body, names = record.strip().split("\x1f", 2)
            sha, subject = title.split("\t", 1)
            if sha in seen:
                continue
            seen.add(sha)
            paths = [path for line in names.splitlines() if (path := line.strip())]
            category, areas = classify(subject, paths)
            if sha[:9] in markers:
                evidence = "Rust marker"
            elif sha[:9] in allowed:
                evidence = "allowlisted"
            else:
                evidence = "unreviewed"
            revert = re.search(r"This reverts commit ([a-f0-9]{40})", body)
            output.writerow([sha, category, ", ".join(areas), evidence, revert[1] if revert else "", subject])
            counts[category] += 1

    print(f"{pin}..{target}: {len(seen)} unique non-merge package commits", file=sys.stderr)
    for category, count in sorted(counts.items()):
        print(f"{category}: {count}", file=sys.stderr)


if __name__ == "__main__":
    main()
