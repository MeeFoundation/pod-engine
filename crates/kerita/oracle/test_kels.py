"""KELs on P-256 keys the crate is held to, built with keripy: an establishment-only KEL whose
rotation 1 commits to other weights than its current keys carry, whose rotation 2 is a partial
rotation signed under two different indices, whose every establishment event anchors a digest
seal, and whose rotation 3 changes its witnesses with the cut witness's receipt as a couple;
beside it, a delegation that an establishment-only delegator approves with rotations, and a
digest seal that approves nothing; then an identity that moves from P-256 to ML-DSA-65 keys, and
one whose keys and witnesses are ML-DSA-65 keys alone.
Each test is one validator's view; the harvest records every event the validator is given and
what keripy answers. Seeds are fixed and signing is deterministic (determinism.py), so a
regeneration writes the same bytes.
"""
import contextlib
import hashlib

from keri.core import eventing, signing
from keri.core.coring import Diger, MtrDex, Number
from keri.db import basing
from keri.kering import Kinds, TraitDex, Vrsn_2_0

V2 = dict(version=Vrsn_2_0, kind=Kinds.cesr)


def _seed(name):
    return hashlib.blake2b(name.encode(), digest_size=32).digest()


def p256(name):
    return signing.Signer(raw=_seed(name), code=MtrDex.ECDSA_256r1_Seed, transferable=True)


def mldsa(name, transferable=True):
    return signing.Signer(raw=_seed(name), code=MtrDex.MLDSA_65_Seed, transferable=transferable)


def witness(name):
    return signing.Signer(raw=_seed(name), code=MtrDex.Ed25519_Seed, transferable=False)


def dig(signer):
    return Diger(ser=signer.verfer.qb64b).qb64


def key(signer):
    return signer.verfer.qb64


PHONE = [p256(f"phone-{n}") for n in range(5)]
LAPTOP = [p256(f"laptop-{n}") for n in range(3)]
PAPER = p256("paper")
WITNESSES = [witness(f"witness-{n}") for n in range(4)]
W_RIVAL = witness("witness-rival")
MALLORY = p256("mallory")


class Event:
    def __init__(self, serder, sigers, wigers=(), source=None, cigars=()):
        self.serder, self.sigers, self.wigers, self.source = serder, list(sigers), list(wigers), source
        self.cigars = list(cigars)


def _seal(n):
    return dict(d=Diger(ser=f"anchored data {n}".encode()).qb64)


def _identity():
    """The identity KEL, witnessed by 2 of 3 witnesses."""
    wits = [key(w) for w in WITNESSES[:3]]
    icp = eventing.incept(keys=[key(PHONE[0])], isith=["1"],
                          ndigs=[dig(PHONE[1]), dig(PAPER)], nsith=["1", "1"],
                          wits=wits, toad=2, cnfg=[TraitDex.EstOnly], data=[_seal(0)],
                          code=MtrDex.Blake3_256, **V2)
    pre = icp.pre
    # The phone, committed at weight 1, signs alone, and commits to weights of 1/2.
    rot1 = eventing.rotate(pre=pre, keys=[key(PHONE[1])], dig=icp.said, sn=1, isith=["1"],
                           ndigs=[dig(PHONE[2]), dig(LAPTOP[0]), dig(PAPER)],
                           nsith=["1/2", "1/2", "1"], wits=wits, toad=2, data=[_seal(1)], **V2)

    def rot2_by(keys):
        return eventing.rotate(pre=pre, keys=keys, dig=rot1.said, sn=2, isith=["1/2", "1/2"],
                               ndigs=[dig(LAPTOP[1]), dig(PHONE[3]), dig(PAPER)],
                               nsith=["1/2", "1/2", "1"], wits=wits, toad=2, data=[_seal(2)],
                               **V2)

    # Laptop and phone sign at prior-next slots 1 and 0, current 0 and 1.
    rot2 = rot2_by([key(LAPTOP[0]), key(PHONE[2])])
    # Mallory's key at the phone's slot, never committed.
    forged = rot2_by([key(LAPTOP[0]), key(MALLORY)])
    # The paper and a key never committed: the paper's exposure meets the prior next threshold,
    # the new key's signature the current one beside the paper's.
    renewed = rot2_by([key(PAPER), key(MALLORY)])

    def rot3_adding(added):
        return eventing.rotate(pre=pre, keys=[key(LAPTOP[1]), key(PHONE[3])], dig=rot2.said,
                               sn=3, isith=["1/2", "1/2"],
                               ndigs=[dig(LAPTOP[2]), dig(PHONE[4]), dig(PAPER)],
                               nsith=["1/2", "1/2", "1"], wits=wits, cuts=[wits[0]],
                               adds=[key(added)], toad=2, data=[_seal(3)], **V2)

    # Witness 0 is cut and witness 3 added; the rival adds W-rival instead.
    rot3, rival = rot3_adding(WITNESSES[3]), rot3_adding(W_RIVAL)
    ixn = eventing.interact(pre=pre, dig=rot3.said, sn=4, **V2)

    def signed(serder, *signers):
        return [s.sign(serder.raw, index=i, ondex=o) for s, i, o in signers]

    def receipts(serder, *witnesses):
        """Each witness's receipt indexed at its place in the list the event falls under."""
        return [w.sign(serder.raw, index=i) for w, i in witnesses]

    w0, w1, _, w3 = WITNESSES
    old = ((w0, 0), (w1, 1))
    both = ((LAPTOP[0], 0, 1), (PHONE[2], 1, 0))
    rot3_signers = ((LAPTOP[1], 0, 0), (PHONE[3], 1, 1))
    return {
        "icp-bare": Event(icp, signed(icp, (PHONE[0], 0, None))),
        "icp": Event(icp, signed(icp, (PHONE[0], 0, None)), receipts(icp, *old)),
        "rot1": Event(rot1, signed(rot1, (PHONE[1], 0, 0)), receipts(rot1, *old)),
        "rot2-short": Event(rot2, signed(rot2, both[0]), receipts(rot2, *old)),
        "rot2-forged": Event(forged, signed(forged, both[0], (MALLORY, 1, 0)),
                             receipts(forged, *old)),
        "rot2": Event(rot2, signed(rot2, *both), receipts(rot2, *old)),
        "rot2-renewed-alone": Event(renewed, signed(renewed, (PAPER, 0, 2)),
                                    receipts(renewed, *old)),
        "rot2-renewed": Event(renewed, signed(renewed, (PAPER, 0, 2), (MALLORY, 1, 2)),
                              receipts(renewed, *old)),
        "rot2-renewed-current": Event(renewed, [*signed(renewed, (PAPER, 0, 2)),
                                                MALLORY.sign(renewed.raw, index=1, only=True)],
                                      receipts(renewed, *old)),
        "rot3-cut-receipt": Event(rot3, signed(rot3, *rot3_signers),
                                  cigars=[w0.sign(rot3.raw)]),
        "rot3": Event(rot3, signed(rot3, *rot3_signers), receipts(rot3, (w1, 0), (w3, 2)),
                      cigars=[w0.sign(rot3.raw)]),
        "rival": Event(rival, signed(rival, *rot3_signers), receipts(rival, (w1, 0), (W_RIVAL, 2))),
        "ixn": Event(ixn, signed(ixn, (LAPTOP[2], 0, None)), receipts(ixn, (w1, 0))),
    }


IDENTITY = _identity()


@contextlib.contextmanager
def validator(name, controls=()):
    """A validator, controlling the AIDs `controls` names."""
    with basing.openDB(name=name, temp=True) as db:
        for pre in controls:
            db.prefixes.add(pre)
        yield eventing.Kevery(db=db, lax=False, local=False)


def give(kevery, event, local=False):
    """Gives a validator one event, from its own source when `local`; keripy's answer is what
    the harvest records. Receipt couples go through the harvest's wrapper (harvest.py), which
    hands them to keripy after the event, as keripy's parser does."""
    source = ({} if event.source is None else
              dict(delsner=Number(num=event.source[0]), delsger=Diger(qb64=event.source[1])))
    couples = dict(cigars=event.cigars) if event.cigars else {}
    with contextlib.suppress(Exception):
        kevery.processEvent(serder=event.serder, sigers=event.sigers, wigers=event.wigers,
                            local=local, **source, **couples)


def retry(kevery):
    """keripy gives every escrowed event to its validator again."""
    with contextlib.suppress(Exception):
        kevery.processEscrows()


def test_identity_in_order():
    """Bob's validator: the identity KEL in order, its inception without receipts first, then
    the rival rotation 3 and an interaction event in the establishment-only KEL."""
    with validator("bob") as kevery:
        for name in ("icp-bare", "icp", "rot1", "rot2", "rot3", "rival", "ixn"):
            give(kevery, IDENTITY[name])


def test_one_signer_short():
    """Carol's validator: rotation 2 with the laptop's signature alone waits, and so does one
    whose second signer's key was never committed; with both signers it is accepted."""
    with validator("carol") as kevery:
        for name in ("icp", "rot1", "rot2-short", "rot2-forged", "rot2"):
            give(kevery, IDENTITY[name])


def test_new_key_signs_toward_the_current_threshold():
    """Ivan's validator: rotation 2 by the paper alone waits; with a key never committed signing
    beside it, at the paper's prior-next index, it is accepted: that signature counts toward the
    current threshold and not the prior next one."""
    with validator("ivan") as kevery:
        for name in ("icp", "rot1", "rot2-renewed-alone", "rot2-renewed"):
            give(kevery, IDENTITY[name])


def test_new_key_signs_in_the_current_list_alone():
    """Judy's validator: the same rotation with the new key's signature indexed into the current
    keys alone is accepted."""
    with validator("judy") as kevery:
        for name in ("icp", "rot1", "rot2-renewed-current"):
            give(kevery, IDENTITY[name])


def test_cut_witness_receipt():
    """Dave's validator: rotation 3 with the cut witness's receipt couple alone waits; with the
    receipts of 2 witnesses of the list it sets beside that couple, it is accepted."""
    with validator("dave") as kevery:
        for name in ("icp", "rot1", "rot2", "rot3-cut-receipt", "rot3"):
            give(kevery, IDENTITY[name])


def test_cut_witness_couple_is_replayed():
    """Heidi's validator: once rotation 3 is accepted, keripy holds 2 indexed signatures of
    witnesses for it and the cut witness's receipt apart, as a couple, and the message it
    replays for the rotation carries that couple."""
    rot3, cut = IDENTITY["rot3"], WITNESSES[0]
    with validator("heidi") as kevery:
        for name in ("icp", "rot1", "rot2", "rot3"):
            give(kevery, IDENTITY[name])
        keys = (rot3.serder.pre, rot3.serder.said)
        assert len(kevery.db.wigs.get(keys=keys)) == 2
        assert [prefixer.qb64 for prefixer, _ in kevery.db.rcts.get(keys=keys)] == [key(cut)]
        replayed = bytes(kevery.db.cloneEvtMsg(pre=rot3.serder.preb, fn=3, dig=rot3.serder.saidb))
        assert (key(cut) + cut.sign(rot3.serder.raw).qb64).encode() in replayed


def test_controller_accepts_its_own_events_without_receipts():
    """The phone, the identity's controller: the inception and rotation 1, made on the phone,
    are accepted without receipts. Paired: Bob's validator, given the same rotation from the
    network, waits for them."""
    icp, rot1 = IDENTITY["icp"], IDENTITY["rot1"]
    bare = Event(rot1.serder, rot1.sigers)
    with validator("phone", controls=[icp.serder.pre]) as kevery:
        give(kevery, Event(icp.serder, icp.sigers), local=True)
        give(kevery, bare, local=True)
    with validator("bob-remote") as kevery:
        give(kevery, icp)
        give(kevery, bare)


def test_out_of_order():
    """Frank's validator: rotation 2 before rotation 1 waits, and is accepted once
    rotation 1 is."""
    with validator("frank") as kevery:
        give(kevery, IDENTITY["icp"])
        give(kevery, IDENTITY["rot2"])
        give(kevery, IDENTITY["rot1"])
        retry(kevery)


def _delegation():
    """Erin's establishment-only KEL, whose rotations 1 and 2 each approve the inception of an
    AID Erin delegates by a key event seal; the second delegate names its approval by a seal
    source couple."""
    erin = [p256(f"erin-{n}") for n in range(4)]
    delegates = [[p256(f"delegate-{d}-{n}") for n in range(2)] for d in range(2)]
    icp = eventing.incept(keys=[key(erin[0])], ndigs=[dig(erin[1])], cnfg=[TraitDex.EstOnly],
                          code=MtrDex.Blake3_256, **V2)
    dips = [eventing.delcept(keys=[key(d[0])], delpre=icp.pre, ndigs=[dig(d[1])], **V2)
            for d in delegates]
    rot1 = eventing.rotate(pre=icp.pre, keys=[key(erin[1])], dig=icp.said, sn=1,
                           ndigs=[dig(erin[2])],
                           data=[dict(i=dips[0].pre, s="0", d=dips[0].said)], **V2)
    rot2 = eventing.rotate(pre=icp.pre, keys=[key(erin[2])], dig=rot1.said, sn=2,
                           ndigs=[dig(erin[3])],
                           data=[dict(i=dips[1].pre, s="0", d=dips[1].said)], **V2)
    return (Event(icp, [erin[0].sign(icp.raw, index=0)]),
            Event(dips[0], [delegates[0][0].sign(dips[0].raw, index=0)]),
            Event(rot1, [erin[1].sign(rot1.raw, index=0, ondex=0)]),
            Event(rot2, [erin[2].sign(rot2.raw, index=0, ondex=0)]),
            Event(dips[1], [delegates[1][0].sign(dips[1].raw, index=0)],
                  source=(2, rot2.said)))


def test_delegation_approved_by_rotations():
    """Kim's validator: a delegated inception given before the rotation that approves it waits,
    and is accepted once that rotation is; one given after its approving rotation, with the seal
    source couple attached, is accepted at once."""
    icp, dip1, rot1, rot2, dip2 = _delegation()
    with validator("kim") as kevery:
        give(kevery, icp)
        give(kevery, dip1)
        give(kevery, rot1)
        retry(kevery)
        give(kevery, rot2)
        give(kevery, dip2)


def _digest_sealed():
    """Leo's KEL, whose rotation 1 anchors a digest seal of a delegated inception."""
    delegate = [p256(f"leo-delegate-{n}") for n in range(2)]
    keys = [p256(f"leo-{n}") for n in range(3)]
    icp = eventing.incept(keys=[key(keys[0])], ndigs=[dig(keys[1])], cnfg=[TraitDex.EstOnly],
                          code=MtrDex.Blake3_256, **V2)
    dip = eventing.delcept(keys=[key(delegate[0])], delpre=icp.pre, ndigs=[dig(delegate[1])],
                           **V2)
    rot1 = eventing.rotate(pre=icp.pre, keys=[key(keys[1])], dig=icp.said, sn=1,
                           ndigs=[dig(keys[2])], data=[dict(d=dip.said)], **V2)
    return (Event(icp, [keys[0].sign(icp.raw, index=0)]),
            Event(dip, [delegate[0].sign(dip.raw, index=0)]),
            Event(rot1, [keys[1].sign(rot1.raw, index=0, ondex=0)]))


def test_digest_seal_approves_nothing():
    """Grace's validator: a delegated inception its delegator seals by digest alone waits for
    good."""
    icp, dip, rot1 = _digest_sealed()
    with validator("grace") as kevery:
        give(kevery, icp)
        give(kevery, dip)
        give(kevery, rot1)
        retry(kevery)


# The order of the P-256 group: a signature (r, s) verifies as (r, n - s) too.
P256_ORDER = 0xFFFFFFFF00000000FFFFFFFFFFFFFFFFBCE6FAADA7179E84F3B9CAC2FC632551


def test_high_s_signature():
    """Heidi's validator: an inception whose P-256 signature carries the high S value."""
    from keri.core.indexing import Siger

    keys = [p256(f"heidi-{n}") for n in range(2)]
    icp = eventing.incept(keys=[key(keys[0])], ndigs=[dig(keys[1])], code=MtrDex.Blake3_256, **V2)
    low = keys[0].sign(icp.raw, index=0)
    r, s = low.raw[:32], int.from_bytes(low.raw[32:], "big")
    high = max(s, P256_ORDER - s).to_bytes(32, "big")
    siger = Siger(raw=r + high, code=low.code, index=low.index, ondex=low.ondex,
                  verfer=low.verfer)
    with validator("heidi") as kevery:
        give(kevery, Event(icp, [siger]))


def _post_quantum():
    """An identity whose P-256 key hands over to ML-DSA-65 keys, witnessed by one Ed25519 witness:
    rotation 1 seats the first of them, rotation 2 two more, each signature under two different
    indices, and rotation 3 one committed key beside a key never committed."""
    old = p256("post-quantum")
    keys = [mldsa(f"post-quantum-{n}") for n in range(5)]
    new, thief = mldsa("post-quantum-new"), mldsa("post-quantum-thief")
    wit = WITNESSES[0]
    icp = eventing.incept(keys=[key(old)], ndigs=[dig(keys[0])], wits=[key(wit)], toad=1,
                          cnfg=[TraitDex.EstOnly], code=MtrDex.Blake3_256, **V2)

    def rotation(sn, prior, signers, following):
        return eventing.rotate(pre=icp.pre, keys=[key(s) for s in signers], dig=prior.said, sn=sn,
                               isith=str(len(signers)), ndigs=[dig(s) for s in following],
                               nsith="1" if sn == 2 else str(len(following)),
                               wits=[key(wit)], toad=1, **V2)

    rot1 = rotation(1, icp, keys[:1], keys[1:3])
    rot2 = rotation(2, rot1, [keys[2], keys[1]], keys[3:])
    rot3 = rotation(3, rot2, [new, keys[3]], keys[4:])

    def event(serder, *sigers):
        return Event(serder, sigers, [wit.sign(serder.raw, index=0)])

    def crossed(first, second):
        return event(rot2, first.sign(rot2.raw, index=0, ondex=1),
                     second.sign(rot2.raw, index=1, ondex=0))

    return {
        "icp": event(icp, old.sign(icp.raw, index=0)),
        "rot1-forged": event(rot1, thief.sign(rot1.raw, index=0, ondex=0)),
        "rot1": event(rot1, keys[0].sign(rot1.raw, index=0, ondex=0)),
        "rot2-forged": crossed(keys[2], thief),
        "rot2": crossed(keys[2], keys[1]),
        "rot3-short": event(rot3, new.sign(rot3.raw, index=0, only=True)),
        "rot3": event(rot3, new.sign(rot3.raw, index=0, only=True),
                      keys[3].sign(rot3.raw, index=1, ondex=0)),
    }


def test_post_quantum_identity():
    """Nina's validator: an identity's ML-DSA-65 keys rotate it; a rotation carrying the
    signature of a key it does not list waits, and so does one no committed key signed."""
    events = _post_quantum()
    with validator("nina") as kevery:
        for event in events.values():
            give(kevery, event)


def _post_quantum_witnesses():
    """An identity on ML-DSA-65 keys under 2 of 3 witnesses whose AIDs are ML-DSA-65 keys;
    rotation 1 cuts witness 0 and adds witness 3."""
    keys = [mldsa(f"post-quantum-witnessed-{n}") for n in range(3)]
    wits = [mldsa(f"post-quantum-witness-{n}", transferable=False) for n in range(4)]
    listed = [key(w) for w in wits[:3]]
    icp = eventing.incept(keys=[key(keys[0])], ndigs=[dig(keys[1])], wits=listed, toad=2,
                          cnfg=[TraitDex.EstOnly], code=MtrDex.Blake3_256, **V2)
    rot1 = eventing.rotate(pre=icp.pre, keys=[key(keys[1])], dig=icp.said, sn=1,
                           ndigs=[dig(keys[2])], wits=listed, cuts=[key(wits[0])],
                           adds=[key(wits[3])], toad=2, **V2)

    def event(serder, signer, *receipts, cigars=()):
        return Event(serder, [signer.sign(serder.raw, index=0, ondex=0)],
                     [w.sign(serder.raw, index=i) for w, i in receipts], cigars=cigars)

    w0, w1, _, w3 = wits
    couple = [w0.sign(rot1.raw)]
    return {
        "icp-short": event(icp, keys[0], (w0, 0)),
        "icp-forged": event(icp, keys[0], (w0, 0), (w3, 1)),
        "icp": event(icp, keys[0], (w0, 0), (w1, 1)),
        "rot1-cut-receipt": event(rot1, keys[1], cigars=couple),
        "rot1": event(rot1, keys[1], (w1, 0), (w3, 2), cigars=couple),
    }


def test_post_quantum_witnesses():
    """Olivia's validator: an identity's ML-DSA-65 witnesses receipt its events; an inception
    with one receipt waits, and so does one whose second receipt is of a witness it does not
    list, and a rotation with the receipt of the witness it cuts alone."""
    with validator("olivia") as kevery:
        for event in _post_quantum_witnesses().values():
            give(kevery, event)


def test_mldsa_signatures_past_the_small_index():
    """ML-DSA-65 signatures of the lists' 65th key, in both lists and in the current one alone:
    the big codes keripy writes past index 63."""
    signer = mldsa("post-quantum-0")
    for only, code in ((False, "3G"), (True, "3H")):
        siger = signer.sign(b"a message", index=64, only=only)
        assert siger.code == code
        assert signer.verfer.verify(siger.raw, b"a message")
    assert signer.verfer.verify(signer.sign(b"a message").raw, b"a message")


def test_non_transferable_mldsa_key():
    """A non-transferable ML-DSA-65 key, as a witness's AID is."""
    assert mldsa("post-quantum-0", transferable=False).verfer.code == MtrDex.MLDSA_65N
