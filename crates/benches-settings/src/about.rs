//! The About page: Benches' version, where to read more, and the licenses of it and of what's in it.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use benches_core::LogErr;
use benches_platform::Link;
use benches_widgets::ui::{danger, pill, reactive};
use rune::{El, Image, ImageCache, col, el, icon, row, spacer, text};
use serde::Deserialize;

use super::{Look, Settings, caption, card, title};

const ICON_SIZE: f32 = 64.0;
const LINKS: [(&str, &str); 3] = [
    ("Documentation", "https://docs.dewet.dev/benches/"),
    ("Source", "https://github.com/garthdw/benches"),
    ("Releases", "https://github.com/garthdw/benches/releases"),
];
const OWN_LICENSES: [(&str, &str); 2] = [
    ("MIT License", include_str!("../../../LICENSE-MIT")),
    (
        "Apache License 2.0",
        include_str!("../../../LICENSE-APACHE"),
    ),
];

/// What `scripts/licenses` writes.
#[derive(Deserialize)]
pub(super) struct Licenses {
    texts: Vec<String>,
    components: Vec<Component>,
}

/// Something in Benches that others made.
#[derive(Deserialize)]
struct Component {
    name: String,
    version: Option<String>,
    source: String,
    note: Option<String>,
    licenses: Vec<String>,
    /// Indices in `Licenses::texts`.
    texts: Vec<usize>,
}

#[derive(Default)]
pub(super) struct About {
    /// Read when the page first shows, as few visits to the settings need it.
    licenses: Option<Result<Licenses>>,
    icon: Option<Image>,
    /// The rows that show their license, by key.
    expanded: HashSet<String>,
}

impl About {
    pub(super) fn load(&mut self) {
        self.icon.get_or_insert_with(|| {
            let png: &[u8] = include_bytes!("../../../assets/benches.png");
            let icon = ImageCache::new(Arc::new(|| {})).load(png);
            // It's small enough to decode before the page shows.
            icon.wait().log_err("read the icon");
            icon
        });
        self.licenses.get_or_insert_with(|| {
            let exe = std::env::current_exe().context("find the app")?;
            let file = benches_platform::dirs::licenses_file(&exe).context("find the licenses")?;
            read(&file)
        });
    }

    fn toggle(&mut self, key: &str) {
        if !self.expanded.remove(key) {
            self.expanded.insert(key.to_owned());
        }
    }
}

fn read(file: &Path) -> Result<Licenses> {
    let text = std::fs::read_to_string(file).with_context(|| format!("read {}", file.display()))?;
    serde_json::from_str(&text).with_context(|| format!("read {}", file.display()))
}

pub(super) fn page(state: &Settings, look: &Look) -> Vec<El> {
    let own = OWN_LICENSES
        .iter()
        .map(|(name, license)| {
            let key = format!("license-{name}");
            disclosure(state, look, key, name, None, || {
                vec![license_text(look, license)]
            })
        })
        .collect();
    let third_party = match &state.about.licenses {
        Some(Ok(licenses)) => (licenses.components.iter())
            .map(|component| component_row(state, look, licenses, component))
            .collect(),
        Some(Err(error)) => vec![message(look, format!("{error:#}")).color(danger())],
        None => Vec::new(),
    };
    vec![
        header(state, look),
        card(look, "Benches is under either of these licenses", own),
        card(look, "Third-party software", third_party),
    ]
}

fn header(state: &Settings, look: &Look) -> El {
    let theme = &look.theme;
    let version = concat!("Version ", env!("CARGO_PKG_VERSION"));
    let links = LINKS.map(|(label, url)| link(look, format!("link-{label}"), label, url));
    row()
        .key("about")
        .gap(14.0)
        .items_center()
        .children(
            (state.about.icon.as_ref())
                .map(|icon| el().w(ICON_SIZE).h(ICON_SIZE).pixels(icon.pixels())),
        )
        .child(
            col()
                .gap(2.0)
                .child(
                    text("Benches")
                        .font(look.kit.ty.body_medium)
                        .color(theme.text),
                )
                .child(
                    text(version)
                        .font(look.kit.ty.caption())
                        .color(theme.text_secondary)
                        .selectable(true),
                )
                .child(row().gap(6.0).pt(4.0).children(links)),
        )
}

fn link(look: &Look, key: String, label: &str, url: &str) -> El {
    let url = url.to_owned();
    pill(&look.theme, key, label, false, None)
        .border(1.0, look.theme.card_border)
        .help(url.clone())
        .on_press(move |_: &mut Settings| {
            let link = Link::Url(url.clone());
            std::thread::spawn(move || benches_platform::open(&link).log_err("open a link"));
        })
}

fn component_row(state: &Settings, look: &Look, licenses: &Licenses, component: &Component) -> El {
    let version = component.version.as_deref();
    let name = match version {
        Some(version) => format!("{} {version}", component.name),
        None => component.name.clone(),
    };
    let key = format!("license-{name}");
    let source = format!("source-{name}");
    let names = component.licenses.join(", ");
    disclosure(state, look, key, &name, Some(&names), || {
        let note = component.note.clone().map(|note| message(look, note));
        let texts = component.texts.iter();
        let texts = texts.filter_map(|index| licenses.texts.get(*index));
        note.into_iter()
            .chain([row()
                .px(12.0)
                .child(link(look, source, "Source", &component.source))])
            .chain(texts.map(|license| license_text(look, license)))
            .collect()
    })
}

/// A row that shows what `content` makes under it once clicked.
fn disclosure(
    state: &Settings,
    look: &Look,
    key: String,
    label: &str,
    detail: Option<&str>,
    content: impl FnOnce() -> Vec<El>,
) -> El {
    let open = state.about.expanded.contains(&key);
    let content = open.then(|| {
        col()
            .key(format!("text-{key}"))
            .w_full()
            .pt(4.0)
            .pb(12.0)
            .gap(10.0)
            .children(content())
    });
    let glyphs = &look.kit.glyph;
    let arrow = if open {
        glyphs.chevron_down
    } else {
        glyphs.caret_right
    };
    let header = reactive(&look.theme, row())
        .key(key.clone())
        .role("button")
        .label(label.to_owned())
        .expanded(open)
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .radius(8.0)
        .items_center()
        .child(icon(arrow, 12.0).color(look.theme.text_secondary))
        .child(title(look, label))
        .child(spacer())
        .children(detail.map(|detail| caption(look, detail)))
        .on_press(move |state: &mut Settings| state.about.toggle(&key));
    col().w_full().child(header).children(content)
}

fn message(look: &Look, message: String) -> El {
    text(message)
        .font(look.kit.ty.caption())
        .color(look.theme.text_secondary)
        .wrap()
        .w_full()
        .px(14.0)
        .py(4.0)
}

fn license_text(look: &Look, license: &str) -> El {
    text(license.trim_matches('\n').to_owned())
        .font(look.kit.ty.caption().mono())
        .color(look.theme.text_secondary)
        .wrap()
        .w_full()
        .px(14.0)
        .selectable(true)
}

/// Made up, to show the page without the file that `scripts/licenses` writes.
pub(super) fn example() -> About {
    let component = |name: &str, version: Option<&str>, note: Option<&str>| Component {
        name: name.to_owned(),
        version: version.map(str::to_owned),
        source: format!("https://example.com/{name}"),
        note: note.map(str::to_owned),
        licenses: vec!["MIT".to_owned()],
        texts: vec![0],
    };
    let mut about = About {
        icon: None,
        licenses: Some(Ok(Licenses {
            texts: vec![OWN_LICENSES[0].1.to_owned()],
            components: vec![
                component("anyhow", Some("1.0.105"), None),
                component("Ghostty", None, Some("Built into Benches")),
                component("toml", Some("1.2.3"), None),
            ],
        })),
        expanded: HashSet::from(["license-Ghostty".to_owned()]),
    };
    about.load();
    about
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn licenses_are_read_from_the_file_that_the_script_writes() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("licenses.json");
        assert!(read(&file).is_err());
        let text = r#"{"texts": ["Do as you like."], "components": [{"name": "tool",
            "version": null, "source": "https://example.com", "note": null,
            "licenses": ["MIT"], "texts": [0]}]}"#;
        std::fs::write(&file, text).unwrap();
        let licenses = read(&file).unwrap();
        assert_eq!(licenses.components[0].name, "tool");
        assert_eq!(licenses.texts, ["Do as you like."]);
    }
}
