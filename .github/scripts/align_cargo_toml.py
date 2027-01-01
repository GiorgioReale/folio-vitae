#!/usr/bin/env python3
"""Raise direct Cargo.toml requirements to the versions resolved in Cargo.lock."""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

PACKAGE_HEADER = "[[package]]"
ROOT_NAME_RE = re.compile(r'^name\s*=\s*"([^"]+)"\s*$')
ROOT_VERSION_RE = re.compile(r'^version\s*=\s*"([^"]+)"\s*$')
DEP_LINE_RE = re.compile(r'^"([^"]+)"\s*,?\s*$')
MANIFEST_DEP_RE = re.compile(r"^([A-Za-z0-9_-]+)\s*=\s*(.+)$")
INLINE_VERSION_RE = re.compile(r'(version\s*=\s*")([^"]+)(")')
TABLE_RE = re.compile(r"^\[([^\]]+)\]\s*$")
ALIGN_TABLES = {"dependencies", "dev-dependencies"}


def parse_lockfile(lock_path: Path) -> tuple[str, dict[str, str]]:
    packages: list[dict[str, object]] = []
    current: dict[str, object] | None = None
    in_deps = False

    for raw_line in lock_path.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if line == PACKAGE_HEADER:
            if current is not None:
                packages.append(current)
            current = {"name": None, "version": None, "source": None, "dependencies": []}
            in_deps = False
            continue
        if current is None:
            continue
        if in_deps:
            if line == "]":
                in_deps = False
                continue
            match = DEP_LINE_RE.match(line)
            if match:
                current["dependencies"].append(match.group(1))
            continue
        if line == "dependencies = [":
            in_deps = True
            continue
        if current["name"] is None:
            match = ROOT_NAME_RE.match(line)
            if match:
                current["name"] = match.group(1)
                continue
        if current["version"] is None:
            match = ROOT_VERSION_RE.match(line)
            if match:
                current["version"] = match.group(1)
                continue
        if line.startswith("source = "):
            current["source"] = line

    if current is not None:
        packages.append(current)

    root = next(
        (
            package
            for package in packages
            if package["name"] and package["source"] is None
        ),
        None,
    )
    if root is None:
        raise SystemExit(f"could not find the root package in {lock_path}")

    versions_by_name: dict[str, list[str]] = {}
    for package in packages:
        name = package["name"]
        version = package["version"]
        if isinstance(name, str) and isinstance(version, str):
            versions_by_name.setdefault(name, []).append(version)

    resolved: dict[str, str] = {}
    for dep in root["dependencies"]:
        parts = str(dep).split()
        name = parts[0]
        if len(parts) > 1:
            resolved[name] = parts[1]
            continue
        versions = versions_by_name.get(name, [])
        unique_versions = sorted(set(versions))
        if len(unique_versions) != 1:
            raise SystemExit(
                f"could not resolve a unique locked version for direct dependency {name}"
            )
        resolved[name] = unique_versions[0]

    root_name = root["name"]
    if not isinstance(root_name, str):
        raise SystemExit(f"root package in {lock_path} is missing a name")
    return root_name, resolved


def replace_manifest_version(block: str, new_version: str) -> str:
    if "version" in block:
        updated, count = INLINE_VERSION_RE.subn(rf"\g<1>{new_version}\g<3>", block, count=1)
        if count != 1:
            raise SystemExit(f"could not update version in dependency block:\n{block}")
        return updated

    match = re.match(r'^([A-Za-z0-9_-]+\s*=\s*)"([^"]+)"(.*)$', block, flags=re.S)
    if not match:
        raise SystemExit(f"could not update version in dependency declaration:\n{block}")
    return f'{match.group(1)}"{new_version}"{match.group(3)}'


def align_manifest(manifest_text: str, resolved: dict[str, str]) -> tuple[str, list[str]]:
    lines = manifest_text.splitlines(keepends=True)
    output: list[str] = []
    changes: list[str] = []
    table = ""
    index = 0

    while index < len(lines):
        line = lines[index]
        stripped = line.strip()
        table_match = TABLE_RE.match(stripped)
        if table_match:
            table = table_match.group(1)
            output.append(line)
            index += 1
            continue

        dep_match = MANIFEST_DEP_RE.match(stripped) if table in ALIGN_TABLES else None
        if not dep_match:
            output.append(line)
            index += 1
            continue

        name = dep_match.group(1)
        block_lines = [line]
        brace_depth = line.count("{") - line.count("}")
        while brace_depth > 0 and index + 1 < len(lines):
            index += 1
            next_line = lines[index]
            block_lines.append(next_line)
            brace_depth += next_line.count("{") - next_line.count("}")

        block = "".join(block_lines)
        locked = resolved.get(name)
        if locked is None:
            output.extend(block_lines)
            index += 1
            continue

        current = None
        version_match = INLINE_VERSION_RE.search(block)
        if version_match:
            current = version_match.group(2)
        else:
            string_match = re.search(r'=\s*"([^"]+)"', block)
            if string_match:
                current = string_match.group(1)

        if current == locked:
            output.extend(block_lines)
            index += 1
            continue

        updated = replace_manifest_version(block, locked)
        output.append(updated)
        changes.append(f"{name}: {current} -> {locked}")
        index += 1

    return "".join(output), changes


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--manifest", default="Cargo.toml", type=Path)
    parser.add_argument("--lockfile", default="Cargo.lock", type=Path)
    parser.add_argument(
        "--check",
        action="store_true",
        help="exit with status 1 if Cargo.toml is not aligned with Cargo.lock",
    )
    args = parser.parse_args()

    _, resolved = parse_lockfile(args.lockfile)
    original = args.manifest.read_text(encoding="utf-8")
    updated, changes = align_manifest(original, resolved)

    if not changes:
        print("Cargo.toml requirements already match Cargo.lock")
        return 0

    for change in changes:
        print(change)

    if args.check:
        return 1

    args.manifest.write_text(updated, encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
