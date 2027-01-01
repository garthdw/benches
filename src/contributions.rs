//! Finding plugins, and the command centre rows that their manifests offer.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use benches_core::config::{Config, Paths};
use benches_core::plugins::{self, Plugin};
use benches_plugin::{Effect, Filter, Subject, SubjectKind, When};

use crate::action::{Action, PluginCall, QueryRows, RowAction, rank_page};
use crate::dock::panels_of;
use crate::workspace::Workspace;

/// The folders plugins are found in: the bundled ones, then the user's.
pub(crate) fn plugin_dirs(paths: &Paths) -> Vec<PathBuf> {
    let bundled = std::env::current_exe()
        .ok()
        .and_then(|exe| benches_platform::dirs::bundled_plugins_dir(&exe));
    // A debug build isn't bundled, so it takes the source tree's plugins, whose executables
    // `cargo build` leaves beside its own. Tests load only the plugins they ask for.
    let source = (cfg!(debug_assertions) && !cfg!(test))
        .then(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins"));
    bundled
        .into_iter()
        .chain(source)
        .chain([paths.plugins()])
        .collect()
}

/// The plugins in `dirs` that `config` leaves on, with its settings for them, and why any plugin
/// or setting was left out, which is logged.
pub(crate) fn find_plugins(dirs: &[PathBuf], config: &Config) -> (Vec<Plugin>, Vec<String>) {
    let (mut found, errors) = plugins::discover(dirs, &config.disabled_plugins);
    let mut errors: Vec<String> = errors.iter().map(|error| format!("{error:#}")).collect();
    for plugin in &mut found {
        if let Some(settings) = config.plugin_settings.get(plugin.name()) {
            errors.extend(plugin.configure(settings));
        }
    }
    for error in &errors {
        eprintln!("benches: plugin: {error}");
    }
    (found, errors)
}

/// The window the command centre is open in, which decides the contributions it offers.
#[derive(Clone, Copy)]
pub(crate) struct Here<'a> {
    pub(crate) workspace: &'a Workspace,
    pub(crate) torn_off: bool,
    pub(crate) files: &'a ProjectFiles,
}

impl Here<'_> {
    /// Whether a contribution with these conditions is offered.
    fn holds(&self, when: Option<When>, files: &[String]) -> bool {
        let when = match when {
            None => true,
            Some(When::Project) => self.workspace.project().is_some(),
            Some(When::TornOff) => self.torn_off,
            Some(When::NotTornOff) => !self.torn_off,
            Some(When::SeveralProjects) => self.workspace.projects.len() > 1,
        };
        when && (files.is_empty()
            || (self.workspace.project())
                .is_some_and(|project| self.files.holds_any(&project.root, files)))
    }
}

/// Which files the command centre found in project roots, for contributions' `files`. Rows are
/// built on every frame, so each path is looked for once, until the command centre next opens.
#[derive(Default)]
pub(crate) struct ProjectFiles(RefCell<HashMap<PathBuf, bool>>);

impl ProjectFiles {
    fn holds_any(&self, root: &Path, names: &[String]) -> bool {
        let mut found = self.0.borrow_mut();
        names.iter().any(|name| {
            let path = root.join(name);
            *found.entry(path).or_insert_with_key(|path| path.exists())
        })
    }

    pub(crate) fn forget(&mut self) {
        self.0.get_mut().clear();
    }
}

/// The rows of the prefixes `query` starts with, a dynamic prefix's replaced by the rows its
/// plugin `answered` its call with, once it has.
pub(crate) fn prefix_actions(
    query: &str,
    answered: Option<(&PluginCall, &QueryRows)>,
    plugins: &[Plugin],
    here: Here,
) -> Vec<Action> {
    let rows = prefix_rows(query, plugins, here).into_iter();
    rows.flat_map(|(dynamic, action)| match (answered, &action) {
        (Some((answered, found)), Action::Plugin(call))
            if dynamic && found.filter == Filter::Host && answered.same_contribution(call) =>
        {
            let arg = call.arg.as_deref().unwrap_or_default();
            rank_page(&found.rows, arg)
                .into_iter()
                .map(|visible| Action::PrefixRow(Box::new(visible.row.clone()), arg.to_owned()))
                .collect()
        }
        (Some((answered, found)), Action::Plugin(call))
            if dynamic && !found.rows.is_empty() && answered == call =>
        {
            let arg = call.arg.as_deref().unwrap_or_default();
            found
                .rows
                .iter()
                .map(|row| Action::PrefixRow(Box::new(row.clone()), arg.to_owned()))
                .collect()
        }
        _ => vec![action],
    })
    .collect()
}

/// The first dynamic prefix `query` starts with, whose plugin is asked for rows to replace it.
pub(crate) fn dynamic_prefix(query: &str, plugins: &[Plugin], here: Here) -> Option<PluginCall> {
    let mut rows = prefix_rows(query, plugins, here).into_iter();
    rows.find_map(|(dynamic, action)| match action {
        Action::Plugin(call) if dynamic => Some(call),
        _ => None,
    })
}

/// The rows of the prefixes `query` starts with, each with whether it is dynamic. The manifest
/// check keeps a prefix with `tray`, which needs no plugin, from being dynamic.
fn prefix_rows(query: &str, plugins: &[Plugin], here: Here) -> Vec<(bool, Action)> {
    let project = (here.workspace.project()).map_or("", |project| &project.name);
    let mut rows = Vec::new();
    for plugin in plugins {
        for (prefix, arg) in plugin.prefixes(query) {
            if !here.holds(prefix.when, &prefix.files) {
                continue;
            }
            let template = match &prefix.label_with_arg {
                Some(template) if !arg.is_empty() => template,
                _ => &prefix.label,
            };
            let label = fill_in(template, &[("{arg}", arg), ("{project.name}", project)]);
            let action = match &prefix.tray {
                Some(tray) => {
                    let command = fill_in(tray, &[("{arg}", arg)]);
                    Action::Prefix {
                        label,
                        icon: prefix.icon,
                        effects: vec![Effect::OpenTray { command, cwd: None }],
                    }
                }
                None => Action::Plugin(PluginCall {
                    icon: prefix.icon,
                    arg: Some(arg.to_owned()),
                    ..PluginCall::new(
                        plugin,
                        &prefix.id,
                        label,
                        &prefix.busy,
                        &prefix.loading,
                        prefix.timeout.as_deref(),
                    )
                }),
            };
            rows.push((prefix.dynamic, action));
        }
    }
    rows
}

/// `template` with each placeholder replaced by its value, in one pass, so that a value such as
/// what is typed is never read as a placeholder itself.
pub(crate) fn fill_in(template: &str, values: &[(&str, &str)]) -> String {
    let mut filled = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        filled.push_str(&rest[..start]);
        rest = &rest[start..];
        let placeholder = values
            .iter()
            .find_map(|(name, value)| Some((rest.strip_prefix(name)?, *value)));
        match placeholder {
            Some((after, value)) => {
                filled.push_str(value);
                rest = after;
            }
            None => {
                filled.push('{');
                rest = &rest[1..];
            }
        }
    }
    filled.push_str(rest);
    filled
}

/// The id `[keys]` takes for a plugin's command.
pub(crate) fn command_id(plugin: &Plugin, command: &benches_plugin::CommandContribution) -> String {
    format!("{}:{}", plugin.name(), command.id)
}

/// The plugin commands offered here, each with its id.
pub(crate) fn command_actions(plugins: &[Plugin], here: Here) -> Vec<(String, Action)> {
    let mut actions = Vec::new();
    for plugin in plugins {
        for command in &plugin.manifest.commands {
            if !here.holds(command.when, &command.files) {
                continue;
            }
            let label = command.label.clone();
            // The manifest check leaves exactly one of `invoke` and `fill`.
            let action = match &command.invoke {
                Some(invoke) => Action::Plugin(PluginCall {
                    icon: command.icon,
                    ..PluginCall::new(
                        plugin,
                        invoke,
                        label,
                        &command.busy,
                        &command.loading,
                        command.timeout.as_deref(),
                    )
                }),
                None => {
                    let text = command.fill.clone().unwrap_or_default();
                    Action::Effects {
                        label,
                        icon: command.icon,
                        effects: vec![Effect::Fill { text }],
                    }
                }
            };
            actions.push((command_id(plugin, command), action));
        }
    }
    actions
}

/// The commands toggling the plugins' panels that are offered here.
pub(crate) fn panel_actions(plugins: &[Plugin], here: Here) -> Vec<Action> {
    (plugins.iter())
        .flat_map(|plugin| (plugin.manifest.panels.iter()).zip(panels_of(plugin)))
        .filter(|(panel, _)| here.holds(panel.when, &panel.files))
        .map(|(_, toggle)| Action::Panel(toggle))
        .collect()
}

/// The first plugin's row action on `subject`, which goes before the built-in one.
pub(crate) fn row_action(plugins: &[Plugin], subject: &Subject) -> Option<RowAction> {
    let kind = match subject {
        Subject::Folder { .. } => SubjectKind::Folder,
    };
    plugins.iter().find_map(|plugin| {
        let action = plugin
            .manifest
            .row_actions
            .iter()
            .find(|action| action.subject == kind)?;
        Some(RowAction {
            hint: action.hint.clone(),
            action: Action::Plugin(PluginCall {
                subject: Some(subject.clone()),
                ..PluginCall::new(
                    plugin,
                    &action.id,
                    action.hint.clone(),
                    &action.busy,
                    &action.loading,
                    action.timeout.as_deref(),
                )
            }),
        })
    })
}

impl Action {
    /// A plugin's row action on this row's subject, or a dynamic prefix row's `alt`.
    pub(crate) fn row_action(&self, plugins: &[Plugin]) -> Option<RowAction> {
        match self {
            Action::Jump(root) => row_action(plugins, &Subject::Folder { path: root.clone() }),
            Action::PrefixRow(row, _) => row.alternative.clone(),
            _ => None,
        }
    }
}
