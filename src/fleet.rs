//! Shared per-process coordination handles composed inside `Fleet`.
//! Each concern owns its own `RefCell`, so polling plugins, dropping a drag, or sharing a config
//! never borrows the window registry.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};

use benches_core::config::{Config, Paths};
use benches_core::plugins::{self, Plugin};
use rune::{Waker, WindowHandle};

use crate::contributions::find_plugins;
use crate::workspace::{Project, SavedWorkspace};

pub(crate) type WindowId = u32;

pub const MAIN_WINDOW: WindowId = 0;

/// Where an item dragged into another window goes.
pub(crate) struct Destination {
    pub(crate) window: WindowId,
    /// The folder of the project a tab joins there, or opens if there is none.
    pub(crate) root: Option<PathBuf>,
}

/// A window to open for projects that wait in its inbox.
pub(crate) struct NewWindow {
    pub(crate) window: WindowId,
    pub(crate) config: Config,
    pub(crate) paths: Option<Paths>,
    /// On the desktop, where known.
    pub(crate) position: Option<(i32, i32)>,
}

/// Composes the independent coordination handles shared by every window of the app.
#[derive(Clone)]
pub struct Fleet {
    pub(crate) windows: WindowHub,
    pub(crate) plugins: PluginStore,
    pub(crate) config: ConfigBus,
    pub(crate) drag: DragSlot,
}

impl Default for Fleet {
    fn default() -> Self {
        let wakers = Wakers::default();
        Self {
            windows: WindowHub::new(wakers.clone()),
            plugins: PluginStore::new(wakers.clone()),
            config: ConfigBus::new(wakers),
            drag: DragSlot::default(),
        }
    }
}

impl Fleet {
    pub(crate) fn unregister(&self, window: WindowId) {
        self.windows.unregister(window);
        self.config.unregister(window);
    }

    /// Opens a window as the app's windows said to, which modules below `app` can't do themselves.
    pub(crate) fn open_window(&self, new: NewWindow) {
        let open = self.windows.inner.borrow().open.clone();
        match open {
            Some(open) => open(self, new),
            None => eprintln!("benches: open a window: no window said how"),
        }
    }
}

/// Each window's waker, shared with threads that wake every window once they're done.
#[derive(Clone, Default)]
struct Wakers(Arc<Mutex<HashMap<WindowId, Waker>>>);

impl Wakers {
    fn lock(&self) -> MutexGuard<'_, HashMap<WindowId, Waker>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wakes every window but `skipped`, outside the lock and any `RefCell` borrow, as a waker
    /// may poll a window that borrows them again.
    fn wake_all_but(&self, skipped: Option<WindowId>) {
        let wakers: Vec<Waker> = self
            .lock()
            .iter()
            .filter(|(window, _)| Some(**window) != skipped)
            .map(|(_, waker)| waker.clone())
            .collect();
        for waker in wakers {
            waker();
        }
    }
}

/// Window registry, waker registry, project handover inbox, and quit-layout merge buffer.
#[derive(Clone)]
pub(crate) struct WindowHub {
    inner: Rc<RefCell<HubInner>>,
    wakers: Wakers,
}

type OpenWindow = Rc<dyn Fn(&Fleet, NewWindow)>;

#[derive(Default)]
struct HubInner {
    opened: WindowId,
    open: Option<OpenWindow>,
    entries: HashMap<WindowId, HubEntry>,
    /// What each window left for the layout as the app quit.
    saved: BTreeMap<WindowId, SavedWorkspace>,
}

#[derive(Default)]
struct HubEntry {
    reveal: Option<Rc<dyn Fn(u64)>>,
    flash: Option<Rc<dyn Fn()>>,
    ask_to_quit: Option<Rc<dyn Fn()>>,
    inbox: Vec<Project>,
}

impl WindowHub {
    fn new(wakers: Wakers) -> Self {
        Self {
            inner: Rc::default(),
            wakers,
        }
    }

    pub(crate) fn reserve_window(&self) -> WindowId {
        let mut inner = self.inner.borrow_mut();
        inner.opened += 1;
        inner.opened
    }

    /// `open` opens a window of the app. It takes the `Fleet` rather than holding one, which would
    /// keep itself alive.
    pub(crate) fn on_open_window(&self, open: impl Fn(&Fleet, NewWindow) + 'static) {
        self.inner.borrow_mut().open = Some(Rc::new(open));
    }

    pub(crate) fn register(&self, window: WindowId, waker: Waker) {
        self.wakers.lock().insert(window, waker);
    }

    fn unregister(&self, window: WindowId) {
        self.inner.borrow_mut().entries.remove(&window);
        self.wakers.lock().remove(&window);
    }

    /// `reveal` shows a session in `window` and brings the window forward, if the window has it.
    pub(crate) fn on_reveal(&self, window: WindowId, reveal: impl Fn(u64) + 'static) {
        self.inner
            .borrow_mut()
            .entries
            .entry(window)
            .or_default()
            .reveal = Some(Rc::new(reveal));
    }

    /// Shows the session wherever it lives, as a clicked notification asks.
    pub(crate) fn reveal(&self, session: u64) {
        let reveals: Vec<_> = self
            .inner
            .borrow()
            .entries
            .values()
            .filter_map(|entry| entry.reveal.clone())
            .collect();
        for reveal in reveals {
            reveal(session);
        }
    }

    /// `flash` asks for attention to `window` without bringing it forward.
    pub(crate) fn on_flash(&self, window: WindowId, flash: impl Fn() + 'static) {
        self.inner
            .borrow_mut()
            .entries
            .entry(window)
            .or_default()
            .flash = Some(Rc::new(flash));
    }

    pub(crate) fn flash(&self, window: WindowId) {
        let flash =
            (self.inner.borrow().entries.get(&window)).and_then(|entry| entry.flash.clone());
        if let Some(flash) = flash {
            flash();
        }
    }

    /// `ask` quits the app, unless a program in `window` or a later one waits for an answer.
    pub(crate) fn on_ask_to_quit(&self, window: WindowId, ask: impl Fn() + 'static) {
        self.inner
            .borrow_mut()
            .entries
            .entry(window)
            .or_default()
            .ask_to_quit = Some(Rc::new(ask));
    }

    /// Leaves a quit to the next window after `window`. Answers whether there is one.
    pub(crate) fn ask_next_to_quit(&self, window: WindowId) -> bool {
        let next = (self.inner.borrow().entries.iter())
            .filter(|(id, _)| **id > window)
            .filter_map(|(id, entry)| Some((*id, entry.ask_to_quit.clone()?)))
            .min_by_key(|(id, _)| *id);
        if let Some((_, ask)) = &next {
            ask();
        }
        next.is_some()
    }

    pub(crate) fn has_window_besides(&self, window: WindowId) -> bool {
        self.inner.borrow().entries.keys().any(|id| *id != window)
    }

    pub(crate) fn send(&self, window: WindowId, project: Project) {
        let waker = {
            self.inner
                .borrow_mut()
                .entries
                .entry(window)
                .or_default()
                .inbox
                .push(project);
            self.wakers.lock().get(&window).cloned()
        };
        if let Some(waker) = waker {
            waker();
        }
    }

    pub(crate) fn take(&self, window: WindowId) -> Vec<Project> {
        self.inner
            .borrow_mut()
            .entries
            .get_mut(&window)
            .map(|entry| std::mem::take(&mut entry.inbox))
            .unwrap_or_default()
    }

    /// Records `window`'s layout at quit. Once the main window's is in, answers its layout with
    /// the other windows' projects after its own or joined to them, so whichever window quits last
    /// saves them all. Torn-off windows are not restored: their projects come back in the main
    /// window.
    pub(crate) fn deposit(
        &self,
        window: WindowId,
        layout: SavedWorkspace,
    ) -> Option<SavedWorkspace> {
        let mut inner = self.inner.borrow_mut();
        inner.saved.insert(window, layout);
        let mut merged = inner.saved.get(&MAIN_WINDOW)?.clone();
        let others = inner.saved.iter().filter(|(id, _)| **id != MAIN_WINDOW);
        for project in others.flat_map(|(_, layout)| &layout.projects) {
            merged.add_project(project);
        }
        Some(merged)
    }
}

/// The palette plugins every window offers.
#[derive(Clone)]
pub(crate) struct PluginStore {
    inner: Rc<RefCell<Plugins>>,
    wakers: Wakers,
}

#[derive(Default)]
struct Plugins {
    loaded: Arc<Vec<Plugin>>,
    /// Why plugins were left out on the last load, shown in every window until dismissed.
    error: Option<String>,
    /// The last load's plugins, once the login shell says which have what they require. A
    /// later load replaces it, dropping the older answer.
    pending: Option<mpsc::Receiver<Vec<Plugin>>>,
    /// Counts changes to `loaded` and `error`, so each window knows when to redraw.
    generation: u64,
}

impl PluginStore {
    fn new(wakers: Wakers) -> Self {
        Self {
            inner: Rc::default(),
            wakers,
        }
    }

    pub(crate) fn plugins(&self) -> Arc<Vec<Plugin>> {
        self.inner.borrow().loaded.clone()
    }

    #[cfg(test)]
    pub(crate) fn set_plugins(&self, plugins: Vec<Plugin>) {
        let mut inner = self.inner.borrow_mut();
        inner.loaded = Arc::new(plugins);
        inner.generation += 1;
    }

    pub(crate) fn plugin_error(&self) -> Option<String> {
        self.inner.borrow().error.clone()
    }

    pub(crate) fn dismiss_plugin_error(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.error = None;
        inner.generation += 1;
    }

    #[cfg(test)]
    pub(crate) fn plugin_generation(&self) -> u64 {
        self.inner.borrow().generation
    }

    #[cfg(test)]
    pub(crate) fn is_pending(&self) -> bool {
        self.inner.borrow().pending.is_some()
    }

    /// Finds the plugins in `dirs`, reporting broken ones, then asks the login shell off the UI
    /// thread which have what they require, waking every window once it answers.
    pub(crate) fn load_plugins(&self, dirs: &[PathBuf], config: &Config) {
        let (found, errors) = find_plugins(dirs, config);
        let shell = config.shell.clone();
        let (sender, receiver) = mpsc::channel();
        {
            let mut inner = self.inner.borrow_mut();
            inner.error = (!errors.is_empty()).then(|| errors.join("\n"));
            inner.pending = Some(receiver);
            inner.generation += 1;
        }
        let wakers = self.wakers.clone();
        std::thread::spawn(move || {
            if sender.send(plugins::available(&shell, found)).is_ok() {
                wakers.wake_all_but(None);
            }
        });
    }

    pub(crate) fn plugins_loading(&self) -> bool {
        self.inner.borrow().pending.is_some()
    }

    /// Takes the plugins a load found, once they're ready, and answers the plugins'
    /// generation, which a window compares with the one it last showed.
    pub(crate) fn poll_plugins(&self) -> u64 {
        let mut inner = self.inner.borrow_mut();
        match inner.pending.as_ref().map(mpsc::Receiver::try_recv) {
            Some(Ok(found)) => {
                inner.pending = None;
                let replaced = std::mem::replace(&mut inner.loaded, Arc::new(found));
                inner.generation += 1;
                // A call still running holds the old plugins, so they're ended rather than left
                // until it lets go. Off the UI thread, as ending a process group can take a while.
                std::thread::spawn(move || replaced.iter().for_each(Plugin::shutdown));
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => inner.pending = None,
            Some(Err(mpsc::TryRecvError::Empty)) | None => {}
        }
        inner.generation
    }
}

type Configured = Rc<dyn Fn(&Config)>;

/// Config reload sync, the settings window handle and requests for its About page.
#[derive(Clone)]
pub(crate) struct ConfigBus {
    inner: Rc<RefCell<ConfigInner>>,
    wakers: Wakers,
}

#[derive(Default)]
struct ConfigInner {
    configured: HashMap<WindowId, Configured>,
    /// A config reloaded in another window, for this one to take on its next poll.
    inbox: HashMap<WindowId, Config>,
    /// The settings window, once opened.
    settings: Option<WindowHandle>,
    /// Whether the settings window turns to its About page on its next poll.
    about_asked: bool,
    /// Counts configs shared between windows, so the settings window knows when to read again.
    generation: u64,
}

impl ConfigBus {
    fn new(wakers: Wakers) -> Self {
        Self {
            inner: Rc::default(),
            wakers,
        }
    }

    /// `configured` applies a config to what the window keeps outside its state.
    pub(crate) fn on_config(&self, window: WindowId, configured: impl Fn(&Config) + 'static) {
        self.inner
            .borrow_mut()
            .configured
            .insert(window, Rc::new(configured));
    }

    pub(crate) fn configured(&self, window: WindowId, config: &Config) {
        let configured = self.inner.borrow().configured.get(&window).cloned();
        if let Some(configured) = configured {
            configured(config);
        }
    }

    fn unregister(&self, window: WindowId) {
        let mut inner = self.inner.borrow_mut();
        inner.configured.remove(&window);
        inner.inbox.remove(&window);
    }

    /// Hands `config` to every window but `from`, which applied it itself.
    pub(crate) fn share_config(&self, from: WindowId, config: &Config) {
        let windows: Vec<WindowId> = self
            .wakers
            .lock()
            .keys()
            .copied()
            .filter(|window| *window != from)
            .collect();
        let mut inner = self.inner.borrow_mut();
        inner.generation += 1;
        for window in windows {
            inner.inbox.insert(window, config.clone());
        }
        drop(inner);
        self.wakers.wake_all_but(Some(from));
    }

    pub(crate) fn take_config(&self, window: WindowId) -> Option<Config> {
        self.inner.borrow_mut().inbox.remove(&window)
    }

    pub(crate) fn config_generation(&self) -> u64 {
        self.inner.borrow().generation
    }

    pub(crate) fn settings(&self) -> Option<WindowHandle> {
        self.inner.borrow().settings.clone()
    }

    pub(crate) fn set_settings(&self, handle: WindowHandle) {
        self.inner.borrow_mut().settings = Some(handle);
    }

    /// Has the settings window turn to its About page, once it opens if it isn't open.
    pub(crate) fn ask_for_about(&self) {
        self.inner.borrow_mut().about_asked = true;
        self.wakers.wake_all_but(None);
    }

    /// Whether the About page was asked for since the last call.
    pub(crate) fn take_about_request(&self) -> bool {
        std::mem::take(&mut self.inner.borrow_mut().about_asked)
    }
}

/// Mailbox holding where a dragged item was just dropped across windows.
#[derive(Clone, Default)]
pub(crate) struct DragSlot(Rc<RefCell<Option<Destination>>>);

impl DragSlot {
    /// Asks whichever window's item was just dropped to send it to `destination`.
    pub(crate) fn ask_for_dropped(&self, destination: Destination) {
        *self.0.borrow_mut() = Some(destination);
    }

    pub(crate) fn take_destination(&self) -> Option<Destination> {
        self.0.borrow_mut().take()
    }
}
