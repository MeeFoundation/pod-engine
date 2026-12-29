#!/bin/sh
# The KERI crates' product builds stay leaves (crates/kerita/CLAUDE.md,
# crates/pdn-keri/CLAUDE.md): no crate of the workspace under kerita but
# kerita-cesr, none under pdn-keri but those 2, no async runtime, no network
# or storage crate, and nothing that draws randomness or reads the clock.
# kerita itself depends on Blake3 and kerita-cesr alone, so no type of a secret
# key is in its reach: the algorithms are kerita-cesr's.
# `-e normal` leaves the dev-dependencies out: the tests sign with keys they
# generate.
set -eu
cd "$(dirname "$0")/.."
root="$(pwd)"
# leaf <package> <the workspace crates its tree may name>
leaf() {
  package="$1"
  shift
  # Two steps, so a failing `cargo tree` fails the check rather than passing it.
  tree="$(cargo tree -p "$package" -e normal --prefix none --format '{p}')"
  # A workspace crate prints its path, a registry crate none. A crate's tree
  # holds the trees of the crates under it, so kerita-cesr is checked here too.
  workspace="$(printf '%s\n' "$tree" | grep -F "($root/" | awk '{print $1}' | sort -u)"
  for allowed in "$@"; do
    workspace="$(printf '%s\n' "$workspace" | grep -v -x "$allowed" || true)"
  done
  forbidden="$(printf '%s\n' "$tree" | awk '{print $1}' \
    | grep -E '^(tokio|async-std|smol|iroh|iroh-.*|noq-.*|quinn|reqwest|hyper|redb|rusqlite|heed|lmdb.*|sled|getrandom|rand|chrono|time)$' \
    || true)"
  if [ -n "$workspace$forbidden" ]; then
    echo "the product build of $package depends on what a leaf must not:" >&2
    printf '%s\n%s\n' "$workspace" "$forbidden" | sort -u | grep -v '^$' >&2
    exit 1
  fi
}
leaf kerita kerita kerita-cesr
direct="$(cargo tree -p kerita -e normal --depth 1 --prefix none --format '{p}' | awk 'NR > 1 { print $1 }' | sort | tr '\n' ' ')"
if [ "$direct" != "blake3 kerita-cesr " ]; then
  echo "the product build of kerita depends directly on $direct, where blake3 and kerita-cesr alone are allowed" >&2
  exit 1
fi
leaf pdn-keri pdn-keri kerita kerita-cesr
