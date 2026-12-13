//! Jump history for Jump Back / Jump Forward: positions left by Goto jumps, across files.

/// Most positions remembered.
pub const LIMIT: usize = 100;

pub struct Jumps<T> {
    back: Vec<T>,
    forward: Vec<T>,
}

impl<T> Default for Jumps<T> {
    fn default() -> Self {
        Self {
            back: vec![],
            forward: vec![],
        }
    }
}

impl<T: PartialEq> Jumps<T> {
    /// Remember `from`, the position a jump is leaving. Drops the forward history.
    pub fn push(&mut self, from: T) {
        self.forward.clear();
        if self.back.last() != Some(&from) {
            self.back.push(from);
        }
        if self.back.len() > LIMIT {
            self.back.remove(0);
        }
    }

    /// The position to go back to from `here`, which Forward then returns to.
    pub fn back(&mut self, here: T) -> Option<T> {
        step(&mut self.back, &mut self.forward, here)
    }

    /// The position to go forward to from `here`, undoing a `back`.
    pub fn forward(&mut self, here: T) -> Option<T> {
        step(&mut self.forward, &mut self.back, here)
    }
}

/// Pop the nearest entry of `from` that isn't `here`, leaving `here` on `to`.
fn step<T: PartialEq>(from: &mut Vec<T>, to: &mut Vec<T>, here: T) -> Option<T> {
    while let Some(t) = from.pop() {
        if t != here {
            to.push(here);
            return Some(t);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn back_then_forward_round_trips() {
        let mut j = Jumps::default();
        j.push(1);
        j.push(2);
        assert_eq!(j.back(3), Some(2));
        assert_eq!(j.back(2), Some(1));
        assert_eq!(j.back(1), None);
        assert_eq!(j.forward(1), Some(2));
        assert_eq!(j.forward(2), Some(3));
        assert_eq!(j.forward(3), None);
        assert_eq!(j.back(3), Some(2));
    }

    #[test]
    fn push_drops_forward_history() {
        let mut j = Jumps::default();
        j.push(1);
        assert_eq!(j.back(2), Some(1));
        j.push(1);
        assert_eq!(j.forward(5), None);
    }

    #[test]
    fn back_skips_the_current_position() {
        let mut j = Jumps::default();
        j.push(1);
        j.push(2);
        assert_eq!(j.back(2), Some(1));
        assert_eq!(j.forward(1), Some(2));
    }

    #[test]
    fn repeated_push_is_kept_once() {
        let mut j = Jumps::default();
        j.push(1);
        j.push(1);
        assert_eq!(j.back(2), Some(1));
        assert_eq!(j.back(1), None);
    }

    #[test]
    fn capped_at_limit_dropping_the_oldest() {
        let mut j = Jumps::default();
        for i in 0..LIMIT + 10 {
            j.push(i);
        }
        let mut seen = vec![];
        let mut here = usize::MAX;
        while let Some(p) = j.back(here) {
            seen.push(p);
            here = p;
        }
        assert_eq!(seen.len(), LIMIT);
        assert_eq!(seen.last(), Some(&10));
    }
}
