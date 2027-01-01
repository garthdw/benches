use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::ExitStatus;

use benches_core::clipboard::ClipboardLocation;
use rune::TextEdit;

use anyhow::Context;

use crate::palette_state::Page;
use crate::state::{Confirm, ReloadToast, State};
use benches_core::clipboard::{ClipboardRequest, Terminator};
use benches_core::glyph_protocol::receive;
use benches_core::grid::{Grid, GridBuilder, Presentation, new_terminal};
use benches_core::protocol::{ProgramState, Progress, ProgressKind};
use benches_core::search::Searcher;
use benches_core::session::Session;
use benches_core::terminal_input::LinkPreview;
use benches_model::action::{Action, PageRow, RowAction};
use benches_model::workspace::{Project, Tab};
use benches_plugin::{Effect, RowIcon};
use benches_widgets::split::Edge;

pub(crate) const SCENE_FIXTURE: &[u8] = b"\x1b[1;32mbenches\x1b[0m fixture\r\n\x1b[31mred\x1b[0m \x1b[42;30m on green \x1b[0m \x1b[7minverse\x1b[0m\r\na != b // c == d ... \x1b[1m!=\x1b[0m \x1b[3m!=\x1b[0m\r\n$ ";
const SCENE_UNICODE: &str = concat!(
    "wide \u{4e16}\u{754c} kana \u{30ab}\u{30bf}\u{30ab}\u{30ca}|\r\n",
    "emoji \u{1F600}\u{1F680} zwj \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467} vs16 \u{2764}\u{FE0F}|\r\n",
    "marks e\u{301}a\u{308} symbols \u{23FA} \u{23BF} \u{2713}|\r\n",
    "\u{250C}\u{2500}\u{252C}\u{2500}\u{2510} \u{256D}\u{2500}\u{256E} \u{2554}\u{2550}\u{2557} \u{2588}\u{2593}\u{2592}\u{2591} \u{2580}\u{2584}\u{258C}\u{2590}\r\n",
    "\u{2502} \u{253C} \u{2502} \u{2570}\u{2500}\u{256F} \u{255A}\u{2550}\u{255D} \u{E0B0}\u{E0B1}\u{E0B2}\u{E0B3}\r\n",
    "\x1b[1mbold\x1b[0m \x1b[3mitalic\x1b[0m \x1b[1;3mboth\x1b[0m \x1b[2mfaint\x1b[0m \x1b[9mstrike\x1b[0m \x1b[53mover\x1b[0m\r\n",
    "\x1b[4msingle\x1b[0m \x1b[4:2mdouble\x1b[0m \x1b[4:3;58;2;255;80;80mcurly\x1b[0m \x1b[4:4mdotted\x1b[0m \x1b[4:5mdashed\x1b[0m\r\n",
    "\x1b[41m\u{1F41F}\x1b[31;43m\u{E0C6}\x1b[30m ~ \x1b[33;42m\u{E0C6}\x1b[32;49m\u{E0C6}\x1b[0m\r\n",
    "\x1b[32m\u{F432}\x1b[0m $ \r\n",
    "\x1b[44;37m \u{E7A8} \x1b[34;42m\u{E0C6}\x1b[30m \u{F418} main \x1b[32;43m\u{E0C6}\x1b[30m \u{F0E7} \x1b[33;49m\u{E0C6}\x1b[0m \u{F07B} \u{F418}x \u{F07B}\u{F418} \u{F07B}\r\n"
);

/// A commit graph as lazygit draws it, then every branch drawing symbol.
const SCENE_COMMIT_GRAPH: &str = concat!(
    "\x1b[32m\u{F5FC}\u{F5D0}\x1b[35m\u{F5D7}\x1b[0m   merge a topic\r\n",
    "\x1b[32m\u{F5D1} \x1b[35m\u{F5FB}\x1b[0m   on the topic\r\n",
    "\x1b[32m\u{F604}\u{F5D0}\x1b[35m\u{F5E8}\u{F5D0}\x1b[36m\u{F5D7}\x1b[0m merge another\r\n",
    "\x1b[32m\u{F5D1} \x1b[35m\u{F5D1} \x1b[36m\u{F5FB}\x1b[0m on another\r\n",
    "\x1b[32m\u{F605}\u{F5D0}\x1b[35m\u{F5E3}\u{F5D0}\x1b[36m\u{F5D9}\x1b[0m where both began\r\n",
    "\x1b[32m\u{F5F9}\x1b[0m     the first\r\n\r\n",
    "\u{F5D0} \u{F5D1} \u{F5D2} \u{F5D3} \u{F5D4} \u{F5D5} \u{F5D6} \u{F5D7} \u{F5D8} \u{F5D9} \u{F5DA} \u{F5DB} \u{F5DC} \u{F5DD} \u{F5DE} \u{F5DF}\r\n",
    "\u{F5E0} \u{F5E1} \u{F5E2} \u{F5E3} \u{F5E4} \u{F5E5} \u{F5E6} \u{F5E7} \u{F5E8} \u{F5E9} \u{F5EA} \u{F5EB} \u{F5EC} \u{F5ED} \u{F5EE} \u{F5EF}\r\n",
    "\u{F5F0} \u{F5F1} \u{F5F2} \u{F5F3} \u{F5F4} \u{F5F5} \u{F5F6} \u{F5F7} \u{F5F8} \u{F5F9} \u{F5FA} \u{F5FB} \u{F5FC} \u{F5FD} \u{F5FE}\r\n",
    "\u{F5FF} \u{F600} \u{F601} \u{F602} \u{F603} \u{F604} \u{F605} \u{F606} \u{F607} \u{F608} \u{F609} \u{F60A} \u{F60B} \u{F60C} \u{F60D}\r\n",
);

/// Icons and pictures that a program registers with the Glyph Protocol: strokes in the text's colour,
/// a mix of that and its own, one and two cells wide, and the ways to fit a cell.
const SCENE_GLYPHS: [&str; 7] = [
    "r;cp=100000;fmt=vg;vb=0,0,24,24;stroke=2,fg:M3 9l9-7 9 7v11a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2zM9 22V12h6v10",
    "r;cp=100001;fmt=vg;vb=0,0,24,24;stroke=2,fg:M6 3v12M18 9a3 3 0 1 0 0-6 3 3 0 0 0 0 6zM6 21a3 3 0 1 0 0-6 3 3 0 0 0 0 6zM18 9a9 9 0 0 1-9 9",
    "r;cp=100002;fmt=vg;width=2;vb=0,0,24,24;stroke=2,fg:M3 9l9-7 9 7v11a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2zM9 22V12h6v10",
    "r;cp=100003;fmt=vg;width=2;vb=0,0,24,24;fill=nonzero,rad(9 8 0 12 12 11 / 0 #fff4a8 / 1 #f5a300):M12 1a11 11 0 1 0 0 22 11 11 0 0 0 0-22z|fill=nonzero,#5b3a00:M8 8a1.5 2 0 1 0 0 4 1.5 2 0 0 0 0-4zM16 8a1.5 2 0 1 0 0 4 1.5 2 0 0 0 0-4z|stroke=1.6,#5b3a00:M7 15q5 5 10 0",
    "r;cp=100004;fmt=vg;width=2;vb=0,0,24,24;fill=nonzero,#d0342c:M2 2h20v20H2z|stroke=3,fg:M7 12l4 4 7-8",
    "r;cp=100005;fmt=vg;vb=0,0,10,10;fit=stretch;fill=evenodd,lin(0 0 10 10 / 0 #3b82f6 / 1 #ec4899):M0 0H10V10H0zM3 3H7V7H3z",
    "r;cp=100006;fmt=vg;vb=0,0,10,10;fit=stretch;clip=1,nonzero:M0 10L10 0V10z|fill=nonzero,lin(0 0 10 0 / 0 fg@0 / 1 fg):M0 0H10V10H0z",
];

fn show_glyphs_scene(state: &mut State) {
    let mut grid = fixture_grid(
        concat!(
            "\u{100000} home  \x1b[32m\u{100001} branch\x1b[0m  \x1b[1;35m\u{100000}\u{100001}\x1b[0m\r\n",
            "\u{100002}  home  \u{100003}  smile  \u{100004}  \x1b[33m\u{100004}  \x1b[36m\u{100004}x\x1b[0m\r\n",
            "\u{100005}\u{100005}\u{100005}\u{100006}\x1b[31m\u{100006}\x1b[44;37m\u{100006}\u{100000}\x1b[0m\r\n",
        )
        .as_bytes(),
    );
    for registration in SCENE_GLYPHS {
        receive(&mut grid.glyphs, registration);
    }
    show_tab(state, Tab::new("shell", Session::fixture(grid)));
}

/// Emoji in each style, which leaves them upright and regular.
const SCENE_EMOJI: &str = concat!(
    "regular \u{1F600}\u{1F680}\u{2764}\u{FE0F}|\r\n",
    "\x1b[1mbold    \u{1F600}\u{1F680}\u{2764}\u{FE0F}|\x1b[0m\r\n",
    "\x1b[3mitalic  \u{1F600}\u{1F680}\u{2764}\u{FE0F}|\x1b[0m\r\n",
    "\x1b[1;3mboth    \u{1F600}\u{1F680}\u{2764}\u{FE0F}|\x1b[0m\r\n",
);

/// The default font's cell at the scale the snapshots render at, so images span whole cells.
const IMAGE_SCENE_CELL: (u32, u32) = (22, 45);
const SCENE_IMAGE_PIXELS: &str =
    "/wAA//8AAP8A/wD/AP8A//8AAP//AAD/AP8A/wD/AP8AAP//AAD//////4D///+AAAD//wAA//////+A////gA==";

/// One 4x4 image in each layer: over the text, under the text, and under backgrounds that
/// cover only some of its cells.
fn image_scene_bytes() -> String {
    let image = |id: u32, z: i32| {
        format!("\x1b_Ga=T,f=32,s=4,v=4,c=5,r=3,i={id},z={z},C=1,q=2;{SCENE_IMAGE_PIXELS}\x1b\\")
    };
    format!(
        "\x1b[2;3H{}\x1b[3;3Habove\x1b[2;13H{}\x1b[3;13Hbelow\x1b[2;26H{}\x1b[3;26H\x1b[44m  \x1b[0m \x1b[44m  \x1b[0m\x1b[9;1H$ ",
        image(1, 0),
        image(2, -1),
        image(3, -1_073_741_825),
    )
}

pub(crate) fn fixture_grid(bytes: &[u8]) -> Grid {
    Grid::from_vt(bytes, 60, 12)
        .unwrap_or_else(|error| Grid::message(&format!("failed to build fixture: {error:#}")))
}

fn searched_grid(bytes: &[u8], query: &str) -> anyhow::Result<Grid> {
    let mut terminal = new_terminal(60, 12)?;
    terminal.vt_write(bytes);
    let mut searcher = Searcher::default();
    searcher.set(&mut terminal, query)?;
    let (highlights, found) = searcher.highlights(&mut terminal, 60)?;
    let mut builder = GridBuilder::new()?;
    builder.set_search(highlights, found);
    builder
        .build(&terminal, 1, Presentation::default())?
        .context("a new terminal should be dirty")
}

/// Twenty lines of history, scrolled to the match the search selected.
fn show_find_scene(state: &mut State) {
    let lines: String = (1..=20)
        .map(|line| {
            format!(
                "build step {line}: {}\r\n",
                if line % 4 == 0 { "error: unused" } else { "ok" }
            )
        })
        .collect();
    let grid = searched_grid(lines.as_bytes(), "error")
        .unwrap_or_else(|error| Grid::message(&format!("failed to build fixture: {error:#}")));
    let tab = Tab::new("shell", Session::fixture(grid));
    let session = tab.session().id();
    show_tab(state, tab);
    state.find.edit = TextEdit::new("error");
    state.find.open = true;
    state.find.session = session;
}

pub(crate) fn fixture_tab(title: &str, bytes: &[u8]) -> Tab {
    Tab::new(title, Session::fixture(fixture_grid(bytes)))
}

/// Rune applies a scene over the state `init` built, so drop the paths that would load and save the user's layout.
fn isolate_scene(state: &mut State) {
    state.started = true;
    state.paths = None;
}

pub(crate) fn show_tab(state: &mut State, tab: Tab) {
    isolate_scene(state);
    state
        .workspace
        .add_project(Project::new("/fixture".into(), vec![tab]));
}

pub(crate) fn show_scene(state: &mut State, bytes: &[u8]) {
    show_tab(state, fixture_tab("shell", bytes));
}

/// History with the scrollbar as it shows just after scrolling, or while `hovered`.
pub(crate) fn scrollback_tab(hovered: bool) -> Tab {
    let lines: String = (1..=40).map(|line| format!("{line}\r\n")).collect();
    let mut grid = fixture_grid(lines.as_bytes());
    if let Some(scrollbar) = &mut grid.scrollbar {
        (scrollbar.opacity, scrollbar.wide) = (1.0, hovered);
    }
    Tab::new("shell", Session::fixture(grid))
}

pub(crate) fn show_workspace_scene(state: &mut State) {
    isolate_scene(state);
    let mut titled = fixture_tab("shell", b"$ ");
    titled.set_program_title("vim ~/dev/benches/src/workspace.rs and a long tail".to_owned());
    let tabs = vec![
        fixture_tab("claude", SCENE_FIXTURE),
        titled,
        fixture_tab("lazygit", b""),
    ];
    state
        .workspace
        .add_project(Project::new("/dev/benches".into(), tabs));
    let tabs = vec![fixture_tab("claude", b""), fixture_tab("shell", b"$ ")];
    state
        .workspace
        .add_project(Project::new("/dev/site".into(), tabs));
    state.workspace.select_project(0);
}

/// More projects, tabs and tray processes than fit in a small window, with the last tab shown.
pub(crate) fn show_crowded_scene(state: &mut State) {
    show_workspace_scene(state);
    add_scene_tray(state);
    for index in 0..12 {
        state
            .workspace
            .add_tab(fixture_tab(&format!("shell {index}"), b"$ "));
        state
            .workspace
            .add_tray(fixture_tab(&format!("watch {index}"), b""));
    }
    for index in 0..12 {
        let root = format!("/dev/project-{index}").into();
        state
            .workspace
            .add_project(Project::new(root, vec![fixture_tab("shell", b"$ ")]));
    }
    state.workspace.select_project(0);
    state.workspace.projects()[0].tabs()[4].session().alert();
    let last = state.workspace.projects()[0].tabs().len() - 1;
    state.workspace.select_tab(last);
}

const SCENE_DEV_SERVER: &[u8] = b"\x1b[1;32m  VITE\x1b[0m ready in 412 ms\r\n\r\n  \x1b[32m\xe2\x9e\x9c\x1b[0m  Local:   \x1b[36mhttp://localhost:5173/\x1b[0m\r\n";

pub(crate) fn add_scene_tray(state: &mut State) {
    let mut failed = fixture_tab("test:watch", b"FAIL src/app.test.ts\r\n");
    failed.exited(ExitStatus::from_raw(1 << 8));
    let mut stopped = fixture_tab("storybook", b"");
    stopped.stop();
    stopped.exited(ExitStatus::default());
    let mut dev = fixture_tab("pnpm dev", SCENE_DEV_SERVER);
    dev.command_finished(true);
    for tab in [dev, failed, stopped] {
        state.workspace.add_tray(tab);
    }
}

/// The first tab beside the other two, one above the other.
pub(crate) fn show_split_scene(state: &mut State) {
    show_workspace_scene(state);
    let tabs = state.workspace.projects()[0].tabs();
    let [first, second, third] = [0, 1, 2].map(|index| tabs[index].session().id());
    state.workspace.split_tab(second, first, Edge::Right);
    state.workspace.split_tab(third, second, Edge::Bottom);
    state.workspace.set_window_focused(true);
}

fn show_tray_scene(state: &mut State) {
    show_workspace_scene(state);
    add_scene_tray(state);
    state.workspace.projects()[0].tabs()[1].session().alert();
    state.workspace.toggle_drawer(0);
}

fn show_progress_scene(state: &mut State) {
    show_workspace_scene(state);
    add_scene_tray(state);
    let progress = |kind, percent| Some(Progress { kind, percent });
    let project = &mut state.workspace.projects_mut()[0];
    project.tabs_mut()[0].set_progress(progress(ProgressKind::Normal, 62));
    project.tabs_mut()[1].set_progress(progress(ProgressKind::Error, 30));
    project.tabs_mut()[2].set_progress(progress(ProgressKind::Indeterminate, 0));
    project.tray_mut()[0].set_progress(progress(ProgressKind::Paused, 80));
    project.tabs_mut()[0].set_program_state(Some(ProgramState::Done), None);
    project.tabs_mut()[1].set_program_state(Some(ProgramState::Error), None);
    project.tabs_mut()[2].set_program_state(Some(ProgramState::Working), None);
    project.tray_mut()[0].set_program_state(Some(ProgramState::Blocked), None);
    project.tabs()[1].session().alert();
}

const SCENE_LAZYGIT: &[u8] = b"\x1b[1mStatus\x1b[0m\r\n\x1b[32m\xe2\x9c\x93\x1b[0m benches -> lazygit-overlay\r\n\r\n\x1b[1mFiles\x1b[0m\r\n\x1b[32m M\x1b[0m src/main.rs\r\n\x1b[32m M\x1b[0m src/workspace.rs\r\n\x1b[31m??\x1b[0m notes.txt\r\n";

fn show_lazygit_scene(state: &mut State) {
    show_workspace_scene(state);
    state
        .workspace
        .show_overlay(Some(fixture_tab("git", SCENE_LAZYGIT)));
}

fn show_waiting_scene(state: &mut State) {
    show_workspace_scene(state);
    for tab in &mut state.workspace.projects_mut()[0].tabs_mut()[1..] {
        tab.set_program_state(Some(ProgramState::Blocked), None);
    }
}

type Scene = (&'static str, fn(&mut State));

pub(crate) const SCENES: &[Scene] = &[
    ("fixture", |state| show_scene(state, SCENE_FIXTURE)),
    ("unicode", |state| {
        show_scene(state, SCENE_UNICODE.as_bytes())
    }),
    ("emoji", |state| show_scene(state, SCENE_EMOJI.as_bytes())),
    ("glyphs", show_glyphs_scene),
    ("commit-graph", |state| {
        show_scene(state, SCENE_COMMIT_GRAPH.as_bytes())
    }),
    ("images", |state| {
        show_tab(
            state,
            Tab::new(
                "shell",
                Session::fixture(
                    Grid::from_vt_with_cells(
                        image_scene_bytes().as_bytes(),
                        60,
                        12,
                        IMAGE_SCENE_CELL,
                    )
                    .unwrap_or_else(|error| {
                        Grid::message(&format!("failed to build fixture: {error:#}"))
                    }),
                ),
            ),
        )
    }),
    ("scrollback", |state| show_tab(state, scrollback_tab(false))),
    ("scrollback-hover", |state| {
        show_tab(state, scrollback_tab(true))
    }),
    ("find", show_find_scene),
    ("link-preview", |state| {
        show_scene(state, b"See the \x1b[4:2mrelease notes\x1b[0m.\r\n$ ");
        if let Some(session) = state.workspace.active_session() {
            session.set_link_preview(Some(LinkPreview {
                label: "https://github.com/garthdw/benches/releases".to_owned(),
                near_bottom: false,
            }));
        }
    }),
    ("workspace", show_workspace_scene),
    ("waiting", show_waiting_scene),
    ("palette", |state| {
        show_workspace_scene(state);
        state.palette.edit = TextEdit::new("lz");
        state.palette.open = true;
    }),
    ("palette-commands", |state| {
        show_workspace_scene(state);
        state.palette.edit = TextEdit::new("zoom");
        state.palette.open = true;
    }),
    ("palette-jump", |state| {
        show_workspace_scene(state);
        state.config.working_directory = PathBuf::from("/Users/me/dev");
        state.palette.edit = TextEdit::new("site");
        state.palette.folders.query = Some("site".to_owned());
        state.palette.folders.found = Some(vec![PathBuf::from("/Users/me/dev/own/site")]);
        state.palette.open = true;
    }),
    ("palette-history", |state| {
        show_workspace_scene(state);
        state.palette.edit = TextEdit::new("!git");
        state.palette.open = true;
        state.palette.history = [
            "git status",
            "git stash pop",
            "for branch in $(git branch --format='%(refname:short)'); do\ngit log -1 $branch\ndone",
            "ls",
            "git push",
        ]
        .map(str::to_owned)
        .into();
    }),
    ("palette-error", |state| {
        show_workspace_scene(state);
        add_scene_tray(state);
        state.palette.edit = TextEdit::new("site");
        state.palette.open = true;
        state.palette.error = Some("✗ Branch site already exists".to_owned());
    }),
    ("no-worktrees", |state| {
        show_workspace_scene(state);
        state.palette.open = true;
        state.palette.page = Some(Page::loaded(Vec::new()));
        state.palette.error = Some("No worktrees found in ~/dev/site".to_owned());
    }),
    ("plugin-page", |state| {
        show_workspace_scene(state);
        state.palette.edit = TextEdit::new("dep");
        state.palette.open = true;
        let row = |label: &str, detail: Option<&str>, keywords: &[&str]| PageRow {
            label: label.to_owned(),
            detail: detail.map(str::to_owned),
            keywords: keywords.iter().map(|&word| word.to_owned()).collect(),
            action: Action::Run(label.to_owned()),
            alternative: None,
        };
        state.palette.page = Some(Page::loaded(vec![
            row("deploy", Some("production · 2m ago"), &[]),
            row("staging", Some("dependabot bump"), &[]),
            row("rollback", None, &["deploy"]),
            row("main", Some("~/dev/site"), &[]),
        ]));
    }),
    ("worktrees", |state| {
        show_workspace_scene(state);
        state.palette.edit = TextEdit::new("site");
        state.palette.open = true;
        // As the worktrunk plugin answers.
        let row = |branch: &str, path: &str| {
            let label = format!("{branch}  {path}");
            let path = PathBuf::from(path);
            PageRow {
                label: label.clone(),
                detail: None,
                keywords: Vec::new(),
                alternative: Some(RowAction {
                    hint: "move this project here".to_owned(),
                    action: Action::Effects {
                        label: label.clone(),
                        icon: Some(RowIcon::Branch),
                        effects: vec![Effect::MoveProject { path: path.clone() }],
                    },
                }),
                action: Action::Effects {
                    label,
                    icon: Some(RowIcon::Branch),
                    effects: vec![Effect::OpenProject { path }],
                },
            }
        };
        state.palette.page = Some(Page::loaded(vec![
            row("main", "/Users/me/dev/site"),
            row("redesign", "/Users/me/dev/site.redesign"),
        ]));
    }),
    ("crowded", show_crowded_scene),
    ("split", show_split_scene),
    ("tray", show_tray_scene),
    ("progress", show_progress_scene),
    ("lazygit", show_lazygit_scene),
    ("confirm-stack", |state| {
        show_workspace_scene(state);
        let session = state.session().map_or(0, Session::id);
        state.confirms.push(Confirm::Paste {
            session,
            text: "rm -rf x\n".to_owned(),
        });
        state.confirms.push(Confirm::Close {
            session,
            program: Some("vim".to_owned()),
        });
    }),
    ("quit-confirm", |state| {
        show_workspace_scene(state);
        for tab in state.workspace.all_tabs_mut() {
            let title = tab.title().to_owned();
            tab.set_command(Some(&title));
        }
        for name in ["pnpm dev", "cargo watch"] {
            let mut tab = fixture_tab(name, b"");
            tab.set_command(Some(name));
            state.workspace.add_tray(tab);
        }
        let running = state.workspace.running_names();
        state.confirms.push(Confirm::Quit { running });
    }),
    ("secure-input", |state| {
        let mut grid = fixture_grid(b"[sudo] password for me: ");
        grid.password_input = true;
        show_tab(state, Tab::new("shell", Session::fixture(grid)));
        state.workspace.set_window_focused(true);
    }),
    ("clipboard-read", |state| {
        show_workspace_scene(state);
        let session = state.session().map_or(0, Session::id);
        state.confirms.push(Confirm::ClipboardRead {
            session,
            read: ClipboardRequest::Osc52 {
                location: ClipboardLocation::Standard,
                terminator: Terminator::StringTerminator,
            },
        });
    }),
    ("config-error", |state| {
        show_workspace_scene(state);
        state.config_error = toml::from_str::<toml::Table>("shel = \"/bin/zsh\"\nfont = [")
            .err()
            .map(|error| format!("parse config.toml: {error}"));
    }),
    ("config-reloaded", |state| {
        show_workspace_scene(state);
        state.reload_toast = ReloadToast::Shown {
            until: f64::INFINITY,
        };
    }),
    ("full-disk-access", |state| {
        show_workspace_scene(state);
        state.full_disk_access = Some(benches_platform::Link::Url(
            "x-apple.systempreferences:".to_owned(),
        ));
    }),
    ("empty", isolate_scene),
    ("collapsed", |state| {
        show_workspace_scene(state);
        state.sidebar_hidden = true;
    }),
];

#[cfg(test)]
mod tests {
    use super::*;
    use benches_core::config;

    #[test]
    fn scenes_read_and_write_no_files() {
        for (name, scene) in SCENES {
            let mut state = State {
                paths: config::Paths::from_env(),
                ..State::default()
            };
            scene(&mut state);
            assert!(state.started && state.paths.is_none(), "{name}");
        }
    }
}
