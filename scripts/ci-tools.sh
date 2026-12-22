#!/bin/sh
# The tools the pipeline installs, as upstream's release archives checked
# against tools.sha256: one `<sha256>  <archive>` line per tool and platform,
# the archive's name carrying the version tools.toml pins.
#
#   ci-tools.sh install <dir> <tool>...  download, check and unpack each tool into <dir>
#   ci-tools.sh checksums                rewrite tools.sha256 for the pinned versions
#   ci-tools.sh check                    tools.sha256 names exactly the pinned archives
#
# The platforms are the pipeline's runners, Linux on x86_64 and macOS on
# arm64. A checksum is taken from the archive as `checksums` downloads it
# when a version is pinned, so an archive swapped upstream later fails the
# install. A tool with no archive rule below is not one the pipeline installs.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
sums="$root/tools.sha256"
platforms="linux-x86_64 macos-arm64"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM

die() { echo "ci-tools: $*" >&2; exit 1; }

# Sets name, url and member (the binary's path inside the archive) for a
# tool's archive on a platform; fails where upstream publishes none.
archive() {  # tool, version, platform
  case "$1:$3" in
    just:linux-x86_64 | cargo-deny:linux-x86_64 | cargo-fuzz:linux-x86_64) target=x86_64-unknown-linux-musl ;;
    just:macos-arm64 | cargo-deny:macos-arm64) target=aarch64-apple-darwin ;;
    cargo-nextest:linux-x86_64) target=x86_64-unknown-linux-gnu ;;
    cargo-nextest:macos-arm64) target=universal-apple-darwin ;;
    *) return 1 ;;
  esac
  name="$1-$2-$target.tar.gz"
  case "$1" in
    just) url="https://github.com/casey/just/releases/download/$2/$name"; member=just ;;
    cargo-nextest) url="https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-$2/$name"; member=cargo-nextest ;;
    cargo-deny) url="https://github.com/EmbarkStudios/cargo-deny/releases/download/$2/$name"; member="cargo-deny-$2-$target/cargo-deny" ;;
    cargo-fuzz) url="https://github.com/rust-fuzz/cargo-fuzz/releases/download/$2/$name"; member=cargo-fuzz ;;
  esac
}

pinned() {  # tool
  sh "$root/scripts/tool-specs.sh" | awk -F@ -v t="$1" '$1 == t { print $2 }'
}

platform() {
  case "$(uname -s)-$(uname -m)" in
    Linux-x86_64) echo linux-x86_64 ;;
    Darwin-arm64) echo macos-arm64 ;;
    *) die "no pipeline platform is $(uname -s) on $(uname -m)" ;;
  esac
}

# HTTPS on every hop: a release download redirects to GitHub's object store.
fetch() {  # url, file
  curl -fsSL --retry 3 --proto '=https' --proto-redir '=https' -o "$2" "$1"
}

sha256() {  # file
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1"; else shasum -a 256 "$1"; fi | awk '{ print $1 }'
}

# Every archive the pins name, one name per line.
expected() {
  for spec in $(sh "$root/scripts/tool-specs.sh"); do
    for p in $platforms; do
      archive "${spec%@*}" "${spec#*@}" "$p" && echo "$name"
    done
  done
  # A loop whose last archive has no rule would end the function failed.
  return 0
}

listed() {
  awk '!/^#/ && NF { print $2 }' "$sums"
}

case "${1:-}" in
  install)
    [ $# -ge 3 ] || die "usage: ci-tools.sh install <dir> <tool>..."
    dir=$2; shift 2
    p=$(platform)
    mkdir -p "$dir"
    for tool in "$@"; do
      version=$(pinned "$tool")
      [ -n "$version" ] || die "tools.toml pins no $tool"
      archive "$tool" "$version" "$p" || die "the pipeline installs no $tool on $p"
      want=$(awk -v n="$name" '!/^#/ && $2 == n { print $1 }' "$sums")
      [ -n "$want" ] || die "tools.sha256 has no line for $name: run \`just tool-checksums\`"
      fetch "$url" "$work/$name"
      have=$(sha256 "$work/$name")
      [ "$have" = "$want" ] || die "$name has sha256 $have, tools.sha256 has $want"
      tar -xzf "$work/$name" -C "$work" "$member"
      cp "$work/$member" "$dir/$tool"
      chmod 755 "$dir/$tool"
      echo "$tool $version from $name"
    done
    ;;
  checksums)
    {
      echo "# The pipeline's tool archives (scripts/ci-tools.sh), rewritten by"
      echo "# \`just tool-checksums\` after a version in tools.toml moves."
      for spec in $(sh "$root/scripts/tool-specs.sh"); do
        for p in $platforms; do
          archive "${spec%@*}" "${spec#*@}" "$p" || continue
          fetch "$url" "$work/$name"
          echo "$(sha256 "$work/$name")  $name"
          rm "$work/$name"
        done
      done
    } > "$work/tools.sha256"
    mv "$work/tools.sha256" "$sums"
    ;;
  check)
    [ -f "$sums" ] || die "tools.sha256 is missing: run \`just tool-checksums\`"
    expected | sort > "$work/expected"
    listed | sort > "$work/listed"
    if ! cmp -s "$work/expected" "$work/listed"; then
      comm -23 "$work/expected" "$work/listed" | sed 's/^/  missing: /' >&2
      comm -13 "$work/expected" "$work/listed" | sed 's/^/  stale: /' >&2
      die "tools.sha256 does not match tools.toml: run \`just tool-checksums\`"
    fi
    ;;
  *) die "usage: ci-tools.sh install <dir> <tool>... | checksums | check" ;;
esac
