//! Bounded top-N selection over a stream of items.
//!
//! Retains the `n` largest items seen, in `O(log n)` per offer and `O(n)`
//! memory, no matter how many items are offered.
//!
//! This is the piece both earlier implementations of this utility got wrong,
//! in opposite directions:
//!
//! - The Python version re-sorts the entire retained list on every single
//!   file, then pops the tail. Correct, but it pays a sort per file; on a
//!   filesystem with 11.5M files that is 11.5M sorts to produce 20 rows.
//!
//! - The Go version guards the sort behind a comparison, which is the right
//!   instinct, but it fills the first `n` slots unsorted and then compares
//!   each new item against the *last slot* rather than against the true
//!   minimum. If the largest of the first `n` items happens to land in that
//!   slot, nothing can ever displace it and the result set freezes. It
//!   silently drops files that belong in the answer.
//!
//! A binary min-heap gives both properties at once: the root is always the
//! true minimum, so the comparison is correct, and it only costs `O(log n)`
//! when an item actually qualifies.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// Retains the largest `capacity` items offered to it.
#[derive(Debug)]
pub struct TopN<T: Ord> {
    capacity: usize,
    heap: BinaryHeap<Reverse<T>>,
}

impl<T: Ord> TopN<T> {
    /// Create a collector that retains at most `capacity` items.
    ///
    /// The heap is left unallocated until the first push. One of these is
    /// created per directory during a walk, and most directories hold fewer
    /// items than the capacity, so pre-reserving would allocate a full-size
    /// buffer over a million times for no benefit.
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            heap: BinaryHeap::new(),
        }
    }

    /// Whether an item would be retained, judged against the current minimum
    /// without constructing the item.
    ///
    /// This exists so a caller can skip expensive construction — building a
    /// `PathBuf`, say — for the overwhelming majority of items that cannot
    /// qualify. `f` receives the smallest currently retained item and should
    /// answer whether the candidate beats it.
    pub fn admits<F>(&self, beats_minimum: F) -> bool
    where
        F: FnOnce(&T) -> bool,
    {
        if self.capacity == 0 {
            return false;
        }
        if self.heap.len() < self.capacity {
            return true;
        }
        match self.heap.peek() {
            Some(Reverse(smallest)) => beats_minimum(smallest),
            None => true,
        }
    }

    /// Offer an item. It is retained only if it is larger than the smallest
    /// item currently retained, or if there is still room.
    pub fn push(&mut self, item: T) {
        if self.capacity == 0 {
            return;
        }
        if self.heap.len() < self.capacity {
            self.heap.push(Reverse(item));
            return;
        }
        // The heap is at capacity and capacity > 0, so the root exists and is
        // the smallest retained item. This is the comparison the Go version
        // gets wrong by using the last array slot instead.
        let displaces = match self.heap.peek() {
            Some(Reverse(smallest)) => item > *smallest,
            None => true,
        };
        if displaces {
            self.heap.pop();
            self.heap.push(Reverse(item));
        }
    }

    /// Fold another collector into this one. Used to merge per-thread partial
    /// results without any shared mutable state during the walk.
    pub fn merge(&mut self, other: Self) {
        for Reverse(item) in other.heap {
            self.push(item);
        }
    }

    pub fn len(&self) -> usize {
        self.heap.len()
    }

    pub fn is_empty(&self) -> bool {
        self.heap.is_empty()
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Consume the collector, returning the retained items largest-first.
    pub fn into_sorted_desc(self) -> Vec<T> {
        let mut items: Vec<T> = self.heap.into_iter().map(|Reverse(item)| item).collect();
        items.sort_unstable_by(|a, b| b.cmp(a));
        items
    }
}

#[cfg(test)]
mod tests {
    use super::TopN;

    #[test]
    fn retains_the_largest() {
        let mut top = TopN::new(3);
        for n in [5, 1, 9, 3, 7, 2, 8] {
            top.push(n);
        }
        assert_eq!(top.into_sorted_desc(), vec![9, 8, 7]);
    }

    #[test]
    fn handles_fewer_items_than_capacity() {
        let mut top = TopN::new(10);
        for n in [4, 2, 6] {
            top.push(n);
        }
        assert_eq!(top.into_sorted_desc(), vec![6, 4, 2]);
    }

    #[test]
    fn zero_capacity_retains_nothing() {
        let mut top = TopN::new(0);
        for n in 0..100 {
            top.push(n);
        }
        assert!(top.is_empty());
        assert!(top.into_sorted_desc().is_empty());
    }

    #[test]
    fn merge_is_equivalent_to_a_single_stream() {
        let all: Vec<i32> = (0..50).map(|n| (n * 37) % 101).collect();

        let mut single = TopN::new(5);
        for n in &all {
            single.push(*n);
        }

        let (left_items, right_items) = all.split_at(23);
        let mut left = TopN::new(5);
        for n in left_items {
            left.push(*n);
        }
        let mut right = TopN::new(5);
        for n in right_items {
            right.push(*n);
        }
        left.merge(right);

        assert_eq!(left.into_sorted_desc(), single.into_sorted_desc());
    }
}
