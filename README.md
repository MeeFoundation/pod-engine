# Mee Personal Data Network

Mee PDN is a decentralized, local‑first data platform focused on privacy and user sovereignty.

> [!WARNING]
> **Early development.** Privacy and user sovereignty are the point of this project, but the mechanisms meant to enforce them — access control, capability delegation, identity — are still being built, and none of them is hardened or recommended for production use. Formats, interfaces, and stored state change without notice. Please treat this as a research and development codebase: do not put real personal data into it, and do not rely on it to protect anything that matters to you.

This repository is the current rebuild, **v4-non-keri**. Previous generations:

- [version 1 (mee-core)](https://github.com/MeeFoundation/mee-core)
- [version 2 (mdn-repos)](https://github.com/MeeFoundation/mdn-repos)
- [v3-single-device](https://github.com/MeeFoundation/mee-pdn/tree/v3-single-device) — the pre-pivot prototype (iroh-willow stack), frozen on this repository's `v3-single-device` branch
- [v3-multi-device](https://github.com/MeeFoundation/mee-pdn/tree/v3-multi-device) — the rebuild this generation grew out of, frozen on this repository's `v3-multi-device` branch

## First-time setup

Prerequisites on the host: Docker, and an editor with devcontainer support (VS Code or Zed). If you want the container's `claude` command, install [Claude Code](https://claude.com/claude-code) on the host as well — its OAuth token is minted there with `claude setup-token`.

### Devcontainer setup

To work with this project in a devcontainer, see [.devcontainer/README.md](.devcontainer/README.md) for token configuration instructions.

### `pod-docs` setup

Clone it into the repository root — specs and code practices are referenced as `pod-docs/...` from there, and `.gitignore` keeps the checkout out of this repository:

```sh
# From the repository root
git clone git@github.com:MeeFoundation/pod-docs.git
```

### `elepod-ontologies` setup (optional)

The product's data model — pods, graphs, DataBooks — that the pods design works from. Clone it into the repository root beside `pod-docs` when you need it; `.gitignore` keeps the checkout out of this repository:

```sh
# From the repository root
git clone git@github.com:MeeFoundation/elepod-ontologies.git
```

## Development

- `just`: full list of recipes
- `just build`: build all workspace crates
- `just test`: run tests for all workspace crates
- `just check`: format, lint and doc-link check
- `just fix`: audit, lint and format with autofixes, then the tests and the container suite (needs docker)

## Crates

Layers: `pdn-layer` (domain) / `data-layer` (sync) / iroh (bytes on the wire). Both layers see only `pdn-types`; `pdn-node` is the embeddable runtime built over `data-layer`, and nothing consumes `pdn-layer`.

- `crates/kerita-cesr`: the CESR 2.00 primitives a subset of KERI reads — keys, digests, signatures, numbers and count codes, over a private fork of `cesr-rs`
- `crates/kerita`: a subset of KERI — KERI 2.00 events in native CESR, folded into key state and held to keripy by a pinned oracle; usable on its own, outside the platform
- `crates/pdn-keri`: the rules an identity's KEL follows on top of KERI — role statements, the validation of establishment events, and drafts that pass it
- `crates/pdn-types`: platform primitives (`PdnId`, `OperationalKey`, `ClaimId`, `NodeId`, …) plus the record vocabulary (`PodId`, `RecordId`, `RecordKind`, `RecordRef`)
- `crates/pdn-store`: our iroh-docs variant — the document sync engine, holding what the platform uses; it carries the workspace's version number and is never published
- `crates/data-layer`: the data layer over `pdn-store` — node and stack assembly, the access book that judges every session, the private metadata store, a pod's two stores with its membership view
- `crates/pdn-layer`: the platform surface products consume — the domain model and the `PdnOp` operation AST, with no iroh dependencies
- `crates/pdn-node`: the embeddable runtime core — identity / pods / sync services, plus the device-linking ceremony and a pod's join
- `crates/pdn-node-http`: thin HTTP host for the demo stand — an axum binary embedding one runtime
- `crates/pdn-mobile`: the mobile host — a uniffi facade over the runtime, packaged by `pdn-sdk`
- `crates/graph-query-engine`: the graph query engine — a passive overlay over LadybugDB, typed by the ontology its library client provides
- `crates/test-utils`: shared test helpers
