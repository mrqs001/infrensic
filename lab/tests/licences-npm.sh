#!/usr/bin/env bash
# Check every package in the lockfile. An optional BASE limits the check to
# packages added or changed since that revision.
# - A package is new or changed when its `name@version` key in the `packages:` section of
#   ui/pnpm-lock.yaml is not a key of BASE's ui/pnpm-lock.yaml.
# - Its licence is what `pnpm licenses list --json` reads from the installed package, for
#   production and development packages alike.
# - Each expression is read by licences.sh's own reader, taken from that script, against its
#   allowed list and 0BSD: like MIT-0, 0BSD asks for no notice.
# - It fails on a package with no licence, on a package pnpm does not list, on any output it
#   cannot read, on an empty list when the lock changed, and on any identifier not allowed.
# Prints each package it checked.
# usage: licences-npm.sh [BASE] | licences-npm.sh --expression TEXT
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
work="$(mktemp -d)"; trap 'rm -rf "$work"' EXIT

# The reader of expressions and the crates' allowed list are licences.sh's, not a copy of them:
# its program down to where it reads its own arguments, and its `allowed=` line.
sed -n "/^cat > \"\$work\/check.py\" <<'PY'\$/,/^PY\$/p" "$here/licences.sh" | sed '1d;$d' | sed -n '/^if sys.argv\[1\] == "--expression":$/q;p' > "$work/check.py"
grep -q '^def verdict(text):$' "$work/check.py" || { echo "licences-npm.sh: licences.sh no longer holds the reader this script takes from it" >&2; exit 1; }
allowed="$(sed -n 's/^allowed="\(.*\)"$/\1/p' "$here/licences.sh")"
[ -n "$allowed" ] || { echo "licences-npm.sh: licences.sh no longer holds its allowed list" >&2; exit 1; }
allowed="$allowed 0BSD"

cat >> "$work/check.py" <<'PY'

# ---- licences-npm.sh's own part: the packages of a pnpm lock, and pnpm's licences. ----

def lock_keys(path):
    """The `name@version` keys of the lock's `packages:` section."""
    keys, inside = set(), False
    for line in open(path, encoding="utf-8"):
        line = line.rstrip("\n")
        if re.fullmatch(r"[A-Za-z]+:", line):
            inside = line == "packages:"
            continue
        if inside:
            m = re.fullmatch(r"  (?:'([^']+)'|([^\s':]+)):", line)
            if m:
                key = m.group(1) or m.group(2)
                if "@" not in key[1:]:
                    raise ValueError(f"{key!r} in {path} is not name@version")
                keys.add(key)
    if not keys:
        raise ValueError(f"{path} has no packages: section this script can read")
    return keys

if sys.argv[1] == "--expression":
    ok, why = verdict(sys.argv[3])
    print(("allowed" if ok else "refused") + f": {sys.argv[3]!r}" + ("" if ok else f" ({why})"))
    sys.exit(0 if ok else 1)

listed_path, lock_path, base_lock_path, lock_changed = sys.argv[3], sys.argv[4], sys.argv[5], sys.argv[6] == "changed"
try:
    base_keys = lock_keys(base_lock_path) if base_lock_path else set()
    new = sorted(lock_keys(lock_path) - base_keys)
    listed = json.load(open(listed_path, encoding="utf-8"))
    if not isinstance(listed, dict):
        raise ValueError("pnpm's list is not an object of licences")
    licence = {}
    for group in listed.values():
        for p in group:
            for version in p["versions"]:
                licence[f"{p['name']}@{version}"] = p.get("license")
except (ValueError, KeyError, TypeError, OSError) as e:
    print(f"REFUSED: could not read what to check: {e}")
    sys.exit(1)
checked, failed = 0, 0
for key in new:
    checked += 1
    if key not in licence:
        ok, why, text = False, "pnpm lists no such installed package, so its licence was not read", None
    else:
        text = licence[key]
        ok, why = verdict(text if isinstance(text, str) and text != "Unknown" else "")
    print(("checked" if ok else "REFUSED") + f" {key}: {text}" + ("" if ok else f" ({why})"))
    failed += not ok
if lock_changed and checked == 0:
    print("REFUSED: ui/pnpm-lock.yaml changed and no package was checked")
    sys.exit(1)
print(f"{checked} packages checked, {failed} refused")
sys.exit(1 if failed else 0)
PY

case "${1:-}" in
  --expression) python3 -I "$work/check.py" --expression "$allowed" "${2-}" ;;
  -*) echo "usage: licences-npm.sh [BASE] | licences-npm.sh --expression TEXT" >&2; exit 2 ;;
  *)
    base_lock=""
    changed=changed
    if [ "$#" -gt 0 ]; then
      base_lock="$work/base.lock"
      git -C "$root" show "$1:ui/pnpm-lock.yaml" > "$base_lock"
      if git -C "$root" diff --quiet "$1" -- ui/pnpm-lock.yaml; then changed=same; fi
    fi
    (cd "$root/ui" && pnpm licenses list --json) > "$work/listed.json"
    python3 -I "$work/check.py" --packages "$allowed" "$work/listed.json" "$root/ui/pnpm-lock.yaml" "$base_lock" "$changed" ;;
esac
