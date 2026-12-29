//! An establishment: an establishment event's message followed by its role statement, the unit
//! a KEL of an identity is a stream of. Spec: `pdn-keri/role-statement`.

use alloc::format;
use alloc::string::String;

use kerita::event::Limits;
use kerita::message::Message;
use kerita::primitive::Refusal;

use crate::roles::RoleStatement;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Establishment {
    message: Message,
    roles: RoleStatement,
}

impl Establishment {
    pub fn new(message: Message, roles: RoleStatement) -> Self {
        Self { message, roles }
    }

    /// The establishment `bytes` start with, and how many bytes it takes; its role statement is
    /// refused, before it is read, over the size a statement of its event's next keys reaches.
    pub fn read(bytes: &[u8], limits: &Limits) -> Result<(Self, usize), Refusal> {
        let (message, used) = Message::read(bytes, limits)?;
        // Every entry a device's: the domain tag and the SAID, then a role and a key an entry.
        let largest = message
            .event()
            .next_digests()
            .len()
            .saturating_mul(653)
            .saturating_add(14);
        let (roles, more) = RoleStatement::read(bytes.get(used..).unwrap_or_default(), largest)?;
        Ok((Self { message, roles }, used.saturating_add(more)))
    }

    pub fn to_text(&self) -> Result<String, Refusal> {
        Ok(format!("{}{}", self.message.to_text()?, self.roles.text()))
    }

    pub fn message(&self) -> &Message {
        &self.message
    }

    pub fn roles(&self) -> &RoleStatement {
        &self.roles
    }

    /// The bytes the size limit counts: the event's text and the role statement's, without
    /// signatures and receipts.
    pub fn size(&self) -> usize {
        self.message
            .event()
            .text()
            .len()
            .saturating_add(self.roles.text().len())
    }
}
