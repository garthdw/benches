//! Dragging tabs and projects: along their list, onto a terminal, into another window, or out
//! into a window of their own. Rune carries the drag between windows, so each window says what a
//! drop on it does, and the window that has the item lets go of it.

use std::path::PathBuf;
use std::rc::Rc;

use rune::{Cursor, Cx, DragPayload, El, PayloadDragOutcome, PayloadHover, PointerEvent, Tx, tok};

use crate::app::State;
use crate::reorder::{List, Reorder, Span};
use crate::split::Edge;
use crate::view::{pane_key, pill};
use crate::windows::{
    Destination, move_tab_to_new_window, move_to_new_window, send_project, send_tab, tab_strays,
    torn_off,
};
use crate::workspace::Slot;

#[derive(Clone)]
pub(crate) enum Item {
    /// By its folder.
    Project(PathBuf),
    /// By its session.
    Tab(u64),
    /// A tab held by the grip on its pane in a split.
    Pane(u64),
}

/// What a drag carries between windows.
#[derive(Clone)]
pub(crate) struct Carried {
    pub(crate) item: Item,
    pub(crate) label: String,
}

/// A drag that started in this window.
pub(crate) struct Dragging {
    item: Item,
    /// Where in the item it was grabbed.
    grab: [f32; 2],
}

/// What dropping the dragged item now would do in this window.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Place {
    Reorder(Reorder),
    /// Splits the pane showing this session, taking this side.
    Split(u64, Edge),
    /// Shows the tab alone in the shown project.
    Strip,
    /// Takes the tab into the project for its own folder.
    Sidebar,
    /// Takes the project in.
    Window,
    /// Gives the project a window of its own.
    NewWindow,
}

/// A tab on its way from another window, to split `pane` once it is here.
pub(crate) struct Arriving {
    pub(crate) session: u64,
    pub(crate) pane: u64,
    pub(crate) edge: Edge,
}

/// Where this window's drop targets are.
pub(crate) struct DropAreas {
    sidebar_width: f32,
    strip: [f32; 4],
    pub(crate) projects: Rc<[Span]>,
    pub(crate) tabs: Rc<[Span]>,
    /// Each terminal shown, by session.
    panes: Vec<(u64, [f32; 4])>,
}

impl DropAreas {
    pub(crate) fn new(state: &State, cx: &Cx<State>, sidebar_width: f32) -> Self {
        let pane = |session: u64, key: &str| Some((session, cx.layout(key)?));
        let panes = match state.shown_split() {
            Some(split) => (split.panes().into_iter())
                .filter_map(|session| pane(session, &pane_key(session)))
                .collect(),
            None => (state.workspace.active_session().into_iter())
                .filter_map(|session| pane(session.id(), "terminal"))
                .collect(),
        };
        let tabs = state.workspace.project().map_or(0, |it| it.tabs.len());
        Self {
            sidebar_width,
            strip: cx.layout("tab-strip").unwrap_or_default(),
            projects: List::Projects.spans(cx, state.workspace.projects.len()),
            tabs: List::Tabs.spans(cx, tabs),
            panes,
        }
    }

    fn place(&self, state: &State, item: &Item, point: [f32; 2]) -> Option<Place> {
        let grab = state.dragging.as_ref().map(|dragging| dragging.grab);
        match (item, grab) {
            (Item::Project(_), None) => Some(Place::Window),
            (Item::Project(_), Some(_)) if torn_off(point, self.sidebar_width) => {
                Some(Place::NewWindow)
            }
            (Item::Project(root), Some([_, grab])) => {
                let index = state.workspace.project_index(root)?;
                let reorder = Reorder::new(List::Projects, index, point[1] - grab, &self.projects)?;
                Some(Place::Reorder(reorder))
            }
            (Item::Tab(session) | Item::Pane(session), _) => self
                .split(state, *session, point)
                .or_else(|| self.beside_panes(state, item, *session, grab, point)),
        }
    }

    /// The pane at `point` that the tab running `dragged` would split, and its nearest edge.
    fn split(&self, state: &State, dragged: u64, point: [f32; 2]) -> Option<Place> {
        let mut panes = self.panes.iter();
        let (pane, edge) =
            panes.find_map(|(pane, rect)| Some((*pane, Edge::nearest(point, *rect)?)))?;
        let project = state.workspace.project()?;
        project.split_partner(dragged, pane)?;
        Some(Place::Split(pane, edge))
    }

    fn beside_panes(
        &self,
        state: &State,
        item: &Item,
        session: u64,
        grab: Option<[f32; 2]>,
        point: [f32; 2],
    ) -> Option<Place> {
        match (item, grab) {
            (_, None) if point[0] < self.sidebar_width => Some(Place::Sidebar),
            (_, None) => Some(Place::Strip),
            (Item::Pane(_), Some(_)) => Edge::nearest(point, self.strip).map(|_| Place::Strip),
            (_, Some([grab, _])) => {
                let index = state.workspace.project()?.position(session)?;
                let reorder = Reorder::new(List::Tabs, index, point[0] - grab, &self.tabs)?;
                Some(Place::Reorder(reorder))
            }
        }
    }
}

/// Lets `source` be dragged as `item`. `drop_target` draws what it carries, so Rune doesn't.
pub(crate) fn draggable(source: El, item: Item, label: &str) -> El {
    let label = label.to_owned();
    source
        .on_drag_payload(move |_: &State| {
            Some(DragPayload::new(Carried {
                item: item.clone(),
                label: label.clone(),
            }))
        })
        .drag_preview_opacity(0.0)
        .on_payload_drag_start(|state: &mut State, payload: &DragPayload, tx: &mut Tx| {
            let grab = tx.active_app_drag().map(|drag| drag.grab_offset());
            state.dragging = payload.downcast_ref::<Carried>().map(|carried| Dragging {
                item: carried.item.clone(),
                grab: grab.unwrap_or_default(),
            });
        })
        .on_payload_drag_end(finish)
}

/// Has the whole window take drags, its own and other windows'.
pub(crate) fn drop_target(
    window: El,
    state: &State,
    cx: &Cx<State>,
    theme: &tok::Theme,
    areas: Rc<DropAreas>,
) -> El {
    let hover_areas = areas.clone();
    window
        .on_payload_hover(
            move |state: &mut State, hover: &PayloadHover, tx: &mut Tx| {
                let carried = hover.payload().downcast_ref::<Carried>();
                state.drop_place = carried.zip(hover.point()).and_then(|(carried, point)| {
                    hover_areas.place(state, &carried.item, [point.window_x, point.window_y])
                });
                tx.animated();
            },
        )
        .on_payload_drop_as(
            move |state: &mut State, carried: &Carried, point: PointerEvent, tx: &mut Tx| {
                drop_item(state, &areas, &carried.item, point, tx);
            },
        )
        .children(drop_highlight(state, cx, Place::Window))
        .children(dragged_label(state, cx, theme))
}

/// Covers what would take the dragged item, if that is `place`.
pub(crate) fn drop_highlight(state: &State, cx: &Cx<State>, place: Place) -> Option<El> {
    (state.drop_place == Some(place)).then(|| {
        rune::el()
            .key("drop-highlight")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(cx.accent().alpha(0.2))
    })
}

/// The dragged item's name by the pointer, unless the item itself slides along its list.
fn dragged_label(state: &State, cx: &Cx<State>, theme: &tok::Theme) -> Option<El> {
    const FROM_POINTER: f32 = 10.0;
    if matches!(state.drop_place, Some(Place::Reorder(_))) {
        return None;
    }
    let drag = cx.active_app_drag()?;
    let carried = drag.payload().downcast_ref::<Carried>()?;
    let [x, y] = drag.pointer()?;
    Some(
        pill(theme, "dragged".to_owned(), &carried.label, false, None)
            .absolute(x + FROM_POINTER, y + FROM_POINTER)
            .fill(theme.indicator)
            .cursor(Cursor::Grabbing)
            .raise(),
    )
}

fn drop_item(state: &mut State, areas: &DropAreas, item: &Item, point: PointerEvent, tx: &mut Tx) {
    let point = [point.window_x, point.window_y];
    let Some(place) = areas.place(state, item, point) else {
        return;
    };
    if state.dragging.is_none() {
        take_in(state, item, place);
        return;
    }
    match (place, item) {
        (Place::Reorder(reorder), _) => reorder.drop(state, tx),
        (Place::NewWindow, Item::Project(root)) => {
            if let Some(index) = state.workspace.project_index(root) {
                move_to_new_window(state, index, state.desktop_point(point));
            }
        }
        (Place::Split(pane, edge), Item::Tab(session) | Item::Pane(session)) => {
            let project = state.workspace.project();
            let partner = project.and_then(|project| project.split_partner(*session, pane));
            if let Some(partner) = partner {
                state.workspace.split_tab(*session, partner, edge);
                tx.instant();
            }
        }
        (Place::Strip, Item::Pane(session)) => {
            if let Some((_, Slot::Tab(index))) = state.workspace.locate(*session) {
                state.workspace.unsplit_tab(index);
                state.workspace.select_tab(index);
                tx.instant();
            }
        }
        _ => {}
    }
}

/// Asks the window `item` is in to send it here.
fn take_in(state: &mut State, item: &Item, place: Place) {
    if let (Place::Split(pane, edge), Item::Tab(session) | Item::Pane(session)) = (place, item) {
        state.arriving = Some(Arriving {
            session: *session,
            pane,
            edge,
        });
    }
    let root = match place {
        Place::Split(..) | Place::Strip => state.active_root(),
        _ => None,
    };
    state.fleet.ask_for_dropped(Destination {
        window: state.window,
        root,
    });
}

/// Ends a drag from this window, wherever it was let go.
fn finish(state: &mut State, outcome: PayloadDragOutcome, _: &mut Tx) {
    state.drop_place = None;
    let destination = state.fleet.take_destination();
    let Some(Dragging { item, .. }) = state.dragging.take() else {
        return;
    };
    match (outcome, destination) {
        (PayloadDragOutcome::Dropped, Some(destination)) => match item {
            Item::Project(root) => send_project(state, &root, destination),
            Item::Tab(session) | Item::Pane(session) => send_tab(state, session, destination),
        },
        (PayloadDragOutcome::ReleasedOutside { screen }, _) => match item {
            Item::Project(root) => {
                if let Some(index) = state.workspace.project_index(&root) {
                    move_to_new_window(state, index, screen);
                }
            }
            Item::Tab(session) | Item::Pane(session) => {
                if !tab_strays(state, screen) {
                    move_tab_to_new_window(state, session, screen);
                }
            }
        },
        _ => {}
    }
}
