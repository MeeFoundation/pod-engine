//! What a rotation changes, read from the rotation and the previous establishment event and
//! from nothing its sender says (ADR-0017 DR-29). Spec: `pdn-keri/rotations`.

use alloc::borrow::ToOwned;
use alloc::collections::BTreeSet;
use alloc::vec::Vec;

use kerita::event::{Event, Seal};
use kerita::primitive::{Primitive, Refusal};

use crate::draft::KeyCommitment;
use crate::roles::{Device, RecordKey, Recovery, Role, RoleStatement};
use crate::rules;
use crate::state::IdentityState;

/// The external co-signer's commitment across a rotation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoSigner {
    pub before: Option<Primitive>,
    pub after: Option<Primitive>,
    /// Whether a current key of the rotation is the key behind `before`.
    pub signs: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changes {
    /// Each with the digest of its next key: with the record key, what the code that approves a
    /// linking is derived from.
    pub linked: Vec<(Device, Primitive)>,
    pub revoked: Vec<Device>,
    /// Devices that stay and whose next-key digest differs although their key does not sign: the
    /// rules refuse such a rotation (`Rule::Recommitted`).
    pub recommitted: Vec<Device>,
    pub witnesses_added: Vec<Primitive>,
    pub witnesses_removed: Vec<Primitive>,
    /// The witness threshold before and after.
    pub witness_threshold: (u128, u128),
    pub co_signer: CoSigner,
    /// The recovery keys' digests that the rotation leaves out, each with its kind.
    pub recovery_left: Vec<(Recovery, Primitive)>,
    pub recovery_came: Vec<(Recovery, Primitive)>,
}

impl Changes {
    /// The changes of `rotation` whether or not it passes the rules; refused for a rotation that
    /// does not follow `previous` or does not anchor `roles`.
    ///
    /// `own` is the reader's record key in `rotation` and the next key it made; `rotation` is
    /// refused unless it commits that one entry to that key, which no other party can check. None
    /// for a reader without an entry: the external co-signer, or a device that leaves.
    pub fn read(
        previous: &IdentityState,
        rotation: &Event,
        roles: &RoleStatement,
        own: Option<(&RecordKey, &KeyCommitment)>,
    ) -> Result<Self, Refusal> {
        paired(previous, rotation, roles)?;
        let state = previous.key_state();
        let before = entries(state.next_digests(), previous.roles());
        let after = entries(rotation.next_digests(), roles);
        if let Some((record_key, next)) = own {
            committed(&after, record_key, next)?;
        }
        let signing = rotation
            .keys()
            .iter()
            .map(rules::commitment)
            .collect::<Result<Vec<_>, _>>()?;
        let signing: BTreeSet<&str> = signing.iter().map(Primitive::to_text).collect();
        let device = |key: &RecordKey| Device::new(state.prefix(), key.clone());
        let devices = |from: &[Entry<'_>], absent_in: &[Entry<'_>]| {
            let listed: BTreeSet<&RecordKey> = absent_in
                .iter()
                .filter_map(|(_, role)| role.record_key())
                .collect();
            from.iter()
                .filter_map(|(digest, role)| Some((role.record_key()?, *digest)))
                .filter(|(key, _)| !listed.contains(key))
                .map(|(key, digest)| Ok((device(key)?, digest.clone())))
                .collect::<Result<Vec<_>, Refusal>>()
        };
        let recommitted = rules::recommitted(previous, rotation, roles)
            .into_iter()
            .map(device)
            .collect::<Result<Vec<_>, _>>()?;
        let co_signer = |side: &[Entry<'_>]| {
            side.iter()
                .find(|(_, role)| matches!(role, Role::CoSigner))
                .map(|(digest, _)| (*digest).clone())
        };
        let co_signer_before = co_signer(&before);
        Ok(Self {
            linked: devices(&after, &before)?,
            revoked: devices(&before, &after)?
                .into_iter()
                .map(|(device, _)| device)
                .collect(),
            recommitted,
            witnesses_added: rotation.adds().to_vec(),
            witnesses_removed: rotation.cuts().to_vec(),
            witness_threshold: (
                state.witness_threshold(),
                rotation.witness_threshold().unwrap_or(0),
            ),
            co_signer: CoSigner {
                signs: co_signer_before
                    .as_ref()
                    .is_some_and(|digest| signing.contains(digest.to_text())),
                before: co_signer_before,
                after: co_signer(&after),
            },
            recovery_left: recovery(&before, &after),
            recovery_came: recovery(&after, &before),
        })
    }

    /// Whether the rotation commits again to every recovery key the previous event commits to.
    pub fn recommits_recovery(&self) -> bool {
        self.recovery_left.is_empty()
    }
}

/// Refuses a pair the changes are not read of: `rotation` follows `previous`, and `roles` is the
/// statement it anchors, with an entry for each next key.
fn paired(
    previous: &IdentityState,
    rotation: &Event,
    roles: &RoleStatement,
) -> Result<(), Refusal> {
    let state = previous.key_state();
    let follows = rotation.prefix() == state.prefix()
        && rotation.prior() == Some(state.said())
        && state.sn().checked_add(1) == Some(rotation.sn());
    if !follows {
        return Err(Refusal::Invalid(
            "a rotation that does not follow the previous event".to_owned(),
        ));
    }
    if !matches!(rotation.seals(), [Seal::Digest(said)] if said == roles.said()) {
        return Err(Refusal::Invalid(
            "a role statement the rotation does not anchor".to_owned(),
        ));
    }
    if roles.roles().len() != rotation.next_digests().len() {
        return Err(Refusal::Invalid(
            "a role statement of another number of entries than the event has next keys".to_owned(),
        ));
    }
    Ok(())
}

/// Refuses a rotation that holds other than one entry under `record_key`, or another next key
/// there than `next`.
fn committed(
    after: &[Entry<'_>],
    record_key: &RecordKey,
    next: &KeyCommitment,
) -> Result<(), Refusal> {
    let held: Vec<&Primitive> = after
        .iter()
        .filter(|(_, role)| role.record_key() == Some(record_key))
        .map(|(digest, _)| *digest)
        .collect();
    if held == [next.digest()] {
        Ok(())
    } else {
        Err(Refusal::Invalid(
            "a rotation that does not commit the reader's entry to the next key it made".to_owned(),
        ))
    }
}

type Entry<'a> = (&'a Primitive, &'a Role);

fn entries<'a>(digests: &'a [Primitive], roles: &'a RoleStatement) -> Vec<Entry<'a>> {
    digests.iter().zip(roles.roles()).collect()
}

/// The recovery commitments of `from` that `absent_in` does not hold under the same kind.
fn recovery(from: &[Entry<'_>], absent_in: &[Entry<'_>]) -> Vec<(Recovery, Primitive)> {
    let held: BTreeSet<(Recovery, &str)> = absent_in
        .iter()
        .filter_map(recovery_commitment)
        .map(|(kind, digest)| (kind, digest.to_text()))
        .collect();
    from.iter()
        .filter_map(recovery_commitment)
        .filter(|(kind, digest)| !held.contains(&(*kind, digest.to_text())))
        .map(|(kind, digest)| (kind, digest.clone()))
        .collect()
}

fn recovery_commitment<'a>((digest, role): &Entry<'a>) -> Option<(Recovery, &'a Primitive)> {
    match role {
        Role::Recovery(kind) => Some((*kind, digest)),
        Role::Device(_) | Role::CoSigner => None,
    }
}
