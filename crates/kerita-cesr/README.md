# kerita-cesr

The [CESR](https://trustoverip.github.io/kswg-cesr-specification/) 2.00 primitives a subset of [KERI](https://trustoverip.github.io/kswg-keri-specification/) reads, in the text domain: Ed25519, P-256 and ML-DSA-65 keys and signatures, plain and indexed, Blake3-256 digests, numbers, tags, Base64 strings, count codes and the genus-version code, read and written as keripy, the reference implementation, reads and writes them, and signatures verified. A code outside the subset is refused as unsupported, apart from what is malformed. No I/O, no clock, no randomness and no secret key. [`kerita`](../kerita/) reads key events over it and re-exports it.

Licensed under the Apache License, Version 2.0; `NOTICE` names the material taken from keripy and cesr-rs, and `UPSTREAM.md` every change to the code forked from cesr-rs. Not published yet.
