# crates/pdn-keri

The rules ADR-0017 sets on top of KERI, over `kerita` alone among the workspace's crates: the role statement every establishment event of an identity anchors and the device id it gives each device, the identity state a KEL with its role statements folds to, the rules over an establishment event, the receipts of the previous witnesses, drafts of an inception and of a rotation from its acts, a witness's receipt attached in the form its list takes, and what a rotation changes. KERI itself — events, signatures, thresholds, key state, the receipts of the list an event sets — is `kerita`'s, and this crate asks it first. Specs: `components/mee-pdn/pdn-keri/` (`crate`, `role-statement`, `validation`, `rotations`) in the pod-docs spec tree.

## Contracts

- **No I/O, no clock, no randomness and no secret key.** A draft comes back with the event whose text its signers sign, and the caller brings the signatures. `scripts/check-keri-graph.sh` holds the product build to `kerita`, `kerita-cesr` under it, and nothing that runs async, reaches a network or a disk, or draws randomness.
- **Every form here decides which KELs are valid, for good.** The role statement's bytes, the device id's derivation and each rule are fixed by the first identity: a rule made stricter makes a KEL that broke it invalid. A change to one is a change to ADR-0017.
- **A broken rule is refused before any wait and before any signature is verified.** `kerita` is asked first for the event's place in the KEL (`KeyState::placed`), then every rule that reads no signature, then `kerita` as a witness, which verifies the signatures, then the weight each signer was committed at, and the receipt counts last. A new rule goes before the signatures unless it reads them (`validation` spec).
- **A rule has a refusal of its own and a test that gives the accepted case beside the refused one.** A refused case in the tests is a draft with one field changed, built through `kerita`'s `Draft`.
- **The drafts pass the rules by construction.** The drafting runs the validator's rules that read no signature and refuses what they refuse, copies each signer's weight from its commitment, and refuses as an input what `kerita` would refuse in the event: a change of witnesses it does not take, a witness named twice. A next key comes as a `KeyCommitment`: made from the key it is an ML-DSA-65 key's, and received from another party it is taken on trust, since a digest shows no type.
- **A signer's own entry is checked by its device alone.** The rules accept any next-key digest under the record key of a device that signs, and the changes do not show it; `Changes::read` checks it against the `KeyCommitment` its reader gives.
- **The crate's KELs are folded by `kerita`'s oracle.** `tests/corpus/crate/kels.jsonl` is written by the tests and carries keripy's answers; `just keri-oracle` folds it, `just keri-check` compares it. Nothing of this crate enters `crates/kerita`.

## Deliberately absent

- What a device does over time: storing and serving KELs, the escrow, witness time, freshness, freezing an identity on duplicity.
- Collecting receipts: the order in which a rotation goes to its witnesses, and the form a witness hands its receipt over in.
- The code a second party's user types (ADR-0017 DR-29): it takes a random value, and `Changes::linked` gives the rest of what it is derived from.
- Any check of where a key is held: a validator sees a key's type.
