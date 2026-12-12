//! How the tabs of a split view share the terminal area.

use serde::{Deserialize, Serialize};

/// Between two panes, in points: wide enough to grab.
pub(crate) const DIVIDER: f32 = 5.0;
/// Neither side of a divider can be dragged smaller than this share of both.
const MIN_SHARE: f32 = 0.1;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    /// Side by side.
    Row,
    /// One above the other.
    Column,
}

/// The side of a pane that another takes when dropped there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

impl Edge {
    /// The edge nearest to a point in `rect`, if it is in there.
    pub fn nearest([x, y]: [f32; 2], [left, top, width, height]: [f32; 4]) -> Option<Self> {
        let (across, down) = ((x - left) / width, (y - top) / height);
        if !(0.0..1.0).contains(&across) || !(0.0..1.0).contains(&down) {
            return None;
        }
        [
            (across, Self::Left),
            (1.0 - across, Self::Right),
            (down, Self::Top),
            (1.0 - down, Self::Bottom),
        ]
        .into_iter()
        .min_by(|(one, _), (other, _)| one.total_cmp(other))
        .map(|(_, edge)| edge)
    }

    fn axis(self) -> Axis {
        match self {
            Self::Left | Self::Right => Axis::Row,
            Self::Top | Self::Bottom => Axis::Column,
        }
    }

    pub fn leads(self) -> bool {
        matches!(self, Self::Left | Self::Top)
    }

    /// The half of a `width` by `height` area at this edge, as its left, top, width and height.
    pub fn half(self, [width, height]: [f32; 2]) -> [f32; 4] {
        let (across, down) = (width / 2.0, height / 2.0);
        match self {
            Self::Left => [0.0, 0.0, across, height],
            Self::Right => [across, 0.0, across, height],
            Self::Top => [0.0, 0.0, width, down],
            Self::Bottom => [0.0, down, width, down],
        }
    }
}

/// `T` names a pane: its session's id, or its tab's index in a saved layout.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layout<T> {
    Pane(T),
    Split {
        axis: Axis,
        /// What the first takes of the room both share.
        share: f32,
        first: Box<Layout<T>>,
        second: Box<Layout<T>>,
    },
}

impl<T: Copy + PartialEq> Layout<T> {
    pub fn panes(&self) -> Vec<T> {
        match self {
            Self::Pane(pane) => vec![*pane],
            Self::Split { first, second, .. } => {
                let mut panes = first.panes();
                panes.extend(second.panes());
                panes
            }
        }
    }

    pub fn contains(&self, pane: T) -> bool {
        self.panes().contains(&pane)
    }

    /// Halves `target`, giving `pane` the half at `edge`.
    pub fn insert(&mut self, pane: T, target: T, edge: Edge) {
        match self {
            Self::Pane(found) if *found == target => {
                let (first, second) = if edge.leads() {
                    (pane, target)
                } else {
                    (target, pane)
                };
                *self = Self::Split {
                    axis: edge.axis(),
                    share: 0.5,
                    first: Box::new(Self::Pane(first)),
                    second: Box::new(Self::Pane(second)),
                };
            }
            Self::Pane(_) => {}
            Self::Split { first, second, .. } => {
                first.insert(pane, target, edge);
                second.insert(pane, target, edge);
            }
        }
    }

    /// Renames every pane, dropping those `rename` has no name for; a neighbour takes their room.
    pub fn renamed<U>(&self, rename: &impl Fn(T) -> Option<U>) -> Option<Layout<U>> {
        match self {
            Self::Pane(pane) => rename(*pane).map(Layout::Pane),
            Self::Split {
                axis,
                share,
                first,
                second,
            } => match (first.renamed(rename), second.renamed(rename)) {
                (Some(first), Some(second)) => Some(Layout::Split {
                    axis: *axis,
                    share: *share,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (first, second) => first.or(second),
            },
        }
    }

    /// Sets the share at divider `index`, counting each split before those in its first side,
    /// then those in its second.
    pub fn set_share(&mut self, index: usize, to: f32) {
        if let Self::Split {
            share,
            first,
            second,
            ..
        } = self
        {
            let in_first = first.panes().len() - 1;
            match index.checked_sub(1) {
                None => *share = to.clamp(MIN_SHARE, 1.0 - MIN_SHARE),
                Some(index) if index < in_first => first.set_share(index, to),
                Some(index) => second.set_share(index - in_first, to),
            }
        }
    }

    /// The width and height `pane` gets of `size`, with dividers `divider` wide.
    pub fn pane_size(&self, pane: T, size: (f32, f32), divider: f32) -> Option<(f32, f32)> {
        match self {
            Self::Pane(found) => (*found == pane).then_some(size),
            Self::Split {
                axis,
                share,
                first,
                second,
            } => {
                let sized = |share: f32| match axis {
                    Axis::Row => ((size.0 - divider) * share, size.1),
                    Axis::Column => (size.0, (size.1 - divider) * share),
                };
                first
                    .pane_size(pane, sized(*share), divider)
                    .or_else(|| second.pane_size(pane, sized(1.0 - share), divider))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1 beside 2 above 3.
    fn layout() -> Layout<u64> {
        let mut layout = Layout::Pane(1);
        layout.insert(2, 1, Edge::Right);
        layout.insert(3, 2, Edge::Bottom);
        layout
    }

    #[test]
    fn a_pane_takes_the_half_at_the_edge_it_is_dropped_on() {
        assert_eq!(layout().panes(), [1, 2, 3]);
        let mut layout = layout();
        layout.insert(4, 1, Edge::Top);
        assert_eq!(layout.panes(), [4, 1, 2, 3]);
        assert_eq!(
            layout.pane_size(1, (205.0, 105.0), 5.0),
            Some((100.0, 50.0))
        );
    }

    #[test]
    fn a_neighbour_takes_the_room_of_a_pane_that_goes() {
        let keep = |gone: u64| move |pane: u64| (pane != gone).then_some(pane);
        let without = layout().renamed(&keep(2)).unwrap();
        assert_eq!(without.panes(), [1, 3]);
        assert_eq!(
            without.pane_size(3, (205.0, 100.0), 5.0),
            Some((100.0, 100.0))
        );
        assert_eq!(Layout::Pane(1).renamed(&keep(1)), None);
    }

    #[test]
    fn each_divider_moves_its_own_split() {
        let mut layout = layout();
        layout.set_share(0, 0.25);
        layout.set_share(1, 0.0);
        let size = |pane| layout.pane_size(pane, (405.0, 205.0), 5.0).unwrap();
        assert_eq!(size(1), (100.0, 205.0));
        assert_eq!(size(2), (300.0, 20.0));
    }

    #[test]
    fn the_nearest_edge_allows_for_the_panes_shape() {
        let wide = [100.0, 100.0, 400.0, 100.0];
        assert_eq!(Edge::nearest([140.0, 130.0], wide), Some(Edge::Left));
        assert_eq!(Edge::nearest([300.0, 190.0], wide), Some(Edge::Bottom));
        assert_eq!(Edge::nearest([99.0, 130.0], wide), None);
    }
}
