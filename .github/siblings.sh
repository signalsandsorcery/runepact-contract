#!/usr/bin/env bash
# The sibling repositories this one builds against, each at one pinned commit.
#
#   bash .github/siblings.sh check      every sibling a manifest names has a pin (no network)
#   bash .github/siblings.sh checkout   the same check, then fetch each pin into ../<repository>
#
# A sibling is a path dependency that leaves this repository, such as
# `path = "../../../scriptorium-audio-media/crates/scriptorium-flac"`. The repositories sit side by side in one
# folder. The pins are in .github/siblings.txt, the only place a sibling's commit is written.
#
# To move a sibling: change its line in .github/siblings.txt to the new commit, run `cargo update -p <crate>` if its
# dependencies changed, and commit both in the pull request that needs the newer sibling.
set -euo pipefail

mode="${1:-check}"
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
pins="$root/.github/siblings.txt"
org="https://github.com/signalsandsorcery"

fail() {
  echo "siblings: $*" >&2
  exit 1
}

case "$mode" in
  check | checkout) ;;
  *) fail "usage: bash .github/siblings.sh check|checkout" ;;
esac
[ -f "$pins" ] || fail ".github/siblings.txt is missing"

# The pins, without comments and blank lines.
clean="$(sed -e 's/#.*$//' "$pins" | tr -d '\r' | awk 'NF')"
wrong="$(printf '%s\n' "$clean" | awk 'NF && (NF != 2 || $1 !~ /^[A-Za-z0-9._-]+$/ || $2 !~ /^[0-9a-f]+$/ || length($2) != 40) { print "  " $0 }')"
[ -z "$wrong" ] || fail "a line of siblings.txt is '<repository> <full 40-character commit>', never a branch or a short id. Wrong:
$wrong"
twice="$(printf '%s\n' "$clean" | awk 'NF { n[$1]++ } END { for (k in n) if (n[k] > 1) print k }')"
[ -z "$twice" ] || fail "pinned more than once: $twice"

# The siblings the manifests name. A manifest `depth` folders down leaves the repository with depth + 1 `../`.
needed="$(
  git -C "$root" ls-files -- 'Cargo.toml' '*/Cargo.toml' | while IFS= read -r manifest; do
    dir="$(dirname "$manifest")"
    if [ "$dir" = "." ]; then depth=0; else depth="$(printf '%s' "$dir" | awk -F/ '{ print NF }')"; fi
    { grep -oE 'path[[:space:]]*=[[:space:]]*"[^"]+"' "$root/$manifest" || true; } |
      sed -E 's/^[^"]*"([^"]+)"$/\1/' |
      while IFS= read -r path; do
        ups=0
        rest="$path"
        while [ "${rest#../}" != "$rest" ]; do
          rest="${rest#../}"
          ups=$((ups + 1))
        done
        if [ "$ups" -gt "$depth" ]; then
          if [ "$ups" -ne $((depth + 1)) ]; then echo "!$manifest:$path"; else echo "${rest%%/*}"; fi
        fi
      done
  done | sort -u
)"
case "$needed" in
  *'!'*) fail "a path dependency points above the folder the repositories sit in: $(printf '%s\n' "$needed" | grep '!' | tr '\n' ' ')" ;;
esac
for name in $needed; do
  printf '%s\n' "$clean" | awk -v n="$name" '$1 == n { found = 1 } END { exit !found }' ||
    fail "$name is a path dependency but has no pin. Add '$name <commit>' to .github/siblings.txt: a sibling never floats on its main branch."
done

count="$(printf '%s\n' "$clean" | awk 'NF' | wc -l | tr -d ' ')"
if [ "$mode" = check ]; then
  echo "siblings: $count pinned; every path dependency that leaves this repository has a pin"
  exit 0
fi

parent="$(dirname "$root")"
printf '%s\n' "$clean" | while read -r name sha; do
  [ -n "$name" ] || continue
  dest="$parent/$name"
  if [ -d "$dest/.git" ]; then
    have="$(git -C "$dest" rev-parse HEAD)"
    [ "$have" = "$sha" ] || fail "$dest is at $have, not the pinned $sha"
    echo "siblings: $name already at $sha"
    continue
  fi
  [ ! -e "$dest" ] || fail "$dest exists and is not a git checkout"
  git init -q "$dest"
  git -C "$dest" fetch -q --depth 1 "$org/$name.git" "$sha"
  git -C "$dest" -c advice.detachedHead=false checkout -q FETCH_HEAD
  [ "$(git -C "$dest" rev-parse HEAD)" = "$sha" ] || fail "$name: the fetch did not give $sha"
  echo "siblings: $name at $sha"
done
