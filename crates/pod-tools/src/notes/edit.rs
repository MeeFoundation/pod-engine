//! An editor's changes, gathered into the batch being typed. Spec `notes`, "An editor's changes
//! become steps".

use std::collections::HashMap;

use super::fold::Text;
use super::format::{encode_batch, Batch, BatchId, CharId, NoteRef, Span, Step, Style};

/// A batch goes out without waiting for the pause from this many steps on.
pub const DUE_STEPS: usize = 1_000;
/// A batch goes out without waiting for the pause from this many bytes on.
pub const DUE_BYTES: usize = 256 * 1_024;

/// What the editor did, in the characters of the text it did it to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// The characters a replaced range held, the character before it, and the text put in, run
    /// by run.
    Replace {
        deleted: Vec<CharId>,
        after: NoteRef,
        runs: Vec<(String, Style)>,
    },
    /// The characters whose style the editor changed, with the style each has now.
    Restyle(Vec<(CharId, Style)>),
}

impl Change {
    /// The change that turns `shown` into `text`: one replace of what lies between their common
    /// start and their common end, the text put in styled as the character before it. `None`
    /// where the two read the same.
    pub fn between(shown: &Text, text: &str) -> Option<Self> {
        let old: Vec<char> = shown.chars.iter().map(|c| c.scalar).collect();
        let new: Vec<char> = text.chars().collect();
        if old == new {
            return None;
        }
        let start = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
        let end = old
            .iter()
            .rev()
            .zip(new.iter().rev())
            .take(old.len().min(new.len()) - start)
            .take_while(|(a, b)| a == b)
            .count();
        let before = start.checked_sub(1).and_then(|i| shown.chars.get(i));
        let deleted = shown
            .chars
            .get(start..old.len() - end)
            .unwrap_or_default()
            .iter()
            .map(|c| c.id)
            .collect();
        let put: String = new
            .get(start..new.len() - end)
            .unwrap_or_default()
            .iter()
            .collect();
        Some(Self::Replace {
            deleted,
            after: before.map_or(NoteRef::Start, |c| NoteRef::Char(c.id)),
            runs: vec![(put, before.map_or(Style::PLAIN, |c| c.style))],
        })
    }
}

/// The batch being typed in one note, and the Lamport clock its steps take.
#[derive(Debug, Clone, Default)]
pub struct Typing {
    batch: Option<Batch>,
    next_index: u32,
    clock: u64,
}

impl Typing {
    /// The batch being typed, if a change started one.
    pub fn batch(&self) -> Option<&Batch> {
        self.batch.as_ref()
    }

    /// Adds `change`, made to `shown`, to the batch being typed: started with `id` where none is.
    pub fn change(&mut self, shown: &Text, change: &Change, id: impl FnOnce() -> BatchId) {
        self.clock = self.clock.max(shown.max_lamport);
        let started = self.batch.is_none();
        let mut batch = self.batch.take().unwrap_or_else(|| Batch {
            id: id(),
            at: 0,
            steps: Vec::new(),
        });
        if started {
            self.next_index = 0;
        }
        match change {
            Change::Replace {
                deleted,
                after,
                runs,
            } => self.replace(&mut batch, deleted, *after, runs),
            Change::Restyle(changed) => self.restyle(&mut batch, shown, changed),
        }
        if !batch.steps.is_empty() {
            self.batch = Some(batch);
        }
    }

    /// Whether the batch goes out now rather than at the pause.
    pub fn is_due(&self) -> bool {
        self.batch.as_ref().is_some_and(|batch| {
            batch.steps.len() >= DUE_STEPS
                || encode_batch(batch).is_none_or(|bytes| bytes.len() >= DUE_BYTES)
        })
    }

    /// The batch being typed, stamped `at`, ending it.
    pub fn take(&mut self, at: u64) -> Option<Batch> {
        let mut batch = self.batch.take()?;
        batch.at = at;
        Some(batch)
    }

    fn replace(
        &mut self,
        batch: &mut Batch,
        deleted: &[CharId],
        after: NoteRef,
        runs: &[(String, Style)],
    ) {
        if !deleted.is_empty() {
            batch.steps.push(Step::Delete(spans(deleted)));
        }
        let mut parent = after;
        for (text, style) in runs.iter().filter(|(text, _)| !text.is_empty()) {
            let count = u32::try_from(text.chars().count()).unwrap_or(u32::MAX);
            let last_typed = self.next_index.checked_sub(1).map(|index| CharId {
                batch: batch.id,
                index,
            });
            // A key typed right after the previous one, with nothing newer seen since, extends
            // its step: one step per word rather than per key.
            match batch.steps.last_mut() {
                Some(Step::Insert {
                    lamport,
                    style: held,
                    text: typed,
                    ..
                }) if *lamport == self.clock
                    && held == style
                    && last_typed.is_some_and(|id| parent == NoteRef::Char(id)) =>
                {
                    typed.push_str(text);
                }
                _ => {
                    self.clock = self.clock.saturating_add(1);
                    batch.steps.push(Step::Insert {
                        lamport: self.clock,
                        parent,
                        style: *style,
                        text: text.clone(),
                    });
                }
            }
            self.next_index = self.next_index.wrapping_add(count);
            parent = NoteRef::Char(CharId {
                batch: batch.id,
                index: self.next_index.wrapping_sub(1),
            });
        }
    }

    /// One step per attribute and value that changed: an attribute left alone is not written,
    /// so it cannot overwrite a concurrent change to it.
    fn restyle(&mut self, batch: &mut Batch, shown: &Text, changed: &[(CharId, Style)]) {
        let shown: HashMap<CharId, Style> = shown.chars.iter().map(|c| (c.id, c.style)).collect();
        for attribute in Style::ATTRIBUTES {
            for on in [true, false] {
                let ids: Vec<CharId> = changed
                    .iter()
                    .filter(|(id, style)| {
                        style.contains(attribute) == on
                            && shown
                                .get(id)
                                .is_none_or(|style| style.contains(attribute) != on)
                    })
                    .map(|(id, _)| *id)
                    .collect();
                if ids.is_empty() {
                    continue;
                }
                self.clock = self.clock.saturating_add(1);
                batch.steps.push(Step::Restyle {
                    lamport: self.clock,
                    attribute,
                    on,
                    spans: spans(&ids),
                });
            }
        }
    }
}

/// Characters as spans: runs of consecutive indexes within one batch.
pub fn spans(ids: &[CharId]) -> Vec<Span> {
    let mut sorted = ids.to_vec();
    sorted.sort();
    let mut out: Vec<Span> = Vec::new();
    for id in sorted {
        match out.last_mut() {
            Some(last) if last.batch == id.batch && last.to == id.index => {
                last.to = last.to.saturating_add(1);
            }
            _ => out.push(Span {
                batch: id.batch,
                from: id.index,
                to: id.index.saturating_add(1),
            }),
        }
    }
    out
}
