//! Cursor + selection primitive.
//!
//! A [`Selection`] is a pair of [`Anchor`]s into a buffer: an `anchor`
//! (where the selection started) and a `head` (where the caret is). When
//! the two resolve to the same character position it's a caret with no
//! highlighted range.
//!
//! Storing anchors rather than raw offsets means the cursor survives
//! edits that land elsewhere in the buffer -- a debugger frame jump or an
//! async reformat that shifts text above the caret no longer leaves the
//! selection pointing at a stale offset, because the buffer re-maps every
//! anchor on each insert/remove.
//!
//! The anchors are owned by the [`crate::Buffer`];
//! [`crate::state::EditorState`] manages their lifecycle (allocating and
//! freeing them as the selection moves) and resolves them to character
//! offsets on demand. This type is just the pair -- it has no position
//! logic of its own, since resolving an anchor requires the buffer.

use crate::Anchor;

/// A single cursor + selection, stored as two buffer anchors. Resolution
/// (`is_caret`, range, line/col) lives on [`crate::state::EditorState`]
/// because it needs the owning buffer to turn anchors into offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    /// The fixed end -- where the selection was anchored.
    pub anchor: Anchor,
    /// The moving end -- where the caret currently is.
    pub head: Anchor,
}

impl Selection {
    /// Pair two anchors into a selection. Callers allocate the anchors
    /// from the buffer first; [`crate::state::EditorState`] is the normal
    /// owner and keeps them in sync.
    pub fn new(anchor: Anchor, head: Anchor) -> Self {
        Self { anchor, head }
    }
}
