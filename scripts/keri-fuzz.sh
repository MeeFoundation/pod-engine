#!/bin/sh
# Fuzzes each target of crates/kerita/fuzz for the seconds given, on the
# nightly toolchain FUZZ_TOOLCHAIN names (the workspace's own toolchain is
# stable, and cargo-fuzz needs nightly). Each target starts from the inputs
# kept under tests/corpus/fuzz/; what it learns goes to fuzz/corpus/, and a
# crashing input to fuzz/artifacts/, where it stops the run. The targets build
# from the workspace's Cargo.lock, which `just audit` checks: cargo-fuzz takes no
# --locked, so a fetch that does fails first when the lock no longer fits.
set -eu
cd "$(dirname "$0")/../crates/kerita/fuzz"
seconds="${1:-60}"
toolchain="${FUZZ_TOOLCHAIN:-nightly}"
# cargo-fuzz defaults --target to the triple its own binary was built for:
# musl for the prebuilt one CI installs, where the sanitizer cannot link.
host="$(rustc "+$toolchain" -vV | sed -n 's/^host: //p')"
[ -n "$host" ] || { echo "keri-fuzz: rustc +$toolchain names no host" >&2; exit 1; }
cargo "+$toolchain" fetch --locked
for target in primitive attachments event stream; do
  mkdir -p "corpus/$target"
  cargo "+$toolchain" fuzz run --target "$host" "$target" "corpus/$target" "../tests/corpus/fuzz/$target" \
    -- -max_total_time="$seconds"
done
