//! Dragging a project or tab to a new place in its list.

use std::rc::Rc;

use rune::{Anim, Cursor, Cx, El, Spring, Tx, tok};

use crate::drag::Place;
use crate::state::State;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum List {
    Projects,
    Tabs,
}

/// An item on its way along its list.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Reorder {
    list: List,
    index: usize,
    travel: f32,
    target: usize,
}

impl Reorder {
    /// Item `index` dragged until it starts at `start` along the list.
    pub(crate) fn new(list: List, index: usize, start: f32, spans: &[Span]) -> Option<Self> {
        let travel = start - spans.get(index)?.start;
        Some(Self {
            list,
            index,
            travel,
            target: target(spans, index, travel),
        })
    }

    pub(crate) fn drop(self, state: &mut State, tx: &mut Tx) {
        if self.target == self.index {
            return;
        }
        match self.list {
            List::Projects => {
                state.workspace.move_project(self.index, self.target);
                state.hovered_project = None;
            }
            List::Tabs => state.workspace.move_tab(self.index, self.target),
        }
        // Keys follow places, so animating would slide and fade each place's old item.
        tx.instant();
        tx.color_motion(Spring::NONE);
    }
}

/// Where the window shows an item, along its list's axis.
#[derive(Clone, Copy)]
pub(crate) struct Span {
    pub(crate) start: f32,
    length: f32,
}

impl Span {
    pub(crate) fn end(self) -> f32 {
        self.start + self.length
    }

    fn middle(self) -> f32 {
        self.start + self.length / 2.0
    }
}

impl List {
    pub(crate) fn key(self, index: usize) -> String {
        match self {
            List::Projects => format!("project-{index}"),
            List::Tabs => format!("tab-{index}"),
        }
    }

    /// Empty until every item has been laid out.
    pub(crate) fn spans(self, cx: &Cx<State>, count: usize) -> Rc<[Span]> {
        // Every item is read before any missing one gives up: Rune re-runs the view only for the
        // layouts it read, and only a few times a frame.
        let layouts: Vec<_> = (0..count)
            .map(|index| cx.window_layout(&self.key(index)))
            .collect();
        (layouts.into_iter())
            .map(|layout| {
                let [x, y, width, height] = layout?;
                let (start, length) = match self {
                    List::Projects => (y, height),
                    List::Tabs => (x, width),
                };
                Some(Span { start, length })
            })
            .collect::<Option<_>>()
            .unwrap_or_default()
    }

    /// Draws item `index` where a drag in this list has it.
    pub(crate) fn place(
        self,
        item: El,
        state: &State,
        theme: &tok::Theme,
        index: usize,
        spans: &[Span],
    ) -> El {
        let dragged = match state.drop_place {
            Some(Place::Reorder(reorder)) if reorder.list == self => reorder,
            _ => return item.cursor(Cursor::Default),
        };
        let offset = offset(spans, dragged.index, dragged.travel, index);
        let item = match self {
            List::Projects => item.offset(0.0, offset),
            List::Tabs => item.offset(offset, 0.0),
        };
        if dragged.index == index {
            // Opaque, as it covers the items it passes.
            item.fill(theme.indicator)
                .cursor(Cursor::Grabbing)
                .offset_motion(Anim::INSTANT)
                .raise()
        } else {
            item
        }
    }
}

/// Where item `from` lands after `travel`: past each neighbour whose middle its edge has crossed.
fn target(spans: &[Span], from: usize, travel: f32) -> usize {
    let Some(&item) = spans.get(from) else {
        return from;
    };
    let before = spans.iter().take(from);
    let after = spans.iter().skip(from + 1);
    let passed_before = before.filter(|span| item.start + travel < span.middle());
    let passed_after = after.filter(|span| item.end() + travel > span.middle());
    from + passed_after.count() - passed_before.count()
}

/// How far item `index` is drawn from its place while item `from` is dragged by `travel`.
fn offset(spans: &[Span], from: usize, travel: f32, index: usize) -> f32 {
    let (Some(item), [first, second, ..], Some(last)) = (spans.get(from), spans, spans.last())
    else {
        return 0.0;
    };
    let target = target(spans, from, travel);
    let room = item.length + second.start - first.end();
    if index == from {
        travel.clamp(first.start - item.start, last.end() - item.end())
    } else if (from..=target).contains(&index) {
        -room
    } else if (target..=from).contains(&index) {
        room
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Items 40, 100 and 60 points long, 4 apart.
    const SPANS: [Span; 3] = [
        Span {
            start: 10.0,
            length: 40.0,
        },
        Span {
            start: 54.0,
            length: 100.0,
        },
        Span {
            start: 158.0,
            length: 60.0,
        },
    ];

    fn offsets(from: usize, travel: f32) -> [f32; 3] {
        [0, 1, 2].map(|index| offset(&SPANS, from, travel, index))
    }

    #[test]
    fn an_item_passes_a_neighbour_once_its_edge_crosses_the_middle() {
        assert_eq!(target(&SPANS, 0, 53.0), 0);
        assert_eq!(target(&SPANS, 0, 55.0), 1);
        assert_eq!(target(&SPANS, 0, 500.0), 2);
        assert_eq!(target(&SPANS, 2, -53.0), 2);
        assert_eq!(target(&SPANS, 2, -55.0), 1);
        assert_eq!(target(&SPANS, 2, -500.0), 0);
    }

    #[test]
    fn passed_neighbours_make_room_and_the_item_stays_in_the_list() {
        assert_eq!(offsets(0, 55.0), [55.0, -44.0, 0.0]);
        assert_eq!(offsets(0, 500.0), [168.0, -44.0, -44.0]);
        assert_eq!(offsets(2, -500.0), [64.0, 64.0, -148.0]);
    }

    #[test]
    fn items_not_laid_out_stay_put() {
        assert_eq!(target(&[], 1, 500.0), 1);
        assert_eq!(offset(&[], 1, 500.0, 1), 0.0);
    }
}
