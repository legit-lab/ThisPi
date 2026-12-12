"""Compare ohmyrust findings with ThisPi's inherited inventory."""

import argparse
from collections import Counter
from hashlib import sha256
import json
from pathlib import Path, PurePosixPath
import re
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[1]
BASELINE = ROOT / ".ohmyrust" / "audit-baseline.sha256"
VERSION = "ohmyrust v0.5.0"
HEADER = f"# ThisPi audit baseline v1 ({VERSION})"
FILE_RULES = {"CLONE_DENSITY", "LARGE_FILE_LOC"}


def fingerprint(finding, source_lines):
    path = PurePosixPath(finding["file"].replace("\\", "/"))
    if path.is_absolute() or ".." in path.parts:
        raise ValueError(f"Unexpected audit path {path}")
    rule = finding["rule"]
    fields = [path.as_posix(), rule, finding["severity"], finding["scope"]]
    if rule not in FILE_RULES:
        if path not in source_lines:
            source_lines[path] = (ROOT / path).read_text(encoding="utf-8").split("\n")
        line = finding["line"]
        if not 1 <= line <= len(source_lines[path]):
            raise ValueError(f"Invalid audit line {line} for {path}")
        fields.extend([source_lines[path][line - 1].strip(), finding["message"]])
    return sha256(json.dumps(fields, ensure_ascii=False).encode("utf-8")).hexdigest()


def load_baseline():
    header, *entries = BASELINE.read_text(encoding="ascii").splitlines()
    if header != HEADER or any(not re.fullmatch(r"[0-9a-f]{64}", entry) for entry in entries):
        raise ValueError("Invalid audit baseline format")
    return Counter(entries)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    options = parser.add_mutually_exclusive_group()
    options.add_argument("--initialize", action="store_true", help="Create the first baseline only")
    options.add_argument("--prune", action="store_true", help="Remove resolved baseline entries only")
    options.add_argument("--strict", action="store_true", help="Fail on all current findings")
    args = parser.parse_args()

    version = subprocess.check_output(["ohmyrust", "--version"], text=True).strip()
    if version != VERSION:
        raise ValueError(f"Expected {VERSION}, found {version}")
    scan = subprocess.run(["ohmyrust", "audit", "--cwd", ".", "--json"], cwd=ROOT, capture_output=True)
    if scan.returncode not in (0, 2):
        raise ValueError(f"ohmyrust audit exited {scan.returncode}: {scan.stderr.decode(errors='replace')}")
    report = json.loads(scan.stdout)
    findings = report["findings"]
    severities = Counter(finding["severity"] for finding in findings)
    expected = {"error": report["errors"], "warn": report["warnings"]}
    if report["exit_code"] != scan.returncode or severities != Counter(expected):
        raise ValueError("Inconsistent ohmyrust audit report")
    if report["waived_count"]:
        raise ValueError("Audit contains waivers. Review the raw report before using the baseline.")

    source_lines = {}
    fingerprints = [fingerprint(finding, source_lines) for finding in findings]
    current = Counter(fingerprints)
    print(f"ohmyrust exit {scan.returncode}: {report['errors']} errors, {report['warnings']} warnings")
    if args.initialize:
        with BASELINE.open("x", encoding="ascii", newline="\n") as stream:
            stream.write(HEADER + "\n" + "".join(f"{entry}\n" for entry in sorted(fingerprints)))
        return 0

    baseline = load_baseline()
    introduced = current - baseline
    resolved = baseline - current
    print(f"Inherited: {(baseline & current).total()}, new: {introduced.total()}, resolved: {resolved.total()}")
    has_new_findings = bool(introduced)
    for finding, entry in zip(findings, fingerprints):
        if introduced[entry]:
            print(f"{finding['file']}:{finding['line']}: {finding['severity']} {finding['rule']}: {finding['message']}")
            introduced[entry] -= 1
    if has_new_findings:
        return 2
    if args.prune and resolved:
        replacement = BASELINE.with_suffix(".tmp")
        with replacement.open("x", encoding="ascii", newline="\n") as stream:
            stream.write(HEADER + "\n" + "".join(f"{entry}\n" for entry in sorted(fingerprints)))
        replacement.replace(BASELINE)
    elif resolved and not args.strict:
        print("Prune resolved entries with --prune so a later reintroduction fails the check.")
        return 2
    return 2 if args.strict and findings else 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        sys.exit(f"Audit baseline check failed: {error}")
