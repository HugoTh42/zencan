//! A prioritized queue for handling CAN messages
use core::{cell::RefCell, mem::MaybeUninit};

use critical_section::Mutex;

/// A slot of the queue: the priority of its item, with bit 31 set when the slot is occupied
#[derive(Clone, Copy, Debug)]
struct Prio<T: Copy>(u32, MaybeUninit<T>);

impl<T: Copy> Prio<T> {
    const OCCUPIED: u32 = 1 << 31;

    // All zeros, so that an empty queue in a static goes to .bss and takes no flash
    const EMPTY: Prio<T> = Prio(0, MaybeUninit::uninit());

    pub fn new(prio: u32, value: T) -> Self {
        Self(prio | Self::OCCUPIED, MaybeUninit::new(value))
    }

    pub fn is_empty(&self) -> bool {
        self.0 & Self::OCCUPIED == 0
    }

    pub fn prio(&self) -> Option<u32> {
        if self.is_empty() {
            None
        } else {
            Some(self.0 & !Self::OCCUPIED)
        }
    }

    pub fn value(&self) -> Option<T> {
        if self.is_empty() {
            None
        } else {
            Some(unsafe { self.1.assume_init() })
        }
    }

    pub fn take(&mut self) -> Option<T> {
        let value = self.value();
        *self = Prio::EMPTY;
        value
    }
}

/// A simple prioritized queue
///
/// Items of equal priority are read in the order they were written.
#[derive(Debug)]
pub struct PriorityQueue<const N: usize, T: Copy> {
    /// The items, in arrival order, followed by the free slots
    buffer: Mutex<RefCell<[Prio<T>; N]>>,
}

impl<const N: usize, T: Copy + Send> Default for PriorityQueue<N, T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize, T> PriorityQueue<N, T>
where
    T: Copy + Send,
{
    /// Create a new PriorityQueue
    pub const fn new() -> Self {
        Self {
            buffer: Mutex::new(RefCell::new([Prio::EMPTY; N])),
        }
    }

    /// Write an item to the queue
    ///
    /// # Arguments
    /// - `prio`: The priority of the item. Lower priority values will be read first. Bit 31 is
    ///   reserved and must always be zero, so the maximum priority value is (2**31-1)
    /// - `item`: The item to queue
    pub fn push(&self, prio: u32, item: T) -> Result<(), T> {
        critical_section::with(|cs| {
            let mut buffer = self.buffer.borrow_ref_mut(cs);
            for loc in buffer.iter_mut() {
                if loc.is_empty() {
                    *loc = Prio::new(prio, item);
                    return Ok(());
                }
            }

            Err(item)
        })
    }

    /// Returns true if there is no room for another item
    pub fn is_full(&self) -> bool {
        critical_section::with(|cs| {
            // The free slots are the last ones
            self.buffer
                .borrow_ref(cs)
                .last()
                .is_none_or(|slot| !slot.is_empty())
        })
    }

    /// Remove the queue item with the lowest priority value
    ///
    /// Returns: The item with the lowest priority value in the queue, or None if the queue is empty.
    /// Among items of equal priority, this is the one which was written first.
    pub fn pop(&self) -> Option<T> {
        critical_section::with(|cs| {
            let mut min_prio = u32::MAX;
            let mut selected_index = None;
            let mut buffer = self.buffer.borrow_ref_mut(cs);
            // Traverse the list and find the lowest priority
            for (i, loc) in buffer.iter().enumerate() {
                if let Some(prio) = loc.prio() {
                    if prio < min_prio {
                        min_prio = prio;
                        selected_index = Some(i);
                    }
                }
            }

            selected_index.map(|i| {
                let value = buffer[i].take();
                // Close the gap, so that the items stay in arrival order
                for j in i + 1..N {
                    buffer.swap(j - 1, j);
                }
                value
            })?
        })
    }
}

#[cfg(test)]
mod test {
    use super::*;
    #[test]
    fn test_priority_queue() {
        let queue: PriorityQueue<4, u8> = PriorityQueue::new();

        queue.push(87, 2).unwrap();
        queue.push(100, 3).unwrap();
        queue.push(1, 0).unwrap();
        queue.push(10, 1).unwrap();

        // Now the queue is full
        assert_eq!(Err(12), queue.push(100, 12));

        assert_eq!(Some(0), queue.pop());
        assert_eq!(Some(1), queue.pop());
        assert_eq!(Some(2), queue.pop());
        assert_eq!(Some(3), queue.pop());
        assert_eq!(None, queue.pop());
    }

    /// Items of equal priority are read in arrival order, also when slots were freed in between
    #[test]
    fn test_equal_priorities_stay_in_order() {
        let queue: PriorityQueue<4, u8> = PriorityQueue::new();

        // An item of a higher priority leaves a gap before the others
        queue.push(5, 0).unwrap();
        queue.push(10, 1).unwrap();
        queue.push(10, 2).unwrap();
        assert_eq!(Some(0), queue.pop());
        queue.push(10, 3).unwrap();
        queue.push(10, 4).unwrap();
        assert_eq!(Some(1), queue.pop());
        queue.push(10, 5).unwrap();
        for expected in 2..=5 {
            assert_eq!(Some(expected), queue.pop());
        }
        assert_eq!(None, queue.pop());
    }

    /// The whole range of priorities is usable, including 0
    #[test]
    fn test_extreme_priorities() {
        let queue: PriorityQueue<2, u8> = PriorityQueue::new();
        queue.push(0x7FFF_FFFF, 1).unwrap();
        queue.push(0, 0).unwrap();
        assert_eq!(Some(0), queue.pop());
        assert_eq!(Some(1), queue.pop());
        assert_eq!(None, queue.pop());
    }

    #[test]
    fn test_is_full() {
        let queue: PriorityQueue<2, u8> = PriorityQueue::new();
        assert!(!queue.is_full());
        queue.push(1, 0).unwrap();
        assert!(!queue.is_full());
        queue.push(2, 1).unwrap();
        assert!(queue.is_full());
        // Whichever item leaves, there is room again
        queue.pop();
        assert!(!queue.is_full());
        assert!(PriorityQueue::<0, u8>::new().is_full());
    }
}
