//! Benches' places plugin: finds folders for the command centre's query as a `j` that tries a
//! `to` bookmark, then zoxide, would. See `docs/plugins/reference.md` for the protocol.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use benches_plugin::{Answer, Cancel, Request, Subject, command, serve};

/// How many folders to offer, at most.
const LIMIT: usize = 5;

fn main() -> Result<()> {
    let env = |name| std::env::var_os(name).map(PathBuf::from);
    let bookmarks = bookmarks_dir(env("TO_DIR"), env("HOME"), env("XDG_DATA_HOME"));
    let zoxide = Path::new("zoxide");
    serve(
        |request, cancel| match folders(request, bookmarks.as_deref(), zoxide, cancel) {
            Ok(folders) => {
                let subjects = folders.into_iter().map(|path| Subject::Folder { path });
                Answer::Subjects(subjects.collect())
            }
            Err(error) => Answer::Error(format!("{error:#}")),
        },
    )
    .context("serve requests")
}

/// The folder `to` keeps its bookmarks in: `$TO_DIR`, else the first of its usual places that
/// exists. fish keeps `TO_DIR` as a universal variable it doesn't export, so the usual places
/// are what most plugins see.
fn bookmarks_dir(
    to_dir: Option<PathBuf>,
    home: Option<PathBuf>,
    data_home: Option<PathBuf>,
) -> Option<PathBuf> {
    let tofish = home.as_ref().map(|home| home.join(".tofish"));
    let data = data_home.or_else(|| home.map(|home| home.join(".local/share")));
    let data = data.map(|data| data.join("to-fish"));
    [to_dir, tofish, data]
        .into_iter()
        .flatten()
        .find(|dir| dir.is_dir())
}

/// The folders matching the request's query: bookmarks first, then zoxide's, without repeats.
/// zoxide runs only if the bookmarks leave room, and ends should the host cancel the request.
fn folders(
    request: &Request,
    bookmarks: Option<&Path>,
    zoxide: &Path,
    cancel: &Cancel,
) -> Result<Vec<PathBuf>> {
    if request.contribution != "folders" {
        bail!("places has no “{}”", request.contribution);
    }
    let query = request.query.as_deref().unwrap_or_default().trim();
    let mut found = bookmarks.map_or_else(Vec::new, |dir| bookmarked(dir, query));
    found.truncate(LIMIT);
    if found.len() == LIMIT {
        return Ok(found);
    }
    for path in ranked(zoxide, query, cancel)? {
        if found.len() == LIMIT {
            break;
        }
        if path.is_dir() && !found.contains(&path) {
            found.push(path);
        }
    }
    Ok(found)
}

/// The folders of the bookmarks whose names match `query`, ignoring case: the bookmark it names
/// first, then those starting with it, then those holding it.
fn bookmarked(dir: &Path, query: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let query = query.to_lowercase();
    let mut found: Vec<(u8, String, PathBuf)> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().to_string_lossy().to_lowercase();
            let rank = if name == query {
                0
            } else if name.starts_with(&query) {
                1
            } else if name.contains(&query) {
                2
            } else {
                return None;
            };
            // A relative link leads from the bookmarks folder.
            let target = dir.join(std::fs::read_link(entry.path()).ok()?);
            target.is_dir().then_some((rank, name, target))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(.., target)| target).collect()
}

/// The folders zoxide ranks for `query`'s words, best first, which may since have gone. None is
/// a match it couldn't find.
fn ranked(zoxide: &Path, query: &str, cancel: &Cancel) -> Result<Vec<PathBuf>> {
    let mut list = Command::new(zoxide);
    list.args(["query", "--list", "--"])
        .args(query.split_whitespace());
    let output = command::output(&mut list, &[], None, cancel)
        .with_context(|| format!("run {}", zoxide.display()))?;
    if !output.status.success() {
        return Ok(Vec::new());
    }
    let listed = String::from_utf8_lossy(&output.stdout);
    Ok(listed.lines().map(PathBuf::from).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use benches_core::test_support::write_executable;
    use benches_plugin::Method;

    fn request(contribution: &str, query: &str) -> Request {
        Request {
            method: Method::Query,
            query: Some(query.to_owned()),
            ..Request::new(1, contribution)
        }
    }

    /// Folders under a temporary root, a bookmarks folder linking `name`s to them, and a zoxide
    /// that lists `listed` whatever it is asked.
    struct Places {
        root: tempfile::TempDir,
    }

    impl Places {
        fn new(bookmarks: &[(&str, &str)], listed: &[&str]) -> Self {
            let root = tempfile::tempdir().unwrap();
            let places = Self { root };
            std::fs::create_dir(places.bookmarks()).unwrap();
            for (name, folder) in bookmarks {
                let folder = places.folder(folder);
                std::os::unix::fs::symlink(&folder, places.bookmarks().join(name)).unwrap();
            }
            let listed: Vec<String> = listed
                .iter()
                .map(|folder| places.folder(folder).display().to_string())
                .collect();
            let script = format!(
                "#!/bin/sh\necho \"$@\" > {}\nprintf '%s\\n' {}\n",
                places.root.path().join("asked").display(),
                listed.join(" ")
            );
            write_executable(&places.zoxide(), &script);
            places
        }

        /// The folder `name`, made if it isn't there.
        fn folder(&self, name: &str) -> PathBuf {
            let folder = self.root.path().join("folders").join(name);
            std::fs::create_dir_all(&folder).unwrap();
            folder
        }

        fn bookmarks(&self) -> PathBuf {
            self.root.path().join("bookmarks")
        }

        fn zoxide(&self) -> PathBuf {
            self.root.path().join("zoxide")
        }

        fn found(&self, query: &str) -> Vec<PathBuf> {
            let request = request("folders", query);
            let cancel = Cancel::default();
            folders(&request, Some(&self.bookmarks()), &self.zoxide(), &cancel).unwrap()
        }
    }

    #[test]
    fn bookmarks_come_first_by_how_well_their_names_match_then_zoxide() {
        let places = Places::new(
            &[
                ("web", "site"),
                ("website-old", "old"),
                ("my-web", "mine"),
                ("api", "api"),
            ],
            &["zoxide-one", "site", "zoxide-two"],
        );
        let names: Vec<String> = places
            .found("Web")
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["site", "old", "mine", "zoxide-one", "zoxide-two"]);
        let asked = std::fs::read_to_string(places.root.path().join("asked")).unwrap();
        assert_eq!(asked.trim(), "query --list -- Web");
    }

    #[test]
    fn a_bookmark_or_listed_folder_that_is_gone_is_left_out() {
        let places = Places::new(&[("gone", "gone")], &["listed"]);
        std::fs::remove_dir(places.folder("gone")).unwrap();
        let missing = places.root.path().join("folders/missing");
        let script = format!("#!/bin/sh\necho {}\n", missing.display());
        write_executable(&places.zoxide(), &script);
        assert!(places.found("gone").is_empty());
    }

    #[test]
    fn zoxide_finding_nothing_is_no_error() {
        let places = Places::new(&[], &[]);
        write_executable(
            &places.zoxide(),
            "#!/bin/sh\necho 'zoxide: no match found' >&2\nexit 1\n",
        );
        assert!(places.found("nothing").is_empty());
    }

    #[test]
    fn at_most_five_folders_are_offered() {
        let listed = ["a0", "a1", "a2", "a3", "a4", "a5", "a6"];
        let places = Places::new(&[("a", "a0")], &listed);
        let names: Vec<String> = places
            .found("a")
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["a0", "a1", "a2", "a3", "a4"]);
    }

    #[test]
    fn zoxide_is_not_asked_once_bookmarks_fill_the_folders() {
        let bookmarks = [
            ("a1", "1"),
            ("a2", "2"),
            ("a3", "3"),
            ("a4", "4"),
            ("a5", "5"),
        ];
        let places = Places::new(&bookmarks, &["listed"]);
        assert_eq!(places.found("a").len(), LIMIT);
        assert!(!places.root.path().join("asked").exists());
    }

    #[test]
    fn other_contributions_are_errors() {
        let cancel = Cancel::default();
        let error = folders(&request("list", "x"), None, Path::new("zoxide"), &cancel);
        let error = error.unwrap_err();
        assert_eq!(error.to_string(), "places has no “list”");
    }

    #[test]
    fn the_bookmarks_folder_is_to_dir_else_the_first_usual_place_that_exists() {
        let home = tempfile::tempdir().unwrap();
        let home_path = || Some(home.path().to_owned());
        assert_eq!(bookmarks_dir(None, home_path(), None), None);
        let data = home.path().join(".local/share/to-fish");
        std::fs::create_dir_all(&data).unwrap();
        assert_eq!(bookmarks_dir(None, home_path(), None), Some(data.clone()));
        let xdg = home.path().join("xdg");
        std::fs::create_dir_all(xdg.join("to-fish")).unwrap();
        assert_eq!(
            bookmarks_dir(None, home_path(), Some(xdg.clone())),
            Some(xdg.join("to-fish"))
        );
        let tofish = home.path().join(".tofish");
        std::fs::create_dir(&tofish).unwrap();
        assert_eq!(bookmarks_dir(None, home_path(), Some(xdg)), Some(tofish));
        let custom = home.path().join("custom");
        std::fs::create_dir(&custom).unwrap();
        assert_eq!(
            bookmarks_dir(Some(custom.clone()), home_path(), None),
            Some(custom)
        );
    }
}
