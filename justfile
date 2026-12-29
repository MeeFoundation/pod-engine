set dotenv-load
set positional-arguments

_default:
  @ just --list --unsorted

# Every nextest recipe's first step.
_need-nextest:
  @command -v cargo-nextest >/dev/null 2>&1 || { echo "cargo-nextest not found — run: just setup-tooling"; exit 1; }

# Build the entire workspace
build:
  #!/bin/sh
  set -eux
  cargo build --workspace

# Build workspace in release mode
build-release:
  #!/bin/sh
  set -eux
  cargo build --workspace --release

# Watch and rebuild on changes (requires cargo-watch)
build-watch:
  #!/bin/sh
  set -eux
  cargo watch -x 'build --workspace'

_check-devcontainer-tools:
  @sh scripts/check-devcontainer-tools.sh

_check-tool-checksums:
  @sh scripts/ci-tools.sh check

# Rewrite tools.sha256 for the versions tools.toml pins: downloads every archive the pipeline installs
tool-checksums:
  @sh scripts/ci-tools.sh checksums

# Install local developer tooling: the pinned toolchain (rust-toolchain.toml) and the tools tools.toml pins
setup-tooling:
  @sh scripts/setup-tooling.sh

# Refresh: `cd pod-docs && openspec update`, then this, then review the diff.
[doc("Derive the root's OpenSpec skills (.claude, .agents) from pod-docs' generated ones")]
openspec-skills:
  @python3 -I scripts/openspec-skills.py

# Build the mobile facade for one target — what `pdn-sdk` packages (see scripts/build-mobile.sh)
[doc("Build the mobile facade for one target, with the crate features named (positional; TARGET_API picks the NDK wrapper)")]
build-mobile target="aarch64-linux-android" features="":
  @sh scripts/build-mobile.sh {{ target }} "{{ features }}"

# Run workspace tests via nextest — extra args forwarded; a run with no selection ends with the workspace doctests, a `-p` or `-E` selection skips them
test *args: _need-nextest
  @sh scripts/test.sh "$@"

# The product configuration's own tests: the facade a device installs and the store under it, no feature enabled (test nodes bind loopback — see data-layer node.rs)
[doc("Test the facade and the store in the product configuration, no feature enabled")]
test-product: _need-nextest
  PDN_BIND_ADDR=127.0.0.1 cargo nextest run -p pdn-mobile -p pdn-store

# Test in release mode via nextest — extra args forwarded (test nodes bind loopback — see data-layer node.rs)
test-release *args: _need-nextest
  #!/bin/sh
  set -eu
  export PDN_BIND_ADDR=127.0.0.1
  cargo nextest run --release $(sh scripts/test-features.sh "$@") "$@"

# The image the stand runs. The scenarios look for exactly this tag.
image := "pdn-node-http:dev"

# Build the stand's image from the workspace.
[doc("Build the stand's node image")]
build-image:
  @sh scripts/build-image.sh {{ image }}

# The stand's image with the host's observation routes, which only the
# observation scenarios run against.
observation_image := "pdn-node-http:observation"

[doc("Build the node image with the observation routes")]
build-observation-image:
  @sh scripts/build-image.sh {{ observation_image }} observation

# The pod load test, sync-test/load.md ("One command"): test L on the laptop,
# or in the runner image with --container as CI does. Runs land in tmp/load,
# or in sync-test/runs with --container, as <run>-<profile>-plain. The profile
# is a file under sync-test/profiles; load.py arguments after `--` override
# its own. Test P, with the phone as r, is pdn-app's `just load`.
[doc("Collect a full report's data for test L: the ramp with its catch-ups (--profile ci|smoke|pilot-100k, --container: in the runner image, --cpus/--memory: its cap, -- <load.py args>)")]
[arg("profile", long="profile")]
[arg("container", long="container", value="true")]
[arg("run", long="run")]
[arg("cpus", long="cpus")]
[arg("memory", long="memory")]
load profile="ci" container="false" run="" cpus="" memory="" *extra:
  @sh sync-test/full.sh plain "{{ container }}" "{{ run }}" "{{ profile }}" "{{ cpus }}" "{{ memory }}" {{ extra }}

# What the build context actually carries, listed against the allowed set in
# .dockerignore. The criterion is presence — anything outside that set is a
# leak whatever it weighs; the sizes say which leak is expensive.
[doc("List what the docker build context carries")]
check-context:
  #!/bin/sh
  set -eu
  DOCKER_BUILDKIT=1 docker build -q -f ops/Dockerfile.context -t pdn-context-check:dev . >/dev/null
  docker run --rm pdn-context-check:dev

# Run one node by hand: debug surface on, HTTP port published. PORT overrides
# the published port, BIND the interface it is published on.
#
# BIND defaults to loopback because the surface this publishes is
# unauthenticated and mints live ceremony secrets: the host binds every
# interface inside the container, and without an address here the daemon
# would carry that to every interface of the machine. A node reachable from
# another machine is asked for explicitly — `BIND=0.0.0.0 just run-image`.
[doc("Run one stand node in the foreground")]
run-image:
  #!/bin/sh
  set -eux
  PORT=${PORT:-3011}
  BIND=${BIND:-127.0.0.1}
  docker run --rm -e PDN_DEBUG=1 -p "${BIND}:${PORT}:3011" {{ image }}

# The live demo: several nodes on one network, driven through their debug
# surfaces while everything between them runs over the runtimes' own
# protocols. Alice, Bob, Carol and Dave in one pod, which carries on while
# its creator's devices are offline.
[doc("Run the pods demo across containers (needs docker)")]
demo-pods:
  @sh scripts/run-demo.sh pods

# The identity of the image a run tests: the content id the daemon gave the
# build, rather than the tag that also names it. A tag is a name any build
# moves — a second worktree rebuilding it mid-run would otherwise put two
# revisions into one scenario — and an id cannot be moved. Prints nothing
# when no daemon answers or nothing is built, so a caller reads an empty
# answer rather than an error from a missing image.
[doc("Print the image id the stand's scenarios run against (or the tag named)")]
stand-image tag=image:
  #!/bin/sh
  set -eu
  docker images --no-trunc --quiet {{ tag }} 2>/dev/null | head -n 1

[doc("Print the nextest profile matching the daemon's CPU count")]
stand-profile:
  @sh scripts/stand-profile.sh

# The stand: build the image, then run the container scenarios against it.
# Extra args are forwarded to `cargo nextest run`.
#
# Deliberately outside `just test` and outside the flaky hunt's default
# selection, for two reasons that do not depend on how long the scenarios
# take: the image has to be built first, or a run tests whatever image is
# lying around, and the flaky hunt selects the integration binaries by
# default, which would put a container binary into every stress run. Needs a
# container daemon.
[doc("Build the image and run the container scenarios (needs docker)")]
test-docker *args: _need-nextest
  @sh scripts/test-docker.sh "$@"

# The container flaky hunt: the stand's suite repeated, with everything a
# failure needs kept and everything a clean run leaves behind thrown away.
#
# Extra args are forwarded to `cargo nextest run`. Needs a container daemon.
[doc("Hunt flaky container scenarios: repeat the stand's suite, keep what a failure needs")]
stress-docker count="100" *args: _need-nextest
  @sh scripts/stress-docker.sh "$@"

# Stress / flaky-hunt via nextest. All args are forwarded to `cargo nextest run`.
#
# With no test selection it defaults to the scenario (integration) tests,
# `-E 'kind(test)'` — the unit tests are deterministic, so stressing them is
# wasted. Pass your own `-E`/`--filter-expr` or `-p`/`--package` to override:
#
#   just stress --stress-count 300 -E 'binary(linking)'
#   just stress --stress-count 300 -p pdn-node
#
# `--retries N --flaky-result fail` handles a known-flaky test.
#
# On macOS a per-process node-startup cost serializes across processes, so
# parallel repeats gain little locally — `just hammer` amortizes it (a whole
# binary per process). See pod-docs flaky-tests.md.
[doc("Stress / flaky-hunt via nextest — all args forwarded to cargo nextest run")]
stress *args: _need-nextest
  @sh scripts/stress.sh "$@"

# Local flaky-hunt: run one test BINARY in a loop — a fresh process per
# iteration, running all its tests once via libtest, one after another.
#
# This amortizes the per-process node-startup cost across the binary's tests,
# unlike nextest's process-per-test, which pays it per test and, on macOS,
# serializes those payments (see pod-docs flaky-tests.md).
#
# `binary` matches a test target by substring; `count` defaults to 100:
#
#   just hammer linking 300
#
# Does not stop on failure; prints the failure log and the total.
[doc("Local flaky-hunt: loop one test binary, a fresh process per iteration")]
hammer binary count="100":
  @sh scripts/hammer.sh "$@"

# The KERI crates' oracle: keripy at crates/kerita/oracle/KERIPY_PIN, in its
# own image. An ordinary `just test` reads the committed corpora and needs neither.
[doc("Regenerate the KERI crates' corpora from the pinned keripy (needs docker)")]
keri-corpus:
  @sh scripts/keri-oracle.sh corpus

[doc("Fold the KELs kerita and pdn-keri wrote in the pinned keripy (needs docker)")]
keri-oracle:
  @sh scripts/keri-oracle.sh fold

[doc("Regenerate the KERI corpora and fold the crates' KELs, failing on any difference (needs docker)")]
keri-check:
  @sh scripts/keri-oracle.sh check

[doc("Fuzz each target of the KERI crates for the seconds given, on the nightly crates/kerita/fuzz pins")]
keri-fuzz seconds="60":
  @sh scripts/keri-fuzz.sh {{ seconds }}

# --locked: a Cargo.lock the manifests have outgrown fails here, before a build resolves the rest.
[doc("Check the dependency tree against deny.toml (advisories, licenses, sources)")]
audit:
  python3 -I scripts/check-deny-ignores.py
  cargo deny --locked check

# Lint and type-check without modifying files
check: _check-devcontainer-tools _check-tool-checksums
  #!/bin/sh
  set -eux
  cargo fmt --all -- --check
  # The load harness's self-checks: stdlib, seconds.
  python3 -I sync-test/selfcheck.py --synthetic
  python3 -I sync-test/analyze.py --synthetic
  python3 -I sync-test/report.py --synthetic
  python3 -I sync-test/load.py --selfcheck
  # Both configurations: the product build first — a break there is invisible
  # to a run that only ever enables the dev feature. Product targets only:
  # `--all-targets` builds the dev targets, and a dev-dependency on
  # `pdn-node/test-util` unifies the feature back in, which would make this
  # line a copy of the next one.
  cargo clippy --workspace --lib --bins -- -Dwarnings
  # The observation build is a release build: checked in that profile.
  cargo clippy -p pdn-node-http --release --features observation --lib --bins -- -Dwarnings
  cargo clippy -p pdn-mobile --release --features observation --lib -- -Dwarnings
  cargo clippy --workspace --all-targets $(sh scripts/test-features.sh) -- -Dwarnings
  cargo check --workspace --all-targets $(sh scripts/test-features.sh)
  # The store keeps its own lints, not the workspace's; its warnings and
  # rustdoc's are denied here (an intra-doc link to a private item is one).
  cargo clippy -p pdn-store --all-targets -- -Dwarnings
  cargo clippy -p pdn-store --all-targets --features observation -- -Dwarnings
  # The product graph enables no observation feature (see scripts/check-product-graph.sh).
  sh scripts/check-product-graph.sh
  # The KERI crates' product builds are leaves (see scripts/check-keri-graph.sh).
  sh scripts/check-keri-graph.sh
  # Private items too: most docs sit on them, and a link there that no longer
  # resolves is otherwise seen by nothing.
  RUSTDOCFLAGS=-Dwarnings cargo doc --workspace --no-deps --document-private-items $(sh scripts/test-features.sh)

# Lint and type-check, attempt fixes
check-fix:
  #!/bin/sh
  set -eux
  cargo clippy --workspace --all-targets $(sh scripts/test-features.sh) --fix --allow-dirty --allow-staged
  # After the fixes: clippy writes them unformatted.
  cargo fmt --all
  # The checks live in `check` alone, so the two recipes cannot drift apart.
  just check

# Every test of the HTTP surface is a container test: needs a container
# daemon and builds the image. `clean-stale --init` marks an unmarked target/, so a first
# run cleans too; `clean-stale` runs only after every step passed, since a
# failed run leaves unread what its later steps build.
[doc("Audit, lint, build, test, container suite, drop stale target/ (needs docker)")]
precommit-check:
  #!/bin/sh
  set -eux
  just clean-stale --init
  just audit
  just check
  just test
  just test-docker
  just clean-stale

# Every test of the HTTP surface is a container test: needs a container
# daemon and builds the image. `clean-stale --init` marks an unmarked target/, so a first
# run cleans too; `clean-stale` runs only after every step passed, since a
# failed run leaves unread what its later steps build.
[doc("Audit, lint, build, test, container suite, attempt fixes, drop stale target/ (needs docker)")]
fix:
  #!/bin/sh
  set -eux
  just clean-stale --init
  just audit
  just check-fix
  just test
  just test-docker
  just clean-stale

# How it tells stale from live: scripts/clean-stale.py.
[doc("Remove target/ artifacts no build has read since the previous run (--dry-run: report only)")]
clean-stale *args:
  @python3 -I scripts/clean-stale.py "$@"

pr-review branch:
  #!/bin/sh
  set -eu
  git fetch origin
  git checkout {{ branch }}
  git pull origin {{ branch }}
  git checkout main
  git pull origin main
  git merge {{ branch }} --no-ff -m "Merge {{ branch }}"
  git reset --soft HEAD~1
  just build
