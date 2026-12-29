//! Dragging tabs and projects: along their list, onto a terminal, into another window, or out
//! into a window of their own. Rune carries the drag between windows, so each window says what a
//! drop on it does, and the window that has the item lets go of it.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use rune::{Cursor, Cx, DragPayload, El, PayloadDragOutcome, PayloadHover, PointerEvent, Tx, tok};

use crate::fleet::Destination;
use crate::reorder::{List, Reorder, Span};
use crate::split::Edge;
use crate::state::State;
use crate::ui::{pane_key, pill};
use crate::windows::{
    move_tab_to_new_window, move_to_new_window, send_project, send_tab, tab_strays, torn_off,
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
    /// The folder a tab's shell was in when the drag began.
    folder: Option<PathBuf>,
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
    /// Moves the tab to the project at this place in the sidebar.
    Project(usize),
    /// Opens a project for the tab's folder.
    NewProject,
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
    /// The folder the sidebar offers to open a project for, while a tab from a folder without one
    /// is dragged over this window.
    pub(crate) new_project: Option<PathBuf>,
    /// Where the zone that offers it starts, once drawn. Projects scroll under it.
    new_project_top: Option<f32>,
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
            new_project: (sidebar_width > 0.0)
                .then(|| new_project_folder(state, cx))
                .flatten(),
            new_project_top: cx.window_layout(NEW_PROJECT).map(|[_, top, ..]| top),
            panes,
        }
    }

    fn place(&self, state: &State, carried: &Carried, point: [f32; 2]) -> Option<Place> {
        let item = &carried.item;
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
            (Item::Tab(session) | Item::Pane(session), _) if self.over_sidebar(point) => {
                self.project_place(state, *session, carried.folder.as_deref()?, point[1])
            }
            (Item::Tab(session) | Item::Pane(session), _) => self
                .split(state, *session, point)
                .or_else(|| self.on_strip(state, item, *session, grab, point)),
        }
    }

    /// Whether `point` is in the sidebar below its title bar, which a drag along the tab strip may
    /// stray into.
    fn over_sidebar(&self, [x, y]: [f32; 2]) -> bool {
        let [_, top, _, height] = self.strip;
        x < self.sidebar_width && y >= top + height
    }

    /// Where a tab let go in the sidebar at `y` goes: the project there, else the one for its
    /// `folder`, unless it is in that project already.
    fn project_place(&self, state: &State, session: u64, folder: &Path, y: f32) -> Option<Place> {
        let pointed = if self.new_project_top.is_some_and(|top| y >= top) {
            None
        } else {
            self.projects.iter().position(|span| y < span.end())
        };
        let Some(index) = pointed.or_else(|| state.workspace.project_index(folder)) else {
            return self.new_project.is_some().then_some(Place::NewProject);
        };
        let home = state.workspace.locate(session).map(|(home, _)| home);
        (home != Some(index)).then_some(Place::Project(index))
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

    fn on_strip(
        &self,
        state: &State,
        item: &Item,
        session: u64,
        grab: Option<[f32; 2]>,
        point: [f32; 2],
    ) -> Option<Place> {
        match (item, grab) {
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
        .on_drag_payload(move |state: &State| {
            Some(DragPayload::new(Carried {
                item: item.clone(),
                label: label.clone(),
                folder: match item {
                    Item::Project(_) => None,
                    Item::Tab(session) | Item::Pane(session) => state.workspace.tab_folder(session),
                },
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
                    hover_areas.place(state, carried, [point.window_x, point.window_y])
                });
                tx.animated();
            },
        )
        .on_payload_drop_as(
            move |state: &mut State, carried: &Carried, point: PointerEvent, tx: &mut Tx| {
                drop_item(state, &areas, carried, point, tx);
            },
        )
        .children(drop_highlight(state, cx, Place::Window))
        .children(dragged_label(state, cx, theme))
}

/// The element that takes a dragged tab into a project of its own.
pub(crate) const NEW_PROJECT: &str = "new-project";

fn new_project_folder(state: &State, cx: &Cx<State>) -> Option<PathBuf> {
    let drag = cx.active_app_drag()?;
    drag.pointer()?;
    let folder = (drag.payload().downcast_ref::<Carried>()?.folder).clone()?;
    state
        .workspace
        .project_index(&folder)
        .is_none()
        .then_some(folder)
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

fn drop_item(
    state: &mut State,
    areas: &DropAreas,
    carried: &Carried,
    point: PointerEvent,
    tx: &mut Tx,
) {
    let point = [point.window_x, point.window_y];
    let Some(place) = areas.place(state, carried, point) else {
        return;
    };
    if state.dragging.is_none() {
        take_in(state, carried, place);
        return;
    }
    match (place, &carried.item) {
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
        (Place::Project(_) | Place::NewProject, Item::Tab(session) | Item::Pane(session)) => {
            if let Some(root) = joined_root(state, carried, place) {
                state.workspace.move_tab_to_project(*session, root);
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

/// The folder of the project that a tab dropped at `place` joins.
fn joined_root(state: &State, carried: &Carried, place: Place) -> Option<PathBuf> {
    match place {
        Place::Split(..) | Place::Strip => state.active_root(),
        Place::Project(index) => (state.workspace.projects.get(index)).map(|it| it.root.clone()),
        Place::NewProject => carried.folder.clone(),
        Place::Reorder(_) | Place::Window | Place::NewWindow => None,
    }
}

/// Asks the window the dragged item is in to send it here.
fn take_in(state: &mut State, carried: &Carried, place: Place) {
    if let (Place::Split(pane, edge), Item::Tab(session) | Item::Pane(session)) =
        (place, &carried.item)
    {
        state.arriving = Some(Arriving {
            session: *session,
            pane,
            edge,
        });
    }
    state.fleet.drag.ask_for_dropped(Destination {
        window: state.window,
        root: joined_root(state, carried, place),
    });
}

/// Ends a drag from this window, wherever it was let go.
fn finish(state: &mut State, outcome: PayloadDragOutcome, _: &mut Tx) {
    state.drop_place = None;
    let destination = state.fleet.drag.take_destination();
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
