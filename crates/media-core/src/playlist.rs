use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Order {
    Forward,
    Reverse,
    Shuffle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EndBehavior {
    Stop,
    Advance,
    RepeatCurrent,
    RepeatList,
    Related,
}

#[derive(Clone)]
pub struct Playlist<T> {
    entries: Vec<T>,
    current_index: usize,
    order: Order,
    shuffled: Vec<usize>,
    cursor: usize,
}

impl<T> Playlist<T> {
    pub fn single(entry: T, order: Order) -> Self {
        Self::from_valid_index(vec![entry], 0, order)
    }

    pub fn new(entries: Vec<T>, start_index: usize, order: Order) -> Option<Self> {
        if start_index >= entries.len() {
            return None;
        }
        Some(Self::from_valid_index(entries, start_index, order))
    }

    fn from_valid_index(entries: Vec<T>, start_index: usize, order: Order) -> Self {
        let mut list = Self {
            entries,
            current_index: start_index,
            order: Order::Forward,
            cursor: 0,
            shuffled: Vec::new(),
        };
        list.set_order(order);
        list
    }

    pub fn entries(&self) -> &[T] {
        &self.entries
    }

    pub fn current(&self) -> &T {
        &self.entries[self.current_index]
    }

    pub fn current_index(&self) -> usize {
        self.current_index
    }

    pub fn order(&self) -> Order {
        self.order
    }

    pub fn set_order(&mut self, order: Order) {
        if self.order == order {
            return;
        }
        self.order = order;
        self.cursor = 0;
        self.shuffled.clear();
        if order == Order::Shuffle {
            self.shuffled.extend(0..self.entries.len());
            self.shuffled.swap(0, self.current_index);
            fastrand::shuffle(&mut self.shuffled[1..]);
        }
    }

    pub fn append(&mut self, entry: T) {
        match self.order {
            Order::Forward => self.entries.push(entry),
            Order::Shuffle => {
                self.shuffled.push(self.entries.len());
                self.entries.push(entry);
            }
            Order::Reverse => {
                self.entries.insert(0, entry);
                self.current_index += 1;
            }
        }
    }

    pub fn select(&mut self, index: usize) -> Option<&T> {
        let entry = self.entries.get(index)?;
        if self.order == Order::Shuffle && index != self.current_index {
            self.cursor = self.shuffled.iter().position(|&i| i == index)?;
        }
        self.current_index = index;
        Some(entry)
    }

    pub fn next_index(&self) -> Option<usize> {
        self.step_index(self.order)
    }

    pub fn previous_index(&self) -> Option<usize> {
        let previous_direction = match self.order {
            Order::Forward => Order::Reverse,
            Order::Reverse => Order::Forward,
            Order::Shuffle => return self.shuffled.get(self.cursor.checked_sub(1)?).copied(),
        };
        self.step_index(previous_direction)
    }

    pub fn next_item(&mut self) -> Option<&T> {
        self.select(self.next_index()?)
    }

    pub fn previous_item(&mut self) -> Option<&T> {
        self.select(self.previous_index()?)
    }

    pub fn finished_index(&self, behavior: EndBehavior) -> Option<usize> {
        match behavior {
            EndBehavior::Stop => None,
            EndBehavior::Advance | EndBehavior::Related => self.next_index(),
            EndBehavior::RepeatCurrent => Some(self.current_index),
            EndBehavior::RepeatList => Some(self.next_index().unwrap_or(match self.order {
                Order::Forward => 0,
                Order::Reverse => self.entries.len() - 1,
                Order::Shuffle => self.shuffled[0],
            })),
        }
    }

    pub fn on_finished(&mut self, behavior: EndBehavior) -> Option<&T> {
        self.select(self.finished_index(behavior)?)
    }

    fn step_index(&self, direction: Order) -> Option<usize> {
        match direction {
            Order::Forward => {
                let next_index = self.current_index + 1;
                (next_index < self.entries.len()).then_some(next_index)
            }
            Order::Reverse => self.current_index.checked_sub(1),
            Order::Shuffle => self.shuffled.get(self.cursor + 1).copied(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{EndBehavior, Order, Playlist};

    #[test]
    fn shuffled_history_survives_selection_and_wraps() {
        let mut list = Playlist::new((0..10).collect(), 4, Order::Shuffle).unwrap();
        let mut seen = vec![4];
        while let Some(&item) = list.next_item() {
            seen.push(item);
        }
        for &item in seen.iter().rev().skip(1) {
            assert_eq!(list.previous_item(), Some(&item));
        }
        list.select(*seen.last().unwrap());
        assert_eq!(list.on_finished(EndBehavior::RepeatList), Some(&4));
        seen.sort();
        assert_eq!(seen, (0..10).collect::<Vec<_>>());
    }

    #[test]
    fn appending_keeps_the_current_duplicate_and_plays_after_existing_items() {
        for order in [Order::Forward, Order::Reverse] {
            let mut queue = Playlist::new(vec!["video", "video", "video"], 1, order).unwrap();

            queue.append("recommendation");

            assert_eq!(queue.order(), order);
            assert_eq!(queue.current(), &"video");
            assert_eq!(queue.previous_item(), Some(&"video"));
            assert_eq!(queue.on_finished(EndBehavior::Advance), Some(&"video"));
            assert_eq!(queue.on_finished(EndBehavior::Advance), Some(&"video"));
            assert_eq!(queue.on_finished(EndBehavior::Advance), Some(&"recommendation"));
            assert_eq!(queue.on_finished(EndBehavior::Advance), None);
        }
    }
}
