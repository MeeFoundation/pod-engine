#!/bin/sh
# Fuzzes each target of crates/kerita/fuzz for the seconds given, on the
# nightly toolchain that directory's rust-toolchain.toml pins. Each target
# starts from the inputs kept under tests/corpus/fuzz/; what it learns goes to
# fuzz/corpus/, and a crashing input to fuzz/artifacts/, where it stops the
# run. The targets build from the workspace's Cargo.lock: cargo-fuzz takes no
# --locked, so a fetch that does fails first when the lock does not fit.
set -eu
cd "$(dirname "$0")/../crates/kerita/fuzz"
seconds="${1:-60}"
# cargo-fuzz defaults --target to the triple its own binary was built for:
# musl for the prebuilt one CI installs, where the sanitizer cannot link.
host="$(rustc -vV | sed -n 's/^host: //p')"
[ -n "$host" ] || { echo "keri-fuzz: rustc names no host" >&2; exit 1; }
cargo fetch --locked
for target in primitive attachments event stream; do
  mkdir -p "corpus/$target"
  cargo fuzz run --target "$host" "$target" "corpus/$target" "../tests/corpus/fuzz/$target" \
    -- -max_total_time="$seconds"
done
