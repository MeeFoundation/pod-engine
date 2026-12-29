"""Inputs at the edge of what the crate reads, built with keripy: broken events, events or KELs
outside the subset, and beside some of them the nearest the crate reads. What keripy answers is what the harvest records; what the crate answers follows from
the vector's expectation (corpus.py).
"""
import contextlib

from keri.core import coring, counting, eventing, serdering, signing
from keri.core.coring import Diger, MtrDex
from keri.kering import TraitDex, Vrsn_2_0

import test_kels as kels

ICP = kels.IDENTITY["icp"].serder


def parse(raw):
    with contextlib.suppress(Exception):
        serdering.SerderKERI(raw=bytes(raw))


def test_wrong_said():
    """The identity's inception with the last character of its SAID changed."""
    raw = bytearray(ICP.raw)
    at = raw.find(ICP.said.encode()) + len(ICP.said) - 1
    raw[at] = ord("B") if raw[at] != ord("B") else ord("C")
    parse(raw)


KEY = kels.key(kels.PHONE[0])


def test_group_cut_short():
    """The identity's inception cut in the middle of its key list."""
    parse(ICP.raw[:ICP.raw.find(KEY.encode()) + len(KEY) // 2])


def test_group_above_limit():
    """The identity's inception with its key list declared 4,095 quadlets long."""
    keys = counting.Counter(code=counting.Codens.GenericListGroup, count=len(KEY) // 4,
                            version=Vrsn_2_0)
    assert keys.qb64b + KEY.encode() in ICP.raw
    parse(ICP.raw.replace(keys.qb64b, b"-J__", 1))


def _incept(count=3, **kwa):
    *signers, following = [kels.p256(f"outside-{n}") for n in range(count + 1)]
    serder = eventing.incept(keys=[kels.key(s) for s in signers], ndigs=[kels.dig(following)],
                             code=MtrDex.Blake3_256, **kels.V2, **kwa)
    return kels.Event(serder, [s.sign(serder.raw, index=i) for i, s in enumerate(signers)])


def test_nested_weight_map():
    """An inception whose current threshold is a nested weight map."""
    with kels.validator("nested") as kevery:
        kels.give(kevery, _incept(isith=[{"1/2": ["1/2", "1/2"]}, "1/2"]))


def test_weights_past_precision():
    """Inceptions whose weights keripy adds up exactly and the crate in 64 bits: one clause whose
    common denominator is past them, one weight whose denominator is; beside them the first
    clause's weights in 2 clauses, each denominator within them, which the crate reads."""
    first, second = f"1/{2 ** 32 + 15}", f"1/{2 ** 32 + 61}"
    for label, sith in (("clause", ["1", first, second]), ("term", ["1", f"1/{2 ** 64}", "0"]),
                        ("apart", [["1", first], ["1", second]])):
        with kels.validator(f"precision-{label}") as kevery:
            kels.give(kevery, _incept(count=4 if label == "apart" else 3, isith=sith))
            assert kevery.kevers


def test_dnd_trait():
    """An inception carrying the `DND` trait."""
    with kels.validator("dnd") as kevery:
        kels.give(kevery, _incept(isith="2", cnfg=[TraitDex.DoNotDelegate]))


def test_trait_in_rotation():
    """A rotation carrying a configuration trait."""
    keys = [kels.p256(f"rotated-{n}") for n in range(3)]
    icp = eventing.incept(keys=[kels.key(keys[0])], ndigs=[kels.dig(keys[1])],
                          code=MtrDex.Blake3_256, **kels.V2)
    rot = eventing.rotate(pre=icp.pre, keys=[kels.key(keys[1])], dig=icp.said, sn=1,
                          ndigs=[kels.dig(keys[2])], cnfg=[TraitDex.NoRegistrarBackers], **kels.V2)
    with kels.validator("rotation-trait") as kevery:
        kels.give(kevery, kels.Event(icp, [keys[0].sign(icp.raw, index=0)]))
        kels.give(kevery, kels.Event(rot, [keys[1].sign(rot.raw, index=0, ondex=0)]))


def test_witness_threshold_above_list():
    """The identity's inception with its witness threshold raised to 4 over its 3 witnesses."""
    sad = dict(ICP.sad)
    sad["bt"] = "4"
    serder = serdering.SerderKERI(sad=sad, makify=True)
    with kels.validator("toad") as kevery:
        kels.give(kevery, kels.Event(serder, [kels.PHONE[0].sign(serder.raw, index=0)],
                                     [w.sign(serder.raw, index=i)
                                      for i, w in enumerate(kels.WITNESSES[:3])]))


def _witnessed_by(witness_prefix, witness_signer):
    keys = [kels.p256(f"transferable-witness-{n}") for n in range(2)]
    icp = eventing.incept(keys=[kels.key(keys[0])], ndigs=[kels.dig(keys[1])],
                          wits=[witness_prefix], toad=1, code=MtrDex.Blake3_256, **kels.V2)
    return kels.Event(icp, [keys[0].sign(icp.raw, index=0)],
                     [witness_signer.sign(icp.raw, index=0)])


def test_transferable_basic_witness():
    """An inception witnessed by a transferable basic AID — its prefix its Ed25519 key — that
    receipts it."""
    witness = signing.Signer(raw=kels._seed("transferable-witness"), code=MtrDex.Ed25519_Seed,
                             transferable=True)
    with kels.validator("transferable-witness") as kevery:
        kels.give(kevery, _witnessed_by(witness.verfer.qb64, witness))


def test_self_addressing_witness():
    """An inception witnessed by a self-addressing AID, which no key can stand for."""
    witness = signing.Signer(raw=kels._seed("self-addressing-witness"),
                             code=MtrDex.Ed25519_Seed, transferable=True)
    prefix = kels.dig(witness)
    with kels.validator("self-addressing-witness") as kevery:
        kels.give(kevery, _witnessed_by(prefix, witness))


def _abandoned():
    """An AID whose rotation 1 commits to no next key, abandoning it."""
    keys = [kels.p256(f"abandoned-{n}") for n in range(3)]
    icp = eventing.incept(keys=[kels.key(keys[0])], ndigs=[kels.dig(keys[1])],
                          code=MtrDex.Blake3_256, **kels.V2)
    rot1 = eventing.rotate(pre=icp.pre, keys=[kels.key(keys[1])], dig=icp.said, sn=1, ndigs=[],
                           nsith="0", **kels.V2)
    return keys, [kels.Event(icp, [keys[0].sign(icp.raw, index=0)]),
                  kels.Event(rot1, [keys[1].sign(rot1.raw, index=0, ondex=0)])]


THIEF = kels.p256("thief")


def test_rotation_of_an_abandoned_aid():
    """An abandoned AID rotated by a key it never committed to."""
    keys, events = _abandoned()
    rot1 = events[-1].serder
    rot2 = eventing.rotate(pre=rot1.pre, keys=[kels.key(THIEF)], dig=rot1.said, sn=2,
                           ndigs=[kels.dig(keys[2])], **kels.V2)
    with kels.validator("abandoned-rotation") as kevery:
        for event in events:
            kels.give(kevery, event)
        kels.give(kevery, kels.Event(rot2, [THIEF.sign(rot2.raw, index=0, only=True)]))


def test_interaction_of_an_abandoned_aid():
    """An abandoned AID's interaction event, signed by its last current key."""
    keys, events = _abandoned()
    rot1 = events[-1].serder
    ixn = eventing.interact(pre=rot1.pre, dig=rot1.said, sn=2, **kels.V2)
    with kels.validator("abandoned-interaction") as kevery:
        for event in events:
            kels.give(kevery, event)
        kels.give(kevery, kels.Event(ixn, [keys[1].sign(ixn.raw, index=0)]))


def test_rotation_past_a_next_threshold_of_zero():
    """An AID whose next threshold is 0 over a committed digest, rotated by a key it never
    committed to."""
    keys = [kels.p256(f"zero-next-{n}") for n in range(3)]
    icp = eventing.incept(keys=[kels.key(keys[0])], ndigs=[kels.dig(keys[1])], nsith="0",
                          code=MtrDex.Blake3_256, **kels.V2)
    rot1 = eventing.rotate(pre=icp.pre, keys=[kels.key(THIEF)], dig=icp.said, sn=1,
                           ndigs=[kels.dig(keys[2])], **kels.V2)
    with kels.validator("zero-next") as kevery:
        kels.give(kevery, kels.Event(icp, [keys[0].sign(icp.raw, index=0)]))
        kels.give(kevery, kels.Event(rot1, [THIEF.sign(rot1.raw, index=0, only=True)]))


def test_rotation_of_a_non_transferable_aid():
    """A non-transferable basic AID rotated by a key it never committed to."""
    owner = kels.witness("non-transferable")
    icp = eventing.incept(keys=[kels.key(owner)], code=MtrDex.Ed25519N, **kels.V2)
    rot1 = eventing.rotate(pre=icp.pre, keys=[kels.key(THIEF)], dig=icp.said, sn=1, ndigs=[],
                           nsith="0", **kels.V2)
    with kels.validator("non-transferable") as kevery:
        kels.give(kevery, kels.Event(icp, [owner.sign(icp.raw, index=0)]))
        kels.give(kevery, kels.Event(rot1, [THIEF.sign(rot1.raw, index=0, only=True)]))


def test_aid_under_an_mldsa_key():
    """An inception whose AID is its ML-DSA-65 key, transferable or not: keripy reads the event
    and fails to store the AID, longer than a key of its database."""
    for transferable, code in ((True, MtrDex.MLDSA_65), (False, MtrDex.MLDSA_65N)):
        owner = kels.mldsa("mldsa-aid", transferable=transferable)
        following = [kels.dig(kels.mldsa("mldsa-aid-next"))] if transferable else []
        icp = eventing.incept(keys=[kels.key(owner)], ndigs=following, code=code, **kels.V2)
        with kels.validator("mldsa-aid") as kevery:
            kels.give(kevery, kels.Event(icp, [owner.sign(icp.raw, index=0)]))
            assert not kevery.kevers


def test_delegator_under_an_mldsa_key():
    """A delegated inception whose delegator's AID is an ML-DSA-65 key."""
    keys = [kels.p256(f"mldsa-delegate-{n}") for n in range(2)]
    parse(eventing.delcept(keys=[kels.key(keys[0])], ndigs=[kels.dig(keys[1])],
                           delpre=kels.key(kels.mldsa("mldsa-aid")), **kels.V2).raw)


def test_seal_of_an_event_of_an_mldsa_aid():
    """An inception anchoring a key event seal whose AID is an ML-DSA-65 key."""
    said = Diger(ser=b"sealed", code=MtrDex.Blake3_256).qb64
    keys = [kels.p256(f"mldsa-seal-{n}") for n in range(2)]
    parse(eventing.incept(keys=[kels.key(keys[0])], ndigs=[kels.dig(keys[1])],
                          data=[dict(i=kels.key(kels.mldsa("mldsa-aid")), s="0", d=said)],
                          code=MtrDex.Blake3_256, **kels.V2).raw)


B64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"


def _recoded(serder, anchor, old, new):
    """The event's text with `old`, where it follows `anchor`, written as `new`, its body length
    and SAID made to fit: bytes keripy's writer never produces from any event."""
    raw = bytes(serder.raw).decode()
    at = raw.index(anchor + old) + len(anchor)
    text = raw[:at] + new + raw[at + len(old):]
    quadlets = (len(text) - 4) // 4
    text = "-F" + B64[quadlets >> 6] + B64[quadlets & 63] + text[4:]
    self_addressing = serder.pre == serder.said
    dummied = text[:20] + "#" * 44 + ("#" * 44 if self_addressing else text[64:108]) + text[108:]
    said = Diger(ser=dummied.encode(), code=MtrDex.Blake3_256).qb64
    return text[:20] + said + (said if self_addressing else text[64:108]) + text[108:]


def _one_key(**kwa):
    keys = [kels.p256(f"recoded-{n}") for n in range(3)]
    return eventing.incept(keys=[kels.key(keys[0])], ndigs=[kels.dig(keys[1])],
                           code=MtrDex.Blake3_256, **kels.V2, **kwa), keys


def test_next_threshold_no_signers_meet():
    """An inception whose next threshold is the one clause ["1/2"], which no signers meet."""
    icp, keys = _one_key()
    parse(_recoded(icp, kels.key(keys[0]), "MAAB", coring.Bexter(bext="1s2").qb64).encode())


def test_current_threshold_no_signers_meet():
    """An inception whose current threshold is the one clause ["1/2"], which no signers meet."""
    icp, _ = _one_key()
    parse(_recoded(icp, icp.pre + "MAAA", "MAAB", coring.Bexter(bext="1s2").qb64).encode())


def test_sequence_number_under_a_longer_code():
    """keripy's one-key inception with its sequence number 0 written under `0H`, 8 characters
    where `MAAA` takes 4."""
    icp, _ = _one_key()
    parse(_recoded(icp, icp.pre, "MAAA", "0HAAAAAA").encode())


def test_key_list_under_a_big_count_code():
    """keripy's one-key inception with its key list under the big count code `--J`, where the
    small one holds it."""
    icp, keys = _one_key()
    header = counting.Counter(code=counting.Codens.GenericListGroup, count=12,
                              version=Vrsn_2_0).qb64
    parse(_recoded(icp, "MAAB", header + kels.key(keys[0]),
                   "--JAAAAM" + kels.key(keys[0])).encode())


def test_digest_seals_split_into_two_groups():
    """An inception anchoring 2 digest seals in 2 groups of one, where keripy writes one group of
    both."""
    first, second = (Diger(ser=name.encode(), code=MtrDex.Blake3_256).qb64
                     for name in ("seal-1", "seal-2"))
    icp, _ = _one_key(data=[dict(d=first), dict(d=second)])
    parse(_recoded(icp, "", "-JAX-QAW" + first + second,
                   "-JAY-QAL" + first + "-QAL" + second).encode())


def test_weight_not_reduced():
    """An inception whose current threshold holds the weight 2/4, which keripy writes 1/2."""
    keys = [kels.p256(f"unreduced-{n}") for n in range(4)]
    icp = eventing.incept(keys=[kels.key(keys[0]), kels.key(keys[1])], isith=["1/2", "1/2"],
                          ndigs=[kels.dig(keys[2]), kels.dig(keys[3])],
                          code=MtrDex.Blake3_256, **kels.V2)
    parse(_recoded(icp, icp.pre + "MAAA", coring.Bexter(bext="1s2c1s2").qb64,
                   coring.Bexter(bext="2s4c1s2").qb64).encode())


def test_threshold_under_a_big_code():
    """Inceptions whose current threshold takes a big Base64 string code, one for each lead, over
    the one key that keeps the vector short: a validator refuses more weights than keys."""
    icp, _ = _one_key()
    long = ["40000000000001/1000000000000037"] * 512
    for code, rest in (("7AAA", []), ("8AAA", ["1/1000"]), ("9AAA", ["1"])):
        serder = serdering.SerderKERI(sad={**icp.sad, "kt": [*long, *rest]}, makify=True)
        assert f"{serder.pre}MAAA{code}".encode() in serder.raw
        parse(serder.raw)
