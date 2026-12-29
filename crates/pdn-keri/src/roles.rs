//! The role statement an establishment event anchors, and the device id it gives each device.
//! Spec: `pdn-keri/role-statement`.

use alloc::borrow::ToOwned;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use kerita::count;
use kerita::primitive::{Primitive, Refusal};

/// The domain tag a role statement opens with, under the 11-character tag code.
const DOMAIN_TAG: &str = "pdn_role_v1";
const DOMAIN_TAG_CODE: &str = "Z";
const ROLE_CODE: &str = "X";
const GROUP: &str = "-J";
const SAID_LENGTH: usize = 44;
const DUMMY: &str = "############################################";
const DEVICE_ID_CONTEXT: &str = "pdn/device-id/v1";
/// The code of every key of a key set and of a device's record key: ML-DSA-65, transferable.
pub(crate) const ML_DSA_65: &str = "2AAE";

/// A device's record key: an ML-DSA-65 key under `2AAE`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RecordKey(String);

impl RecordKey {
    pub fn new(key: &Primitive) -> Result<Self, Refusal> {
        if key.code() == ML_DSA_65 {
            Ok(Self(key.to_text().to_owned()))
        } else {
            Err(Refusal::Invalid(format!(
                "a record key under {}, where a device's record key is an ML-DSA-65 key",
                key.code()
            )))
        }
    }

    pub fn to_text(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Recovery {
    Paper,
    Service,
}

/// The role a role statement gives one next-key digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Role {
    Device(RecordKey),
    CoSigner,
    Recovery(Recovery),
}

impl Role {
    fn tag(&self) -> &'static str {
        match self {
            Self::Device(_) => "dev",
            Self::CoSigner => "cos",
            Self::Recovery(Recovery::Paper) => "pap",
            Self::Recovery(Recovery::Service) => "svc",
        }
    }

    pub fn record_key(&self) -> Option<&RecordKey> {
        match self {
            Self::Device(key) => Some(key),
            Self::CoSigner | Self::Recovery(_) => None,
        }
    }
}

/// A role statement: the role of each next-key digest of the event that anchors it, in the
/// digests' order, with the exact text its SAID covers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoleStatement {
    roles: Vec<Role>,
    said: Primitive,
    text: String,
}

impl RoleStatement {
    pub fn new(roles: Vec<Role>) -> Result<Self, Refusal> {
        let body = |said: &str| -> Result<String, Refusal> {
            let tag = Primitive::tag(DOMAIN_TAG_CODE, DOMAIN_TAG)?;
            let entries = roles.iter().try_fold(String::new(), |mut text, role| {
                text.push_str(Primitive::tag(ROLE_CODE, role.tag())?.to_text());
                if let Role::Device(key) = role {
                    text.push_str(key.to_text());
                }
                Ok::<_, Refusal>(text)
            })?;
            let content = format!("{}{said}{entries}", tag.to_text());
            Ok(format!(
                "{}{content}",
                count::write(GROUP, content.len() / 4)?
            ))
        };
        let said = Primitive::new("E", blake3::hash(body(DUMMY)?.as_bytes()).as_bytes())?;
        let text = body(said.to_text())?;
        Ok(Self { roles, said, text })
    }

    /// The statement `bytes` start with, and how many bytes it takes; a group of more than
    /// `limit` quadlets is refused before it is read.
    pub fn read(bytes: &[u8], limit: usize) -> Result<(Self, usize), Refusal> {
        let (group, header) = count::read_bytes(bytes)?;
        if group.code != GROUP {
            return Err(Refusal::Invalid(format!(
                "a group under {}, where a role statement is a generic list",
                group.code
            )));
        }
        if group.quadlets > limit {
            return Err(Refusal::OverLimit(format!(
                "a role statement of {} quadlets",
                group.quadlets
            )));
        }
        let end = group
            .quadlets
            .checked_mul(4)
            .and_then(|content| content.checked_add(header))
            .ok_or_else(|| Refusal::Malformed("a role statement's length".to_owned()))?;
        let text = bytes
            .get(..end)
            .and_then(|t| core::str::from_utf8(t).ok())
            .ok_or_else(|| Refusal::Malformed("a role statement cut short".to_owned()))?;
        let statement = Self::new(entries(text.get(header..).unwrap_or_default())?)?;
        // One comparison covers the SAID and every way of writing the same roles otherwise.
        if statement.text == text {
            Ok((statement, end))
        } else {
            Err(Refusal::Invalid(
                "a role statement whose SAID is not its own".to_owned(),
            ))
        }
    }

    pub fn roles(&self) -> &[Role] {
        &self.roles
    }

    pub fn said(&self) -> &Primitive {
        &self.said
    }

    /// The exact text the SAID covers, which the size limit counts.
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn record_keys(&self) -> impl Iterator<Item = &RecordKey> {
        self.roles.iter().filter_map(Role::record_key)
    }

    /// The devices the statement lists, each with its device id in the identity `aid` names.
    pub fn devices(&self, aid: &Primitive) -> Result<Vec<Device>, Refusal> {
        self.record_keys()
            .map(|key| Device::new(aid, key.clone()))
            .collect()
    }
}

/// The roles a statement's content holds, after its domain tag and its SAID.
fn entries(content: &str) -> Result<Vec<Role>, Refusal> {
    let (tag, used) = Primitive::read_prefix(content)?;
    if tag.code() != DOMAIN_TAG_CODE || tag.soft() != DOMAIN_TAG {
        return Err(Refusal::Invalid(
            "a group that is no role statement".to_owned(),
        ));
    }
    let mut rest = content
        .get(used..)
        .and_then(|after| after.get(SAID_LENGTH..))
        .ok_or_else(|| Refusal::Malformed("a role statement without its SAID".to_owned()))?;
    let mut roles = Vec::new();
    while !rest.is_empty() {
        let (role, used) = entry(rest)?;
        roles.push(role);
        rest = rest.get(used..).unwrap_or_default();
    }
    Ok(roles)
}

fn entry(text: &str) -> Result<(Role, usize), Refusal> {
    let (tag, used) = Primitive::read_prefix(text)?;
    if tag.code() != ROLE_CODE {
        return Err(Refusal::Invalid(format!(
            "{} where a role's tag stands",
            tag.code()
        )));
    }
    match tag.soft() {
        "cos" => Ok((Role::CoSigner, used)),
        "pap" => Ok((Role::Recovery(Recovery::Paper), used)),
        "svc" => Ok((Role::Recovery(Recovery::Service), used)),
        "dev" => {
            let (key, more) = Primitive::read_prefix(text.get(used..).unwrap_or_default())?;
            Ok((
                Role::Device(RecordKey::new(&key)?),
                used.saturating_add(more),
            ))
        }
        other => Err(Refusal::Invalid(format!("a role {other:?}"))),
    }
}

/// A device id: Blake3 in its key derivation mode over the identity's AID and the device's
/// record key, written as a digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceId(Primitive);

impl DeviceId {
    pub fn new(aid: &Primitive, record_key: &RecordKey) -> Result<Self, Refusal> {
        let mut hasher = blake3::Hasher::new_derive_key(DEVICE_ID_CONTEXT);
        hasher.update(aid.to_text().as_bytes());
        hasher.update(record_key.to_text().as_bytes());
        Primitive::new("E", hasher.finalize().as_bytes()).map(Self)
    }

    pub fn to_text(&self) -> &str {
        self.0.to_text()
    }
}

/// A device of an identity: its record key and the device id that key gives it there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub record_key: RecordKey,
    pub id: DeviceId,
}

impl Device {
    pub fn new(aid: &Primitive, record_key: RecordKey) -> Result<Self, Refusal> {
        let id = DeviceId::new(aid, &record_key)?;
        Ok(Self { record_key, id })
    }
}
