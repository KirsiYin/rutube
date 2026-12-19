#!/usr/bin/env python3
"""Recursively bundles all non-system macOS dylibs into an .app bundle's Contents/Frameworks
and rewrites every Mach-O install name and LC_RPATH so zero Homebrew/system-external paths remain."""

import argparse
import os
import shutil
import stat
import subprocess
import sys
from collections import deque

SYSTEM_PREFIXES = (
    "/System/Library/",
    "/usr/lib/",
)

FALLBACK_SEARCH_DIRS = (
    "/opt/homebrew/lib",
    "/usr/local/lib",
)

NON_PORTABLE_RPATH_PREFIXES = (
    "/opt/homebrew",
    "/usr/local",
    "/Users/",
)


def is_non_portable_rpath(rpath: str) -> bool:
    return rpath.startswith(NON_PORTABLE_RPATH_PREFIXES)


def run(cmd: list[str]) -> str:
    res = subprocess.run(cmd, check=True, capture_output=True, text=True)
    return res.stdout


def is_system_lib(path: str) -> bool:
    return path.startswith(SYSTEM_PREFIXES)


def get_dependencies(macho_path: str) -> list[str]:
    out = run(["/usr/bin/otool", "-L", macho_path])
    deps: list[str] = []
    lines = out.splitlines()[1:]  # skip header line
    own_id: str | None = None
    if macho_path.endswith(".dylib") and lines:
        own_id = lines[0].strip().split(" (", 1)[0]
    for idx, line in enumerate(lines):
        dep = line.strip().split(" (", 1)[0]
        if not dep:
            continue
        if idx == 0 and own_id and dep == own_id and macho_path.endswith(".dylib"):
            continue
        deps.append(dep)
    return deps


def get_rpaths(macho_path: str) -> list[str]:
    out = run(["/usr/bin/otool", "-l", macho_path])
    rpaths: list[str] = []
    lines = out.splitlines()
    for i, line in enumerate(lines):
        if "cmd LC_RPATH" in line:
            for j in range(i + 1, min(i + 6, len(lines))):
                s = lines[j].strip()
                if s.startswith("path "):
                    rpath = s[len("path ") :].split(" (offset", 1)[0].strip()
                    rpaths.append(rpath)
                    break
    return rpaths


def resolve_dep_path(dep: str, loader_real_path: str, loader_rpaths: list[str]) -> str:
    if os.path.isabs(dep) and os.path.exists(dep):
        return os.path.realpath(dep)

    loader_dir = os.path.dirname(loader_real_path)

    if dep.startswith("@loader_path/"):
        rel = dep[len("@loader_path/") :]
        cand = os.path.join(loader_dir, rel)
        if os.path.exists(cand):
            return os.path.realpath(cand)

    if dep.startswith("@rpath/"):
        rel = dep[len("@rpath/") :]
        search_dirs: list[str] = []
        for rp in loader_rpaths:
            if rp.startswith("@loader_path"):
                rp_resolved = rp.replace("@loader_path", loader_dir, 1)
                search_dirs.append(rp_resolved)
            elif os.path.isabs(rp):
                search_dirs.append(rp)
        search_dirs.append(loader_dir)
        search_dirs.extend(FALLBACK_SEARCH_DIRS)

        for d in search_dirs:
            cand = os.path.join(d, rel)
            if os.path.exists(cand):
                return os.path.realpath(cand)

    # Last resort: look up basename in fallback Homebrew directories
    basename = os.path.basename(dep)
    for d in FALLBACK_SEARCH_DIRS:
        cand = os.path.join(d, basename)
        if os.path.exists(cand):
            return os.path.realpath(cand)

    raise FileNotFoundError(
        f"Could not resolve non-system dependency '{dep}' referenced by '{loader_real_path}'"
    )


def make_writable(path: str) -> None:
    st = os.stat(path)
    os.chmod(path, st.st_mode | stat.S_IWUSR | stat.S_IRUSR | stat.S_IXUSR)


def prepare_entry_binaries(app_path: str, binary_rel_paths: list[str]) -> list[str]:
    entry_binaries: list[str] = []
    for rel in binary_rel_paths:
        full = os.path.join(app_path, rel)
        if not os.path.exists(full):
            raise FileNotFoundError(f"Binary not found in bundle: {full}")
        make_writable(full)
        entry_binaries.append(full)
    return entry_binaries


def collect_transitive_dylibs(
    entry_binaries: list[str], frameworks_dir: str
) -> tuple[dict[str, str], dict[str, list[tuple[str, str]]]]:
    bundled: dict[str, str] = {}
    rewrites: dict[str, list[tuple[str, str]]] = {}
    queue: deque[tuple[str, str, bool]] = deque(
        (path, os.path.realpath(path), True) for path in entry_binaries
    )

    while queue:
        bundled_path, orig_real_path, is_entry = queue.popleft()
        deps = get_dependencies(orig_real_path)
        rpaths = get_rpaths(orig_real_path)
        prefix = "@executable_path/../Frameworks" if is_entry else "@loader_path"
        file_rewrites: list[tuple[str, str]] = []

        for dep in deps:
            if is_system_lib(dep):
                continue
            resolved = resolve_dep_path(dep, orig_real_path, rpaths)
            dep_basename = os.path.basename(dep)
            file_rewrites.append((dep, f"{prefix}/{dep_basename}"))

            if dep_basename not in bundled:
                dst = os.path.join(frameworks_dir, dep_basename)
                shutil.copy2(resolved, dst)
                make_writable(dst)
                bundled[dep_basename] = resolved
                queue.append((dst, resolved, False))

        rewrites[bundled_path] = file_rewrites

    return bundled, rewrites


def rewrite_bundled_dylib(
    dylib_path: str, basename: str, dep_rewrites: list[tuple[str, str]]
) -> None:
    cmd = ["/usr/bin/install_name_tool", "-id", f"@loader_path/{basename}"]
    for old_dep, new_dep in dep_rewrites:
        if old_dep != new_dep:
            cmd.extend(["-change", old_dep, new_dep])
    for rp in get_rpaths(dylib_path):
        if is_non_portable_rpath(rp):
            cmd.extend(["-delete_rpath", rp])
    cmd.append(dylib_path)
    run(cmd)


def rewrite_main_binary(
    bin_path: str, dep_rewrites: list[tuple[str, str]]
) -> None:
    cmd = ["/usr/bin/install_name_tool"]
    changed = False
    for old_dep, new_dep in dep_rewrites:
        if old_dep != new_dep:
            cmd.extend(["-change", old_dep, new_dep])
            changed = True
    existing_rpaths = get_rpaths(bin_path)
    for rp in existing_rpaths:
        if is_non_portable_rpath(rp):
            cmd.extend(["-delete_rpath", rp])
            changed = True
    if "@executable_path/../Frameworks" not in existing_rpaths:
        cmd.extend(["-add_rpath", "@executable_path/../Frameworks"])
        changed = True
    if changed:
        cmd.append(bin_path)
        run(cmd)


def check_macho_portability(macho: str, frameworks_dir: str) -> list[str]:
    violations: list[str] = []
    for dep in get_dependencies(macho):
        if is_system_lib(dep):
            continue
        if dep.startswith(("@executable_path/../Frameworks/", "@loader_path/")):
            expected = os.path.join(frameworks_dir, os.path.basename(dep))
            if not os.path.exists(expected):
                violations.append(f"{macho}: missing bundled target for {dep}")
            continue
        violations.append(f"{macho}: non-portable dependency '{dep}'")

    for rp in get_rpaths(macho):
        if is_non_portable_rpath(rp):
            violations.append(f"{macho}: non-portable LC_RPATH '{rp}'")
    return violations


def audit_portability(all_machos: list[str], frameworks_dir: str) -> None:
    violations: list[str] = []
    for macho in all_machos:
        violations.extend(check_macho_portability(macho, frameworks_dir))

    if violations:
        print("PORTABILITY AUDIT FAILED:", file=sys.stderr)
        for v in violations:
            print(f"  - {v}", file=sys.stderr)
        sys.exit(1)

    print(
        f"Portability audit PASSED: verified {len(all_machos)} Mach-O files, "
        "0 external Homebrew/local references."
    )


def bundle(app_path: str, binary_rel_paths: list[str]) -> None:
    frameworks_dir = os.path.join(app_path, "Contents", "Frameworks")
    os.makedirs(frameworks_dir, exist_ok=True)

    entry_binaries = prepare_entry_binaries(app_path, binary_rel_paths)
    bundled, rewrites = collect_transitive_dylibs(entry_binaries, frameworks_dir)
    print(f"Bundled {len(bundled)} dynamic libraries into Contents/Frameworks/")

    for basename in sorted(bundled):
        dylib_path = os.path.join(frameworks_dir, basename)
        rewrite_bundled_dylib(dylib_path, basename, rewrites.get(dylib_path, []))

    for bin_path in entry_binaries:
        rewrite_main_binary(bin_path, rewrites.get(bin_path, []))

    all_machos = list(entry_binaries) + [
        os.path.join(frameworks_dir, name) for name in sorted(bundled)
    ]
    audit_portability(all_machos, frameworks_dir)


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--app", required=True, help="Path to RuTube.app")
    parser.add_argument(
        "--binaries",
        nargs="+",
        required=True,
        help="Relative paths inside .app to main/sidecar Mach-O binaries",
    )
    args = parser.parse_args()
    bundle(args.app, args.binaries)


if __name__ == "__main__":
    main()
