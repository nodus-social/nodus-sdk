//! Granular vector diffs inspired by `matrix-rust-sdk` (`ObservableVector` / `VectorDiff`).
//!
//! Instead of forcing a UI to clone and diff an entire list on every update, callers
//! subscribe to a timeline or page key and receive minimal structural patches.

/// One minimal change to an ordered list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VectorDiff<T> {
    /// Replace the entire list with `values`.
    Reset(Vec<T>),
    /// Append items to the end.
    Append(Vec<T>),
    /// Insert one item at the front.
    PushFront(T),
    /// Replace the item at `index`.
    Set {
        /// Position to update.
        index: usize,
        /// Replacement element.
        value: T,
    },
    /// Remove the item at `index`.
    Remove {
        /// Position to remove.
        index: usize,
    },
    /// Remove all items.
    Clear,
}

impl<T> VectorDiff<T> {
    /// Applies this diff to `target` in place.
    pub fn apply(self, target: &mut Vec<T>) {
        match self {
            Self::Reset(values) => *target = values,
            Self::Append(mut values) => target.append(&mut values),
            Self::PushFront(value) => target.insert(0, value),
            Self::Set { index, value } => {
                if let Some(slot) = target.get_mut(index) {
                    *slot = value;
                }
            }
            Self::Remove { index } => {
                if index < target.len() {
                    target.remove(index);
                }
            }
            Self::Clear => target.clear(),
        }
    }
}

/// Computes a compact list of [`VectorDiff`] operations turning `old` into `new`.
#[must_use]
pub fn diff_slices<T: Clone + PartialEq>(old: &[T], new: &[T]) -> Vec<VectorDiff<T>> {
    if old == new {
        return Vec::new();
    }
    if new.is_empty() {
        return vec![VectorDiff::Clear];
    }
    if new.len() > old.len() && new.starts_with(old) {
        return vec![VectorDiff::Append(new[old.len()..].to_vec())];
    }
    if new.len() == old.len() + 1 && new[1..] == *old {
        return vec![VectorDiff::PushFront(new[0].clone())];
    }
    if old.len() == new.len() + 1 {
        if let Some(index) = old
            .iter()
            .zip(new.iter())
            .position(|(a, b)| a != b)
            .or(Some(new.len()))
        {
            if old[..index] == new[..index] && old[index + 1..] == new[index..] {
                return vec![VectorDiff::Remove { index }];
            }
        }
    }
    if old.len() == new.len() {
        let changed: Vec<usize> = old
            .iter()
            .zip(new.iter())
            .enumerate()
            .filter_map(|(i, (a, b))| (a != b).then_some(i))
            .collect();
        if changed.len() <= 4 {
            return changed
                .into_iter()
                .map(|index| VectorDiff::Set {
                    index,
                    value: new[index].clone(),
                })
                .collect();
        }
    }
    vec![VectorDiff::Reset(new.to_vec())]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(old: &[i32], new: &[i32]) -> Vec<VectorDiff<i32>> {
        let diffs = diff_slices(old, new);
        let mut out = old.to_vec();
        for diff in diffs.clone() {
            diff.apply(&mut out);
        }
        assert_eq!(out, new);
        diffs
    }

    #[test]
    fn diff_handles_append_prepend_remove_set_clear_and_reset() {
        assert_eq!(round_trip(&[1, 2], &[1, 2]), Vec::<VectorDiff<i32>>::new());
        assert_eq!(round_trip(&[1, 2], &[]), vec![VectorDiff::Clear]);
        assert_eq!(
            round_trip(&[1, 2], &[1, 2, 3, 4]),
            vec![VectorDiff::Append(vec![3, 4])]
        );
        assert_eq!(
            round_trip(&[2, 3], &[1, 2, 3]),
            vec![VectorDiff::PushFront(1)]
        );
        assert_eq!(
            round_trip(&[1, 2, 3], &[1, 3]),
            vec![VectorDiff::Remove { index: 1 }]
        );
        assert_eq!(
            round_trip(&[1, 2, 3], &[1, 9, 3]),
            vec![VectorDiff::Set { index: 1, value: 9 }]
        );
        assert_eq!(
            round_trip(&[1, 2, 3, 4, 5, 6], &[6, 5, 4, 3, 2, 1]),
            vec![VectorDiff::Reset(vec![6, 5, 4, 3, 2, 1])]
        );
    }
}
