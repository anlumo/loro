//! Takes one step off the undo or redo stack, wherever it is, and leaves the
//! document as it is. See context/undo-history-boundaries.md, "A step can be
//! removed".
//!
//! The changes of the step stay in the document, so for the steps before it
//! they become what an edit with an excluded origin is: recorded in the row
//! between the steps before and the steps after, which rebases the older ones
//! over them. An undo step that is rejected as a whole goes the same way
//! (`rejected_step` in `UndoManager::perform`).

use std::collections::VecDeque;
use std::sync::Arc;

use loro_common::{ContainerID, CounterSpan, FxHashMap, HasIdSpan, IdSpan, LoroError, LoroResult};

use super::{DiffBatch, Stack, StackItem, UndoManager, UndoOrRedo};
use crate::{event::DocDiff, state::Recording, sync::Mutex};

impl DiffBatch {
    /// Record for every copy of a container what is recorded for the
    /// container. The changes were made before it was copied, so the copy has
    /// all of them (`Stack::copy_recorded_changes`).
    fn extend_to_copies(&mut self, container_remap: &FxHashMap<ContainerID, ContainerID>) {
        for source in self.order.clone() {
            let changes = self.cid_to_events[&source].clone();
            let mut id = &source;
            while let Some(copy) = container_remap.get(id) {
                if !self.cid_to_events.contains_key(copy) {
                    self.upsert(copy.clone(), changes.clone());
                }
                id = copy;
            }
        }
    }
}

impl Stack {
    /// The row and the place in it of the step with this span.
    fn position(&self, span: CounterSpan) -> Option<(usize, usize)> {
        self.stack.iter().enumerate().find_map(|(row, (items, _))| {
            let at = items.iter().position(|item| item.span == span)?;
            Some((row, at))
        })
    }

    fn has_older(&self, (row, at): (usize, usize)) -> bool {
        at > 0
            || self
                .stack
                .iter()
                .take(row)
                .any(|(items, _)| !items.is_empty())
    }

    /// `changes` are the step's own, for the steps before it.
    fn remove(&mut self, (row, at): (usize, usize), mut changes: DiffBatch) -> StackItem {
        debug_assert!(self.missed.is_empty());
        self.cached_bytes = None;
        let (items, recorded) = &mut self.stack[row];
        let later: VecDeque<_> = items.split_off(at + 1);
        let item = items.pop_back().expect("the step is there");
        self.size -= 1;
        if later.is_empty() {
            let mut recorded = recorded.lock();
            changes.compose(&recorded);
            *recorded = changes;
        } else {
            // What the row has recorded came after its last step.
            let recorded = std::mem::replace(recorded, Arc::new(Mutex::new(changes)));
            self.stack.insert(row + 1, (later, recorded));
        }
        self.relevant_cids
            .unindex_item(&item, &mut self.cached_bytes);
        item
    }
}

impl UndoManager {
    /// Remove the step with this span ([`Self::top_undo_span`], `on_push`) from
    /// the undo or the redo stack, wherever it is there. The document stays as
    /// it is, and the other steps can be undone and redone as if this one had
    /// been made with an excluded origin
    /// ([`Self::add_exclude_origin_prefix`]).
    ///
    /// It is for a step that must not be undone any more, because of what
    /// others have built on it, say. No `on_pop` is fired: the user did not
    /// undo it.
    ///
    /// Reads the step's changes from the history, unless it is the oldest.
    /// Returns `false` if there is no such step or the manager is paused. On an
    /// error (the history is trimmed) the stacks are as before.
    pub fn remove_step(&self, kind: UndoOrRedo, span: CounterSpan) -> LoroResult<bool> {
        if self.is_paused() {
            return Ok(false);
        }
        let _exclusive = self.doc.txn.lock_exclusive();
        if !self.doc.can_edit() {
            return Err(LoroError::EditWhenDetached);
        }
        self.record_new_checkpoint()?;
        // A row may only be split where all that it has recorded is known.
        self.catch_up()?;
        let Some(older) =
            self.with_stack(kind, |stack| Some(stack.has_older(stack.position(span)?)))
        else {
            return Ok(false);
        };
        let mut changes = DiffBatch::default();
        if older {
            let id_span = IdSpan {
                peer: self.peer(),
                counter: span,
            };
            let spans = self.doc.oplog.lock().split_span_based_on_deps(id_span);
            for (span, deps) in spans {
                let events =
                    self.doc
                        .diff_events(&deps, &span.id_last().into(), Recording::History)?;
                changes.record_changes(events.iter().flat_map(DocDiff::changes_for_undo));
            }
            changes.extend_to_copies(&self.tables.lock().container_remap);
        }
        let lock = self.lock_inner();
        let mut inner = lock.borrow_mut();
        let Some(at) = inner.stack(kind).position(span) else {
            return Ok(false);
        };
        let item = inner.stack_mut(kind).remove(at, changes);
        inner.record_removed_span(item.span);
        inner.shrink_to_fit();
        Ok(true)
    }
}
