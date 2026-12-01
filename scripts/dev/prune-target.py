#!/usr/bin/env python3
"""Safely prune stale historical artifacts in Cargo's `target/` directory.

Reclaims disk space accumulated from old crate hashes, removed test binaries,
stale incremental sessions, and top-level scratch directories while preserving
active `debug` (`check`, `clippy`, `build`, `test`) and `release` build caches
as well as all native `build/` script outputs.

Usage:
  python3 scripts/dev/prune-target.py --dry-run
  python3 scripts/dev/prune-target.py --apply
  python3 scripts/dev/prune-target.py --apply --keep-debug-hashes 3
"""

from __future__ import annotations

import argparse
from collections import defaultdict
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys

ARTIFACT_RE = re.compile(r"^(?:lib)?(.+)-([0-9a-f]{16})(\..+)?$")
PRESERVE_TOP = {"debug", "release", "dist", "CACHEDIR.TAG"}


def run_json(cmd: list[str], cwd: Path) -> dict:
    out = subprocess.check_output(cmd, cwd=cwd, text=True)
    return json.loads(out)


def workspace_and_valid_stems(repo_root: Path) -> tuple[set[str], set[str], set[str]]:
    ws_meta = run_json(
        ["cargo", "metadata", "--no-deps", "--format-version=1"], repo_root
    )
    ws_stems: set[str] = set()
    ws_examples: set[str] = set()
    for pkg in ws_meta["packages"]:
        ws_stems.add(pkg["name"].replace("-", "_"))
        for target in pkg["targets"]:
            stem = target["name"].replace("-", "_")
            ws_stems.add(stem)
            if "example" in target["kind"]:
                ws_examples.add(stem)

    full_meta = run_json(["cargo", "metadata", "--format-version=1"], repo_root)
    valid_stems: set[str] = set()
    for pkg in full_meta["packages"]:
        valid_stems.add(pkg["name"].replace("-", "_"))
        for target in pkg["targets"]:
            valid_stems.add(target["name"].replace("-", "_"))

    return ws_stems, ws_examples, valid_stems


def top_hardlink_hashes(profile_dir: Path) -> set[str]:
    deps_dir = profile_dir / "deps"
    if not deps_dir.is_dir():
        return set()
    inos: set[int] = set()
    for entry in os.scandir(profile_dir):
        if entry.is_file(follow_symlinks=False):
            try:
                inos.add(entry.stat(follow_symlinks=False).st_ino)
            except OSError:
                pass
    hashes: set[str] = set()
    for entry in os.scandir(deps_dir):
        if not entry.is_file(follow_symlinks=False):
            continue
        try:
            if entry.stat(follow_symlinks=False).st_ino in inos:
                m = ARTIFACT_RE.match(entry.name)
                if m:
                    hashes.add(m.group(2))
        except OSError:
            pass
    return hashes


def dir_size(path: Path) -> int:
    total = 0
    for root, _, files in os.walk(path):
        for name in files:
            try:
                total += os.stat(os.path.join(root, name)).st_size
            except OSError:
                pass
    return total


def prune_deps(
    profile_dir: Path,
    ws_stems: set[str],
    valid_stems: set[str],
    always_keep_hashes: set[str],
    ws_keep_per_kind: int,
    tp_keep_per_kind: int,
    keep_all_tp: bool,
    apply: bool,
) -> tuple[set[str], int, int]:
    deps_dir = profile_dir / "deps"
    if not deps_dir.is_dir():
        return set(always_keep_hashes), 0, 0

    by_crate: dict[str, dict[str, list[tuple[Path, str, int, float]]]] = defaultdict(
        lambda: defaultdict(list)
    )
    for entry in os.scandir(deps_dir):
        if not entry.is_file(follow_symlinks=False):
            continue
        m = ARTIFACT_RE.match(entry.name)
        if not m:
            continue
        crate, unit_hash, ext = m.group(1), m.group(2), m.group(3) or ""
        try:
            st = entry.stat(follow_symlinks=False)
        except OSError:
            continue
        by_crate[crate][unit_hash].append((Path(entry.path), ext, st.st_size, st.st_mtime))

    kept_hashes = set(always_keep_hashes)
    reclaimed_bytes = 0
    deleted_files = 0
    kind_checks = [
        lambda items: any(ext == ".rlib" for _, ext, _, _ in items),
        lambda items: any(ext == ".rmeta" for _, ext, _, _ in items),
        lambda items: any(ext == ".so" for _, ext, _, _ in items),
        lambda items: any(ext == "" for _, ext, _, _ in items),
    ]

    for crate, hashes in by_crate.items():
        selected = {h for h in hashes if h in always_keep_hashes}
        if crate in ws_stems:
            for check in kind_checks:
                cands = [
                    (max(mt for _, _, _, mt in items), h)
                    for h, items in hashes.items()
                    if check(items)
                ]
                cands.sort(reverse=True)
                for _, h in cands[:ws_keep_per_kind]:
                    selected.add(h)
        elif crate in valid_stems:
            if keep_all_tp:
                selected.update(hashes.keys())
            else:
                for check in kind_checks:
                    cands = [
                        (max(mt for _, _, _, mt in items), h)
                        for h, items in hashes.items()
                        if check(items)
                    ]
                    cands.sort(reverse=True)
                    for _, h in cands[:tp_keep_per_kind]:
                        selected.add(h)

        for unit_hash, items in hashes.items():
            if unit_hash in selected:
                kept_hashes.add(unit_hash)
            else:
                for path, _, sz, _ in items:
                    reclaimed_bytes += sz
                    deleted_files += 1
                    if apply:
                        try:
                            path.unlink()
                        except OSError:
                            pass

    return kept_hashes, deleted_files, reclaimed_bytes


def prune_fingerprints(
    profile_dir: Path, kept_hashes: set[str], apply: bool
) -> tuple[int, int]:
    fp_dir = profile_dir / ".fingerprint"
    if not fp_dir.is_dir():
        return 0, 0
    deleted_dirs = 0
    reclaimed_bytes = 0
    for entry in os.scandir(fp_dir):
        if not entry.is_dir(follow_symlinks=False):
            continue
        unit_hash = entry.name.rsplit("-", 1)[-1]
        if unit_hash in kept_hashes:
            continue
        try:
            children = os.listdir(entry.path)
        except OSError:
            continue
        if any("build-script" in name for name in children):
            continue
        deleted_dirs += 1
        reclaimed_bytes += dir_size(Path(entry.path))
        if apply:
            shutil.rmtree(entry.path, ignore_errors=True)
    return deleted_dirs, reclaimed_bytes


def prune_incremental(
    profile_dir: Path, ws_stems: set[str], keep_per_ws_stem: int, apply: bool
) -> tuple[int, int]:
    incr_dir = profile_dir / "incremental"
    if not incr_dir.is_dir():
        return 0, 0
    by_stem: dict[str, list[tuple[float, Path]]] = defaultdict(list)
    for entry in os.scandir(incr_dir):
        if not entry.is_dir(follow_symlinks=False):
            continue
        stem = entry.name.rsplit("-", 1)[0]
        try:
            mt = entry.stat(follow_symlinks=False).st_mtime
        except OSError:
            continue
        by_stem[stem].append((mt, Path(entry.path)))

    deleted_dirs = 0
    reclaimed_bytes = 0
    for stem, entries in by_stem.items():
        entries.sort(reverse=True)
        keep_n = keep_per_ws_stem if stem in ws_stems else 0
        for _, path in entries[keep_n:]:
            deleted_dirs += 1
            reclaimed_bytes += dir_size(path)
            if apply:
                shutil.rmtree(path, ignore_errors=True)
    return deleted_dirs, reclaimed_bytes


def prune_examples(
    profile_dir: Path, ws_examples: set[str], apply: bool
) -> tuple[int, int]:
    ex_dir = profile_dir / "examples"
    if not ex_dir.is_dir():
        return 0, 0
    by_stem: dict[str, dict[str, list[tuple[Path, float, int]]]] = defaultdict(
        lambda: defaultdict(list)
    )
    for entry in os.scandir(ex_dir):
        if not entry.is_file(follow_symlinks=False):
            continue
        m = ARTIFACT_RE.match(entry.name)
        if not m:
            continue
        stem, unit_hash = m.group(1), m.group(2)
        try:
            st = entry.stat(follow_symlinks=False)
        except OSError:
            continue
        by_stem[stem][unit_hash].append((Path(entry.path), st.st_mtime, st.st_size))

    deleted_files = 0
    reclaimed_bytes = 0
    for stem, hashes in by_stem.items():
        cands = [
            (max(mt for _, mt, _ in items), h) for h, items in hashes.items()
        ]
        cands.sort(reverse=True)
        keep_hashes = {h for _, h in cands[:1]} if stem in ws_examples else set()
        for h, items in hashes.items():
            if h in keep_hashes:
                continue
            for path, _, sz in items:
                deleted_files += 1
                reclaimed_bytes += sz
                if apply:
                    try:
                        path.unlink()
                    except OSError:
                        pass
    return deleted_files, reclaimed_bytes


def prune_scratch(target_dir: Path, apply: bool) -> tuple[int, int]:
    deleted = 0
    reclaimed = 0
    for entry in os.scandir(target_dir):
        if entry.name in PRESERVE_TOP:
            continue
        path = Path(entry.path)
        deleted += 1
        if entry.is_dir(follow_symlinks=False):
            reclaimed += dir_size(path)
            if apply:
                shutil.rmtree(path, ignore_errors=True)
        else:
            try:
                reclaimed += entry.stat(follow_symlinks=False).st_size
            except OSError:
                pass
            if apply:
                try:
                    path.unlink()
                except OSError:
                    pass
    return deleted, reclaimed


def fmt_gib(num_bytes: int) -> str:
    return f"{num_bytes / (1024**3):.2f} GiB"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--dry-run",
        action="store_true",
        default=True,
        help="Report reclaimable artifacts without deleting anything (default).",
    )
    mode.add_argument(
        "--apply",
        action="store_true",
        help="Delete stale artifacts while preserving active debug and release caches.",
    )
    parser.add_argument(
        "--target-dir",
        type=Path,
        default=None,
        help="Target directory to prune (defaults to <repo>/target or $CARGO_TARGET_DIR).",
    )
    parser.add_argument(
        "--keep-debug-hashes",
        type=int,
        default=5,
        help="Newest hashes to keep per artifact kind in target/debug/deps (default: 5).",
    )
    parser.add_argument(
        "--keep-debug-incremental",
        type=int,
        default=2,
        help="Newest incremental sessions to keep per workspace crate in target/debug/incremental (default: 2).",
    )
    args = parser.parse_args()

    repo_root = Path(__file__).resolve().parents[2]
    target_dir = args.target_dir or Path(
        os.environ.get("CARGO_TARGET_DIR", str(repo_root / "target"))
    )
    if not target_dir.is_dir():
        print(f"No target directory at {target_dir}; nothing to prune.")
        return 0

    apply = bool(args.apply)
    ws_stems, ws_examples, valid_stems = workspace_and_valid_stems(repo_root)

    total_reclaimed = 0
    action = "DELETED" if apply else "WOULD DELETE"

    scratch_n, scratch_b = prune_scratch(target_dir, apply)
    total_reclaimed += scratch_b
    print(f"[scratch] {action} {scratch_n} top-level items ({fmt_gib(scratch_b)})")

    debug_dir = target_dir / "debug"
    if debug_dir.is_dir():
        top_hashes = top_hardlink_hashes(debug_dir)
        kept_h, deps_n, deps_b = prune_deps(
            debug_dir,
            ws_stems,
            valid_stems,
            top_hashes,
            ws_keep_per_kind=args.keep_debug_hashes,
            tp_keep_per_kind=args.keep_debug_hashes,
            keep_all_tp=False,
            apply=apply,
        )
        fp_n, fp_b = prune_fingerprints(debug_dir, kept_h, apply)
        inc_n, inc_b = prune_incremental(
            debug_dir, ws_stems, args.keep_debug_incremental, apply
        )
        ex_n, ex_b = prune_examples(debug_dir, ws_examples, apply)
        total_reclaimed += deps_b + fp_b + inc_b + ex_b
        print(
            f"[debug] {action} deps={deps_n} ({fmt_gib(deps_b)}), "
            f"fingerprints={fp_n} ({fmt_gib(fp_b)}), "
            f"incremental={inc_n} ({fmt_gib(inc_b)}), "
            f"examples={ex_n} ({fmt_gib(ex_b)})"
        )

    release_dir = target_dir / "release"
    if release_dir.is_dir():
        top_hashes = top_hardlink_hashes(release_dir)
        kept_h, deps_n, deps_b = prune_deps(
            release_dir,
            ws_stems,
            valid_stems,
            top_hashes,
            ws_keep_per_kind=1,
            tp_keep_per_kind=100,
            keep_all_tp=True,
            apply=apply,
        )
        fp_n, fp_b = prune_fingerprints(release_dir, kept_h, apply)
        inc_n, inc_b = prune_incremental(release_dir, ws_stems, 1, apply)
        ex_n, ex_b = prune_examples(release_dir, ws_examples, apply)
        total_reclaimed += deps_b + fp_b + inc_b + ex_b
        print(
            f"[release] {action} deps={deps_n} ({fmt_gib(deps_b)}), "
            f"fingerprints={fp_n} ({fmt_gib(fp_b)}), "
            f"incremental={inc_n} ({fmt_gib(inc_b)}), "
            f"examples={ex_n} ({fmt_gib(ex_b)})"
        )

    print(f"Total {action.lower()}: {fmt_gib(total_reclaimed)}")
    if not apply:
        print("Re-run with --apply to actually delete these stale artifacts.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
