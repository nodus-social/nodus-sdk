//! Chunked sequence with explicit pagination gaps (inspired by `matrix-sdk-common::linked_chunk`).
//!
//! A timeline holds newest-first items interspersed with [`Chunk::Gap`] markers whenever
//! a refresh returns a page that does not overlap the previously loaded window. Resolving
//! a gap fetches that boundary and stitches adjacent item chunks back together without
//! discarding scrolled history or duplicating ids.

use serde::{Deserialize, Serialize};

/// Identifier and pagination cursor for a missing window inside a timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GapToken {
    /// Monotonic gap identifier scoped to the owning timeline page.
    pub id: u64,
    /// Cursor (`max_id`) to request items older than the chunk before this gap.
    pub max_id: String,
    /// Last loaded item immediately before this gap, anchoring its position.
    ///
    /// `None` means the gap starts before any loaded item (or the page predates
    /// positional anchors and the position must be inferred when reconstructing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

/// One node in a [`LinkedChunk`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Chunk<T, G> {
    /// Contiguous sequence of loaded items (newest first).
    Items(Vec<T>),
    /// Missing region between two loaded chunks.
    Gap(G),
}

/// Ordered sequence of item chunks separated by explicit gap markers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedChunk<T, G> {
    chunks: Vec<Chunk<T, G>>,
}

impl<T, G> Default for LinkedChunk<T, G> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, G> LinkedChunk<T, G> {
    /// Creates an empty linked chunk.
    #[must_use]
    pub const fn new() -> Self {
        Self { chunks: Vec::new() }
    }

    /// Creates a linked chunk seeded with one contiguous item chunk.
    #[must_use]
    pub fn from_items(items: Vec<T>) -> Self {
        if items.is_empty() {
            Self::new()
        } else {
            Self {
                chunks: vec![Chunk::Items(items)],
            }
        }
    }

    /// Creates a linked chunk from explicit chunks, dropping empty item chunks and
    /// coalescing adjacent item chunks.
    #[must_use]
    pub(crate) fn from_chunks(chunks: Vec<Chunk<T, G>>) -> Self {
        let mut chunk = Self { chunks };
        chunk.normalize();
        chunk
    }

    /// Raw chunks in display order.
    #[must_use]
    pub fn chunks(&self) -> &[Chunk<T, G>] {
        &self.chunks
    }

    /// Iterates over every loaded item across all chunks in display order.
    pub fn items(&self) -> impl Iterator<Item = &T> {
        self.chunks.iter().flat_map(|chunk| match chunk {
            Chunk::Items(items) => items.as_slice(),
            Chunk::Gap(_) => &[],
        })
    }

    /// Iterates over every unresolved gap marker in display order.
    pub fn gaps(&self) -> impl Iterator<Item = &G> {
        self.chunks.iter().filter_map(|chunk| match chunk {
            Chunk::Items(_) => None,
            Chunk::Gap(gap) => Some(gap),
        })
    }

    /// Total number of loaded items across all chunks.
    #[must_use]
    pub fn len_items(&self) -> usize {
        self.chunks
            .iter()
            .map(|chunk| match chunk {
                Chunk::Items(items) => items.len(),
                Chunk::Gap(_) => 0,
            })
            .sum()
    }

    /// Whether no chunks (or only empty chunks) are present.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len_items() == 0 && self.gaps().next().is_none()
    }

    /// Whether `item` is currently present in any item chunk.
    #[must_use]
    pub fn contains(&self, item: &T) -> bool
    where
        T: PartialEq,
    {
        self.items().any(|held| held == item)
    }

    /// Removes every item satisfying `predicate`, dropping empty item chunks and coalescing neighbors.
    pub fn remove_where(&mut self, mut predicate: impl FnMut(&T) -> bool) -> usize {
        let mut removed = 0usize;
        for chunk in &mut self.chunks {
            if let Chunk::Items(items) = chunk {
                let before = items.len();
                items.retain(|item| !predicate(item));
                removed += before - items.len();
            }
        }
        self.normalize();
        removed
    }

    /// Inserts a single live item at the front, skipping duplicates.
    pub fn prepend_item(&mut self, item: T) -> bool
    where
        T: PartialEq,
    {
        if self.contains(&item) {
            return false;
        }
        match self.chunks.first_mut() {
            Some(Chunk::Items(items)) => items.insert(0, item),
            _ => self.chunks.insert(0, Chunk::Items(vec![item])),
        }
        true
    }

    /// Merges a fresh head page at the front of the sequence.
    ///
    /// - If `incoming` overlaps the existing items, the two chunks stitch seamlessly
    ///   with no gap inserted and duplicate items dropped (returning `false`).
    /// - If `incoming` is completely disjoint from existing items and `gap` is `Some`,
    ///   `Chunk::Gap(gap)` is inserted between the fresh head and the older loaded
    ///   history so scrolled items remain accessible (returning `true`).
    pub fn push_front_page(&mut self, incoming: Vec<T>, gap: Option<G>) -> bool
    where
        T: PartialEq,
    {
        if incoming.is_empty() {
            return false;
        }
        if self.len_items() == 0 {
            self.chunks.insert(0, Chunk::Items(incoming));
            return false;
        }

        let mut deduped = Vec::with_capacity(incoming.len());
        let mut overlapped = false;
        for item in incoming {
            if self.contains(&item) {
                overlapped = true;
            } else if !deduped.contains(&item) {
                deduped.push(item);
            }
        }

        if overlapped {
            if !deduped.is_empty() {
                match self.chunks.first_mut() {
                    Some(Chunk::Items(existing)) => {
                        let mut combined = deduped;
                        combined.append(existing);
                        *existing = combined;
                    }
                    _ => self.chunks.insert(0, Chunk::Items(deduped)),
                }
            }
            self.normalize();
            return false;
        }

        let mut inserted_gap = false;
        if let Some(gap_token) = gap {
            self.chunks.insert(0, Chunk::Gap(gap_token));
            inserted_gap = true;
        }
        if !deduped.is_empty() {
            self.chunks.insert(0, Chunk::Items(deduped));
        }
        self.normalize();
        inserted_gap
    }

    /// Appends an older page at the back of the sequence, deduplicating against held items.
    pub fn push_back_page(&mut self, incoming: Vec<T>)
    where
        T: PartialEq,
    {
        let mut deduped = Vec::with_capacity(incoming.len());
        for item in incoming {
            if !self.contains(&item) && !deduped.contains(&item) {
                deduped.push(item);
            }
        }
        if deduped.is_empty() {
            return;
        }
        match self.chunks.last_mut() {
            Some(Chunk::Items(existing)) => existing.extend(deduped),
            _ => self.chunks.push(Chunk::Items(deduped)),
        }
        self.normalize();
    }

    /// Resolves the first gap matching `predicate` with fetched items and an optional continuation gap.
    ///
    /// If `incoming` overlaps items already held after the gap, or if `continuation_gap` is
    /// `None`, the gap is closed and adjacent item chunks are merged.
    pub fn resolve_gap(
        &mut self,
        predicate: impl Fn(&G) -> bool,
        incoming: Vec<T>,
        continuation_gap: Option<G>,
    ) -> bool
    where
        T: PartialEq,
    {
        let Some(pos) = self.chunks.iter().position(|chunk| match chunk {
            Chunk::Gap(gap) => predicate(gap),
            Chunk::Items(_) => false,
        }) else {
            return false;
        };

        let mut deduped = Vec::with_capacity(incoming.len());
        let mut overlapped = false;
        for item in incoming {
            if self.contains(&item) {
                // Only an overlap with the history after this gap stitches it shut;
                // a duplicate of the chunk before the gap must not close a hole.
                let overlaps_later = self.chunks[pos + 1..].iter().any(|chunk| match chunk {
                    Chunk::Items(items) => items.iter().any(|held| held == &item),
                    Chunk::Gap(_) => false,
                });
                if overlaps_later {
                    overlapped = true;
                }
            } else if !deduped.contains(&item) {
                deduped.push(item);
            }
        }

        let mut replacement = Vec::new();
        if !deduped.is_empty() {
            replacement.push(Chunk::Items(deduped));
        }
        if !overlapped {
            if let Some(next_gap) = continuation_gap {
                replacement.push(Chunk::Gap(next_gap));
            }
        }

        self.chunks.splice(pos..=pos, replacement);
        self.normalize();
        true
    }

    /// Drops empty `Items` chunks and coalesces adjacent `Items` chunks.
    fn normalize(&mut self) {
        let mut merged: Vec<Chunk<T, G>> = Vec::with_capacity(self.chunks.len());
        for chunk in self.chunks.drain(..) {
            match chunk {
                Chunk::Items(items) if items.is_empty() => {}
                Chunk::Items(mut items) => {
                    if let Some(Chunk::Items(prev)) = merged.last_mut() {
                        prev.append(&mut items);
                    } else {
                        merged.push(Chunk::Items(items));
                    }
                }
                Chunk::Gap(gap) => merged.push(Chunk::Gap(gap)),
            }
        }
        self.chunks = merged;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlap_stitches_without_inserting_a_gap() {
        let mut lc = LinkedChunk::from_items(vec!["s3", "s2", "s1"]);
        let gapped = lc.push_front_page(
            vec!["s5", "s4", "s3"],
            Some(GapToken {
                id: 1,
                max_id: "s4".to_owned(),
                after: None,
            }),
        );
        assert!(!gapped);
        assert_eq!(lc.gaps().count(), 0);
        assert_eq!(
            lc.items().copied().collect::<Vec<_>>(),
            vec!["s5", "s4", "s3", "s2", "s1"]
        );
    }

    #[test]
    fn disjoint_head_inserts_gap_and_preserves_history() {
        let mut lc = LinkedChunk::from_items(vec!["s2", "s1"]);
        let gapped = lc.push_front_page(
            vec!["s10", "s9"],
            Some(GapToken {
                id: 7,
                max_id: "s9".to_owned(),
                after: None,
            }),
        );
        assert!(gapped);
        assert_eq!(lc.chunks().len(), 3);
        assert_eq!(lc.gaps().map(|g| g.id).collect::<Vec<_>>(), vec![7]);
        assert_eq!(
            lc.items().copied().collect::<Vec<_>>(),
            vec!["s10", "s9", "s2", "s1"]
        );
    }

    #[test]
    fn resolving_gap_partially_then_closing_merges_chunks() {
        let mut lc = LinkedChunk::from_items(vec!["s2", "s1"]);
        lc.push_front_page(
            vec!["s8", "s7"],
            Some(GapToken {
                id: 1,
                max_id: "s7".to_owned(),
                after: None,
            }),
        );

        assert!(lc.resolve_gap(
            |g| g.id == 1,
            vec!["s6", "s5"],
            Some(GapToken {
                id: 2,
                max_id: "s5".to_owned(),
                after: None,
            }),
        ));
        assert_eq!(lc.gaps().map(|g| g.id).collect::<Vec<_>>(), vec![2]);
        assert_eq!(
            lc.items().copied().collect::<Vec<_>>(),
            vec!["s8", "s7", "s6", "s5", "s2", "s1"]
        );

        assert!(lc.resolve_gap(
            |g| g.id == 2,
            vec!["s4", "s3", "s2"],
            Some(GapToken {
                id: 3,
                max_id: "s2".to_owned(),
                after: None,
            }),
        ));
        assert_eq!(lc.gaps().count(), 0);
        assert_eq!(lc.chunks().len(), 1);
        assert_eq!(
            lc.items().copied().collect::<Vec<_>>(),
            vec!["s8", "s7", "s6", "s5", "s4", "s3", "s2", "s1"]
        );
    }

    #[test]
    fn live_prepend_deduplicates_and_remove_coalesces() {
        let mut lc = LinkedChunk::<&str, GapToken>::from_items(vec!["s2", "s1"]);
        assert!(lc.prepend_item("s3"));
        assert!(!lc.prepend_item("s2"));
        assert_eq!(
            lc.items().copied().collect::<Vec<_>>(),
            vec!["s3", "s2", "s1"]
        );
        assert_eq!(lc.remove_where(|id| *id == "s2"), 1);
        assert_eq!(lc.items().copied().collect::<Vec<_>>(), vec!["s3", "s1"]);
    }
}
