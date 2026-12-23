//! A list whose copies share what they have in common.
//!
//! It lies in blocks. A copy of the list shares all of them, and a change to
//! one of the two copies the block it is in and no other. So whoever reads
//! a long list can keep the one there was, while it is changed for the next.

use alloc::sync::Arc;
use alloc::vec::Vec;

/// How many things are in one block. A change to a shared list copies this
/// many of them, and a copy of a list counts the blocks up.
const SIZE: usize = 256;

/// A list of any length. Every block but the last is full.
#[derive(Debug, Clone)]
pub struct Blocks<T>(Vec<Arc<Vec<T>>>);

impl<T> Default for Blocks<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T> Blocks<T> {
    /// How many things are in the list.
    pub fn len(&self) -> usize {
        let full = self.0.len().saturating_sub(1) * SIZE;
        full + self.0.last().map_or(0, |last| last.len())
    }

    /// Whether nothing is in it.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// What is at this place, counted from zero.
    pub fn get(&self, at: usize) -> Option<&T> {
        self.0.get(at / SIZE)?.get(at % SIZE)
    }

    /// The last thing in the list, up to which all are `so`. Those that are
    /// come before those that are not.
    pub fn last_that_is(&self, so: impl Fn(&T) -> bool) -> Option<&T> {
        let blocks = self
            .0
            .partition_point(|block| block.first().is_some_and(&so));
        let block = self.0.get(blocks.checked_sub(1)?)?;
        block.get(block.partition_point(so).checked_sub(1)?)
    }
}

impl<T: Clone> Blocks<T> {
    /// What is at this place, to be changed.
    pub fn get_mut(&mut self, at: usize) -> Option<&mut T> {
        Arc::make_mut(self.0.get_mut(at / SIZE)?).get_mut(at % SIZE)
    }

    /// Puts one more thing at the end.
    pub fn push(&mut self, one: T) {
        match self.0.last_mut() {
            Some(last) if last.len() < SIZE => Arc::make_mut(last).push(one),
            _ => {
                let mut block = Vec::with_capacity(SIZE);
                block.push(one);
                self.0.push(Arc::new(block));
            }
        }
    }
}

impl<T: Clone> Extend<T> for Blocks<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, all: I) {
        for one in all {
            self.push(one);
        }
    }
}

impl<T: Clone> FromIterator<T> for Blocks<T> {
    fn from_iter<I: IntoIterator<Item = T>>(all: I) -> Self {
        let mut list = Self::default();
        list.extend(all);
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_a_list() {
        for len in [0, 1, SIZE - 1, SIZE, SIZE + 1, 3 * SIZE + 7] {
            let list: Blocks<usize> = (0..len).collect();
            assert_eq!((list.len(), list.is_empty()), (len, len == 0));
            assert!((0..len).all(|at| list.get(at) == Some(&at)));
            assert_eq!(list.get(len), None);
            for most in 0..=len + 1 {
                let found = list.last_that_is(|&at| at < most);
                assert_eq!(found.copied(), most.min(len).checked_sub(1));
            }
        }
    }

    #[test]
    fn a_change_is_in_one_copy_and_leaves_the_rest_shared() {
        let old: Blocks<usize> = (0..3 * SIZE).collect();
        let mut new = old.clone();
        *new.get_mut(SIZE + 1).expect("it is there") = 0;
        new.push(5);
        assert_eq!(
            (old.get(SIZE + 1), old.len()),
            (Some(&(SIZE + 1)), 3 * SIZE)
        );
        assert_eq!((new.get(SIZE + 1), new.get(3 * SIZE)), (Some(&0), Some(&5)));
        assert_eq!(new.get_mut(4 * SIZE), None);
        let shared = old.0.iter().zip(&new.0).map(|(a, b)| Arc::ptr_eq(a, b));
        assert_eq!(shared.collect::<Vec<_>>(), [true, false, true]);
    }
}
