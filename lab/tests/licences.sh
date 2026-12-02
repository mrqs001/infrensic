#!/usr/bin/env bash
# Checks the licence of every crate added or changed since BASE, so that nothing enters the
# repository under a licence that does not allow it to be public.
# - A package is new or changed when its name, version or source in `cargo metadata --locked` is
#   not in BASE's Cargo.lock.
# - Its licence expression is read by SPDX's rules: an OR needs one allowed side, and AND and
#   WITH need all of theirs. Crates.io's old "MIT/Apache-2.0" is read as OR, as crates.io meant it.
# - It fails on a package with no licence, on anything it cannot read, on an empty list when
#   Cargo.lock changed, and on any identifier outside the allowed list below.
# Prints each package it checked.
# usage: licences.sh BASE | licences.sh --expression TEXT
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
allowed="MIT MIT-0 Apache-2.0 ISC BSD-2-Clause BSD-3-Clause Unicode-3.0 Zlib MPL-2.0"
work="$(mktemp -d)"; trap 'rm -rf "$work"' EXIT

# The checker: python3 in isolated mode, reading its program from this script, never from a
# directory it was not given.
cat > "$work/check.py" <<'PY'
import json, re, sys, tomllib

ALLOWED = set(sys.argv[2].split())

def tokens(text):
    out = []
    for t in re.findall(r"\(|\)|[^\s()]+", text):
        # Crates.io's old notation: "MIT/Apache-2.0" meant either.
        parts = t.split("/")
        for i, p in enumerate(parts):
            if i:
                out.append("OR")
            if not p:
                raise ValueError(f"an empty identifier in {text!r}")
            out.append(p)
    return out

def allowed(text):
    """Whether the expression allows use, and the identifiers that refused it."""
    ts = tokens(text)
    if not ts:
        raise ValueError("no licence")
    pos = 0
    def peek():
        return ts[pos] if pos < len(ts) else None
    def take():
        nonlocal pos
        if pos == len(ts):
            raise ValueError(f"{text!r} ends too soon")
        pos += 1
        return ts[pos - 1]
    def ident():
        t = take()
        if t in ("AND", "OR", "WITH", "(", ")"):
            raise ValueError(f"an identifier was expected in {text!r}")
        return (t in ALLOWED, [] if t in ALLOWED else [t])
    def atom():
        if peek() == "(":
            take()
            r = expr()
            if take() != ")":
                raise ValueError(f"an unclosed parenthesis in {text!r}")
            return r
        ok, bad = ident()
        if peek() == "WITH":
            take()
            eok, ebad = ident()
            return (ok and eok, bad + ebad)
        return (ok, bad)
    def conj():
        ok, bad = atom()
        while peek() == "AND":
            take()
            o, b = atom()
            ok, bad = ok and o, bad + b
        return (ok, bad)
    def expr():
        ok, bad = conj()
        while peek() == "OR":
            take()
            o, b = conj()
            ok, bad = ok or o, bad + b
        return (ok, bad)
    r = expr()
    if pos != len(ts):
        raise ValueError(f"{ts[pos]!r} was not expected in {text!r}")
    return r

def verdict(text):
    try:
        ok, bad = allowed(text or "")
    except ValueError as e:
        return False, str(e)
    return ok, "" if ok else "not allowed: " + ", ".join(sorted(set(bad)))

if sys.argv[1] == "--expression":
    ok, why = verdict(sys.argv[3])
    print(("allowed" if ok else "refused") + f": {sys.argv[3]!r}" + ("" if ok else f" ({why})"))
    sys.exit(0 if ok else 1)

metadata, base_lock, lock_changed = json.load(open(sys.argv[3])), tomllib.load(open(sys.argv[4], "rb")), sys.argv[5] == "changed"
before = {(p["name"], p["version"], p.get("source", "")) for p in base_lock.get("package", [])}
checked, failed = 0, 0
for p in sorted(metadata["packages"], key=lambda p: (p["name"], p["version"])):
    if (p["name"], p["version"], p.get("source") or "") in before:
        continue
    checked += 1
    ok, why = verdict(p.get("license"))
    print(("checked" if ok else "REFUSED") + f" {p['name']} {p['version']}: {p.get('license')}" + ("" if ok else f" ({why})"))
    failed += not ok
if lock_changed and checked == 0:
    print("REFUSED: Cargo.lock changed and no package was checked")
    sys.exit(1)
print(f"{checked} packages checked, {failed} refused")
sys.exit(1 if failed else 0)
PY

case "${1:-}" in
  --expression) python3 -I "$work/check.py" --expression "$allowed" "${2-}" ;;
  ""|-*) echo "usage: licences.sh BASE | licences.sh --expression TEXT" >&2; exit 2 ;;
  *)
    base="$1"
    git -C "$root" show "$base:Cargo.lock" > "$work/base.lock"
    (cd "$root" && CARGO_HOME="$root/target/cargo-home" cargo metadata --locked --format-version 1) > "$work/metadata.json"
    if git -C "$root" diff --quiet "$base" -- Cargo.lock; then changed=same; else changed=changed; fi
    python3 -I "$work/check.py" --base "$allowed" "$work/metadata.json" "$work/base.lock" "$changed" ;;
esac
