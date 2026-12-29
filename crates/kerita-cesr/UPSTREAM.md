# Upstream of `src/cesr/`

`src/cesr/` is a fork of `cesr-rs`, the crate `crates/cesr` of [devrandom-labs/cesr](https://github.com/devrandom-labs/cesr), licensed MIT OR Apache-2.0 and taken here under Apache-2.0 (`NOTICE`). It was taken at commit `3a02703ab892325b149bf4a477c5209191f12386` (4 October 2026).

## How it was taken

- `crates/cesr/src/` was copied whole; its `lib.rs` became `cesr/mod.rs`.
- Paths `crate::` read `crate::cesr::`. The feature gates `alloc`, `core`, `crypto`, `b64` and `std` are gone, every one being on; `test-utils` reads `cfg(test)`. `#![no_std]`, `#![cfg_attr(docsrs, …)]` and the crate's `extern crate` lines are gone, `alloc` being declared at the crate root.
- The primitive vectors of the corpus passed on the code so taken, with upstream's dependencies, before anything below was changed.

## Divergences

Every change to the fork after it was taken, so that a later look at upstream can tell ours from theirs.

### The workspace's RustCrypto, and no secret key (task 4.2)

- `crypto/verify.rs` verifies Ed25519 with `ed25519-dalek` 3 and P-256 with `p256` 0.14. A P-256 signature is normalized to its low S value before it is verified; `p256` 0.14 verifies a high S as well, so both S values verify either way, as keripy verifies them.
- `crypto/digest.rs` computes Blake3-256 alone; any other digest code answers `DigestError::Unsupported`.
- Gone with their tests: `crypto/keypair.rs` and `crypto/salt.rs` with `crypto/salt/` (key generation, signing, seed stretching, mnemonics: secret keys the crate never holds), `Secp256k1` and `verify_secp256k1`, and the errors `KeyError`, `SaltError` and `MnemonicError`. Upstream's tests of signing and verification signed with the dropped key pairs; `crypto/verify.rs` carries its own, signing with fixed seeds.
- Dependencies dropped: `argon2`, `blake2`, `digest`, `getrandom`, `k256`, `rand_core`, `sha2`, `sha3`, `signature`, `zeroize`.

### The subset (task 4.3)

- The fork is a private module; the crate reads primitives through `src/primitive.rs`, which looks at a text's code first, answers one outside `src/subset.rs` as unsupported and hands the fork no other. The code tables keep every upstream code, so the fork stays close to upstream; nothing outside the subset is read, and no public item holds a seed.
- `core/indexer/builder.rs` refuses an indexed signature whose pad bits are not zero (`IndexerParseError::NonZeroPadBits`), as keripy does: upstream read `AA_Z0jw…` and `AACZ0jw…` as one signature.
- `core/matter/builder.rs` decodes a primitive's payload without Base64 padding: upstream's padded engine read `MAA=AA` as a short number of the wrong length, which writing back turned into a panic (found by kerita's fuzz targets, `crates/kerita/fuzz/`, and kept as `crates/kerita/tests/corpus/fuzz/primitive/crash-*`).

### ML-DSA-65

- The code tables gain keripy's codes that upstream lacks: the transferable key `2AAE`, the non-transferable key `2AAD`, the plain signature `1AAV` and the indexed signatures `0G`, `0H`, `3G` and `3H` (`core/matter/code/`, `core/indexer/code.rs`).
- `core/matter/sizage.rs` counts a fixed code's characters in a `u16`: a key takes 2,608 and a signature 4,416.
- `crypto/verify.rs` verifies ML-DSA-65 with `ml-dsa` 0.1 through a function of its own, `verify_mldsa65`; upstream's `Algorithm` trait and its generic `verify` do not take it.

### Lints and tests

- `src/lib.rs` allows the fork 12 lints of the workspace, since upstream configures its own. All but one are of style, dead code or documentation; the one that is not is `clippy::indexing_slicing`, which the workspace denies against panics. The fork indexes as upstream does, and what stands between a reader's bytes and a panic there is the facade, which hands the fork a code of the subset alone, and the fuzz targets, whose crashes are kept as vectors.
- Upstream's own tests stand as upstream wrote them: the workspace's rules on a test's doc comment and on emptiness asserts hold for the tests written here, those of `crypto/verify.rs` among them.

### Vectors not taken

`crates/kerita/oracle/cesr-rs/` holds upstream's `matter.jsonl`, `indexer.jsonl` and `counter_v2.jsonl`. Its `counter_v1.jsonl` and `stream.jsonl` are left out: both hold count codes of KERI 1.0, which the subset does not hold, the second being one vector, `-AAC…`, of 2 indexed signatures.

## Looking at upstream again

The fork is not kept in step with upstream: what it needs is a fix of a defect the crate's readers reach, and that is looked for on 2 occasions.

- **When `crates/kerita/oracle/KERIPY_PIN` moves.** Read upstream's changes since the last pass below in the files the facade reaches: `b64/`, `core/indexer/`, `core/layout.rs`, `core/matter/` and `crypto/` as far as it verifies signatures.
- **Before a change that needs something new of `src/cesr/`.** Upstream may have written it by then.

A pass takes over a fix of a defect that bytes given to `kerita-cesr`'s readers reach, and records what it read, what it took and what it left. Taking a newer upstream whole is a change of its own.

### Passes

- **29 December 2026, up to `ae7e1f951112e346f47ef7cff37aa23c53f72595` (0.14.0, 7 commits).** Read: every change to the files named above, tests aside, but for keys, seeds and signing in `crypto/`. Taken: nothing, no change there fixing a defect the crate's readers reach. Left, with why:
  - its own ML-DSA codes and the payload decoded without padding: the same codes and the same fix are here already;
  - the soft part of a code refused outside the Base64 alphabet on reading: keripy reads `X!!!`, and the crate reads as keripy does;
  - the constructor of a primitive of variable size (`MatterBuilder::build`): `src/bext.rs` writes the one kind the subset builds;
  - `core/layout.rs`, one checked layout behind both code tables and both builders, and the pad bits of an indexed signature refused through it: the fork refuses them already;
  - ML-DSA through `libcrux-ml-dsa`, where the crate verifies with `ml-dsa`, and P-256 signatures of a high S value refused, where keripy accepts them.
