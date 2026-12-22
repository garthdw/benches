//! Changes one setting in config.toml's text, keeping the rest as the user wrote it: a setting
//! is uncommented where `config init` put it, and one taken away is commented out again.

use std::ops::Range;

use anyhow::{Context, Result, bail, ensure};
use toml::{Table, Value};
use toml_edit::{Document, DocumentMut, Item, Key, TableLike};

/// `text` with `key` in the table at `path`, empty for the top level, set to `value`, or taken
/// away without one.
pub(crate) fn set(text: &str, path: &[&str], key: &str, value: Option<&Value>) -> Result<String> {
    let mut wanted: Table = text.parse().context("parse config.toml")?;
    set_in(&mut wanted, path, key, value)?;
    let wanted = without_empty_tables(wanted);
    let matches = |edited: &str| {
        (edited.parse::<Table>()).is_ok_and(|table| without_empty_tables(table) == wanted)
    };
    if let Some(edited) = in_place(text, path, key, value).filter(|edited| matches(edited)) {
        return Ok(edited);
    }
    // A table written inline or with dotted keys has no lines of its own to change.
    let edited = through_document(text, path, key, value)?;
    ensure!(matches(&edited), "config.toml: can't change `{key}`");
    Ok(edited)
}

fn set_in(table: &mut Table, path: &[&str], key: &str, value: Option<&Value>) -> Result<()> {
    let mut table = table;
    for part in path {
        if value.is_none() && !table.contains_key(*part) {
            return Ok(());
        }
        table = table
            .entry(*part)
            .or_insert_with(|| Value::Table(Table::new()))
            .as_table_mut()
            .with_context(|| format!("config.toml: `{part}` isn't a table"))?;
    }
    match value {
        Some(value) => table.insert(key.to_owned(), value.clone()),
        None => table.remove(key),
    };
    Ok(())
}

fn without_empty_tables(table: Table) -> Table {
    table
        .into_iter()
        .filter_map(|(key, value)| match value {
            Value::Table(inner) => {
                let inner = without_empty_tables(inner);
                (!inner.is_empty()).then_some((key, Value::Table(inner)))
            }
            value => Some((key, value)),
        })
        .collect()
}

/// `text` changed only on the setting's own lines; `None` when its table has no header to find
/// them under.
fn in_place(text: &str, path: &[&str], key: &str, value: Option<&Value>) -> Option<String> {
    let document = Document::parse(text).ok()?;
    let table = path.iter().try_fold(document.as_table(), |table, part| {
        table.get(part)?.as_table()
    });
    let mut edited = text.to_owned();
    if let Some((written_key, written)) = table.and_then(|table| table.get_key_value(key)) {
        let written = written.span()?;
        let start = line_start(text, written_key.span()?.start);
        match value {
            Some(value) => edited.replace_range(written, &value.to_string()),
            None if text[start..written.end].contains('\n') => {
                edited.replace_range(start..line_end(text, written.end), "");
            }
            None => edited.insert_str(start + indent(&text[start..]).len(), "# "),
        }
        return Some(edited);
    }
    let Some(value) = value else {
        return Some(edited);
    };
    let setting = format!("{} = {value}", Key::new(key));
    match region(text, &document, path) {
        Some(region) => match commented(text, region.clone(), key) {
            Some(line) => {
                let indent = indent(&text[line.start..]);
                edited.replace_range(line, &format!("{indent}{setting}"));
            }
            None => {
                let unended =
                    !text[..region.start].is_empty() && !text[..region.start].ends_with('\n');
                let newline = if unended { "\n" } else { "" };
                edited.insert_str(region.start, &format!("{newline}{setting}\n"));
            }
        },
        None if table.is_some() => return None,
        None => {
            let header: Vec<String> = (path.iter())
                .map(|part| Key::new(*part).to_string())
                .collect();
            let gap = match edited.as_str() {
                "" => "",
                ended if ended.ends_with('\n') => "\n",
                _ => "\n\n",
            };
            edited.push_str(&format!("{gap}[{}]\n{setting}\n", header.join(".")));
        }
    }
    Some(edited)
}

/// Where the lines with table headers start, each with its path unless it's of a `[[list]]`, in
/// the file's order.
fn headers(text: &str, table: &toml_edit::Table) -> Vec<(usize, Option<Vec<String>>)> {
    fn collect(
        table: &toml_edit::Table,
        path: &mut Vec<String>,
        found: &mut Vec<(usize, Option<Vec<String>>)>,
    ) {
        for (name, item) in table {
            path.push(name.to_owned());
            match item {
                Item::Table(inner) => {
                    let own = !inner.is_implicit() && !inner.is_dotted();
                    if let Some(span) = inner.span().filter(|_| own) {
                        found.push((span.start, Some(path.clone())));
                    }
                    collect(inner, path, found);
                }
                Item::ArrayOfTables(tables) => {
                    for inner in tables {
                        found.extend(inner.span().map(|span| (span.start, None)));
                        collect(inner, path, found);
                    }
                }
                Item::None | Item::Value(_) => {}
            }
            path.pop();
        }
    }
    let mut found = Vec::new();
    collect(table, &mut Vec::new(), &mut found);
    for (start, _) in &mut found {
        *start = line_start(text, *start);
    }
    found.sort();
    found
}

/// The lines of the table at `path`, from under its header to the next one. The top level's
/// start below a `#:schema` line, which editors read only as the first.
fn region(text: &str, document: &Document<&str>, path: &[&str]) -> Option<Range<usize>> {
    let headers = headers(text, document.as_table());
    let start = if path.is_empty() {
        if text.starts_with("#:") {
            line_end(text, 0)
        } else {
            0
        }
    } else {
        let (header, _) = (headers.iter())
            .find(|(_, header)| header.as_ref().is_some_and(|header| header == path))?;
        line_end(text, *header)
    };
    let end = (headers.iter())
        .map(|(header, _)| *header)
        .find(|header| *header >= start)
        .unwrap_or(text.len());
    Some(start..end)
}

/// The line in `region` that gives the setting commented out, as `# key = …`.
fn commented(text: &str, region: Range<usize>, key: &str) -> Option<Range<usize>> {
    let mut start = region.start;
    for line in text[region].split_inclusive('\n') {
        let setting = (line.trim_start().strip_prefix('#'))
            .and_then(|setting| setting.trim_start().strip_prefix(key));
        if setting.is_some_and(|rest| rest.trim_start().starts_with('=')) {
            return Some(start..start + line.trim_end_matches(['\r', '\n']).len());
        }
        start += line.len();
    }
    None
}

fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |newline| newline + 1)
}

/// Where the line after the one at `at` starts.
fn line_end(text: &str, at: usize) -> usize {
    (text[at..].find('\n')).map_or(text.len(), |newline| at + newline + 1)
}

fn indent(line: &str) -> &str {
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

fn through_document(text: &str, path: &[&str], key: &str, value: Option<&Value>) -> Result<String> {
    let mut document: DocumentMut = text.parse().context("parse config.toml")?;
    let mut table: &mut dyn TableLike = document.as_table_mut();
    for part in path {
        table = table
            .entry(part)
            .or_insert_with(|| Item::Table(toml_edit::Table::new()))
            .as_table_like_mut()
            .with_context(|| format!("config.toml: `{part}` isn't a table"))?;
    }
    match value {
        Some(value) => {
            let Ok(value) = value.to_string().parse::<toml_edit::Value>() else {
                bail!("config.toml: can't write `{key}`");
            };
            table.insert(key, Item::Value(value));
        }
        None => {
            table.remove(key);
        }
    }
    Ok(document.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: &str) -> Option<Value> {
        Some(Value::from(value))
    }

    fn edited(file: &str, path: &[&str], key: &str, value: Option<Value>) -> String {
        set(file, path, key, value.as_ref()).unwrap()
    }

    #[test]
    fn a_change_uncomments_the_settings_line_and_taking_it_away_comments_it_again() {
        let file = "#:schema x\n# The shell.\n# shell = \"/bin/sh\"\n\n[font]\n  # size = 18.0\n\n[[tabs]]\n# size = 1\n";
        let changed = edited(file, &["font"], "size", Some(Value::from(12)));
        assert_eq!(changed, file.replace("# size = 18.0", "size = 12"));
        assert_eq!(
            edited(&changed, &["font"], "size", None),
            file.replace("18.0", "12")
        );
        assert_eq!(
            edited(file, &[], "shell", text("/bin/zsh")),
            file.replace("# shell = \"/bin/sh\"", "shell = \"/bin/zsh\"")
        );
    }

    #[test]
    fn a_setting_already_set_changes_in_place_keeping_its_comment() {
        let file = "theme  = \"dusk\" # mine\nshell = \"/bin/sh\"\n";
        assert_eq!(
            edited(file, &[], "theme", text("dawn")),
            "theme  = \"dawn\" # mine\nshell = \"/bin/sh\"\n"
        );
        assert_eq!(edited(file, &[], "theme", None), format!("# {file}"));
    }

    #[test]
    fn a_setting_with_no_line_goes_in_its_table_or_a_new_one() {
        let file =
            "#:schema x\ntheme = \"dusk\"\n[keys]\nfind = \"mod+y\"\n[[tabs]]\ntitle = \"shell\"";
        assert_eq!(
            edited(file, &[], "shell", text("/bin/sh")),
            file.replace("x\n", "x\nshell = \"/bin/sh\"\n")
        );
        assert_eq!(
            edited(file, &["keys"], "worktrunk:open", text("mod+o")),
            file.replace("[keys]\n", "[keys]\n\"worktrunk:open\" = \"mod+o\"\n")
        );
        assert_eq!(
            edited(
                file,
                &["plugins", "my plugin"],
                "enabled",
                Some(Value::from(false))
            ),
            format!("{file}\n\n[plugins.\"my plugin\"]\nenabled = false\n")
        );
        assert_eq!(edited(file, &["plugins", "x"], "enabled", None), file);
        assert_eq!(
            edited("#:schema x", &[], "shell", text("/bin/sh")),
            "#:schema x\nshell = \"/bin/sh\"\n"
        );
        assert_eq!(
            edited("[keys]", &["keys"], "find", text("")),
            "[keys]\nfind = \"\"\n"
        );
        assert_eq!(
            edited("", &["keys"], "find", text("")),
            "[keys]\nfind = \"\"\n"
        );
    }

    #[test]
    fn a_value_over_several_lines_goes_with_all_of_them() {
        let file = "[font]\nfeatures = [\n  \"-calt\",\n  \"ss01\",\n]\nsize = 12\n";
        assert_eq!(
            edited(file, &["font"], "features", None),
            "[font]\nsize = 12\n"
        );
        assert_eq!(
            edited(file, &["font"], "features", Some(Value::Array(Vec::new()))),
            "[font]\nfeatures = []\nsize = 12\n"
        );
    }

    #[test]
    fn inline_and_dotted_tables_change_too() {
        let set_size = |file: &str| edited(file, &["font"], "size", Some(Value::from(12)));
        for file in ["font = { family = \"A\" }\n", "font.family = \"A\"\n"] {
            let table: Table = set_size(file).parse().unwrap();
            assert_eq!(table["font"]["size"], Value::from(12), "{file}");
            assert_eq!(table["font"]["family"], Value::from("A"), "{file}");
            let table: Table = edited(file, &["font"], "family", None).parse().unwrap();
            assert!(without_empty_tables(table).is_empty(), "{file}");
        }
    }

    #[test]
    fn a_file_that_isnt_toml_or_has_no_such_table_is_refused() {
        assert!(set("shell = ", &[], "theme", text("dusk").as_ref()).is_err());
        assert!(set("font = 1\n", &["font"], "family", text("A").as_ref()).is_err());
    }
}
