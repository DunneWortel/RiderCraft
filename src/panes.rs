//! How the editors share their place: a tree of splits with a pane at every end.

/// A pane, or two parts beside each other.
#[derive(Clone, Debug, PartialEq)]
pub enum Panes {
    One(usize),
    /// A split has the number of the pane that it was made for.
    Two { id: usize, down: bool, parts: Box<[Panes; 2]> },
}

impl Default for Panes {
    fn default() -> Self {
        Panes::One(0)
    }
}

impl Panes {
    /// All panes, from left to right and from top to bottom.
    pub fn all(&self) -> Vec<usize> {
        match self {
            Panes::One(pane) => vec![*pane],
            Panes::Two { parts, .. } => parts.iter().flat_map(Panes::all).collect(),
        }
    }

    /// The numbers of all splits.
    pub fn splits(&self) -> Vec<usize> {
        match self {
            Panes::One(_) => Vec::new(),
            Panes::Two { id, parts, .. } => {
                std::iter::once(*id).chain(parts.iter().flat_map(Panes::splits)).collect()
            }
        }
    }

    pub fn is_split(&self) -> bool {
        matches!(self, Panes::Two { .. })
    }

    pub fn first(&self) -> usize {
        match self {
            Panes::One(pane) => *pane,
            Panes::Two { parts, .. } => parts[0].first(),
        }
    }

    pub fn has(&self, pane: usize) -> bool {
        self.all().contains(&pane)
    }

    /// Puts a new pane beside one: below or above it, or right or left of it.
    pub fn split(&mut self, pane: usize, new: usize, down: bool, after: bool) {
        match self {
            Panes::One(one) if *one == pane => {
                let parts = if after { [pane, new] } else { [new, pane] };
                *self = Panes::Two { id: new, down, parts: Box::new(parts.map(Panes::One)) };
            }
            Panes::One(_) => {}
            Panes::Two { parts, .. } => parts.iter_mut().for_each(|part| part.split(pane, new, down, after)),
        }
    }

    /// The innermost split that a pane is in.
    fn around(&mut self, pane: usize) -> Option<&mut Panes> {
        let Panes::Two { parts, .. } = &*self else { return None };
        if parts.contains(&Panes::One(pane)) {
            return Some(self);
        }
        let Panes::Two { parts, .. } = self else { return None };
        parts.iter_mut().find_map(|part| part.around(pane))
    }

    /// Takes a pane away. What was beside it gets its place.
    pub fn remove(&mut self, pane: usize) {
        if let Some(around) = self.around(pane)
            && let Panes::Two { parts, .. } = &*around
        {
            let left = if parts[0] == Panes::One(pane) { &parts[1] } else { &parts[0] };
            *around = left.clone();
        }
    }

    /// The pane on the other side of the split that a pane is in.
    pub fn opposite(&self, pane: usize) -> Option<usize> {
        let Panes::Two { parts, .. } = self else { return None };
        match &**parts {
            [Panes::One(one), other] | [other, Panes::One(one)] if *one == pane => Some(other.first()),
            parts => parts.iter().find_map(|part| part.opposite(pane)),
        }
    }

    /// Has a pane take the place of the whole split it is in. Gives the panes
    /// that went away.
    pub fn unsplit(&mut self, pane: usize) -> Vec<usize> {
        let Some(around) = self.around(pane) else { return Vec::new() };
        let mut gone = around.all();
        gone.retain(|other| *other != pane);
        *around = Panes::One(pane);
        gone
    }

    /// Turns the split that a pane is in, and gives its number.
    pub fn turn(&mut self, pane: usize) -> Option<usize> {
        let Some(Panes::Two { id, down, .. }) = self.around(pane) else { return None };
        *down = !*down;
        Some(*id)
    }

    /// The pane that is some steps further, and round again at the end.
    pub fn step(&self, pane: usize, by: isize) -> usize {
        let all = self.all();
        let at = all.iter().position(|other| *other == pane).unwrap_or_default() as isize;
        all[(at + by).rem_euclid(all.len() as isize) as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::Panes;

    /// `[0 | [1 / 2]]`: 0 left of 1, which is above 2.
    fn show(panes: &Panes) -> String {
        match panes {
            Panes::One(pane) => pane.to_string(),
            Panes::Two { down, parts, .. } => {
                format!("[{} {} {}]", show(&parts[0]), if *down { "/" } else { "|" }, show(&parts[1]))
            }
        }
    }

    fn sample() -> Panes {
        let mut panes = Panes::default();
        panes.split(0, 1, false, true);
        panes.split(1, 2, true, true);
        panes
    }

    #[test]
    fn splits_go_inside_each_other() {
        let mut panes = sample();
        assert_eq!(show(&panes), "[0 | [1 / 2]]");
        panes.split(0, 3, false, false);
        panes.split(2, 4, true, false);
        assert_eq!(show(&panes), "[[3 | 0] | [1 / [4 / 2]]]");
        assert_eq!(panes.all(), [3, 0, 1, 4, 2]);
        assert_eq!(panes.splits(), [1, 3, 2, 4]);
        assert_eq!((panes.step(2, 1), panes.step(3, -1), panes.step(0, 1)), (3, 2, 1));
    }

    #[test]
    fn a_pane_that_goes_away_leaves_its_place() {
        let mut panes = sample();
        panes.remove(0);
        assert_eq!(show(&panes), "[1 / 2]");
        panes.remove(2);
        assert_eq!(show(&panes), "1");
        // The last one stays.
        panes.remove(1);
        assert_eq!((show(&panes), panes.is_split()), ("1".into(), false));
    }

    #[test]
    fn unsplitting_takes_what_is_beside_it() {
        let mut panes = sample();
        assert_eq!(panes.unsplit(2), [1]);
        assert_eq!(show(&panes), "[0 | 2]");
        let mut panes = sample();
        assert_eq!(panes.unsplit(0), [1, 2]);
        assert_eq!((show(&panes), panes.unsplit(0)), ("0".into(), vec![]));
    }

    #[test]
    fn knows_the_other_side_and_turns() {
        let mut panes = sample();
        assert_eq!([0, 1, 2].map(|pane| panes.opposite(pane)), [Some(1), Some(2), Some(1)]);
        assert_eq!(panes.turn(0), Some(1));
        assert_eq!(show(&panes), "[0 / [1 / 2]]");
        assert_eq!(Panes::default().turn(0), None);
    }
}
