use std::fs::File;
use std::io::{self, Read};
use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::LogErr;

const SCHEMES: [&str; 4] = ["https://", "http://", "file://", "mailto:"];

/// Only schemes whose handler is a browser, Finder or a mail client. Anything else, such as
/// `ssh:` or `x-apple.systempreferences:`, would let program output start arbitrary apps.
pub fn openable(uri: &str) -> bool {
    if uri.contains(disguises) {
        return false;
    }
    let lowercase = uri.to_ascii_lowercase();
    SCHEMES.iter().any(|scheme| {
        lowercase
            .strip_prefix(scheme)
            .is_some_and(|rest| !rest.is_empty())
    })
}

/// Control, invisible and text-reversing characters, which could make a link's preview read as
/// some other address. These are the ones Ghostty refuses.
fn disguises(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{61c}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'
                | '\u{2066}'..='\u{2069}'
                | '\u{feff}'
        )
}

/// What clicking a link opens.
#[derive(Debug, PartialEq)]
pub enum Target {
    Url(String),
    File { path: PathBuf, line: Option<u32> },
}

/// What opening `uri` does.
pub fn target(uri: &str) -> Target {
    file_path(uri).map_or_else(
        || Target::Url(uri.to_owned()),
        |path| Target::File {
            path: path.into(),
            line: None,
        },
    )
}

/// The host and path of a `file://` URI.
fn file_parts(uri: &str) -> Option<(&str, String)> {
    let rest = uri
        .get(..7)
        .filter(|scheme| scheme.eq_ignore_ascii_case("file://"))
        .and_then(|_| uri.get(7..))?;
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    Some((host, percent_decode(path)))
}

/// The path of a `file://` URI, without its host such as `localhost`.
pub fn file_path(uri: &str) -> Option<String> {
    file_parts(uri).map(|(_, path)| path)
}

/// The local directory a program reported with OSC 7 (a `file://` URI) or OSC 9;9 and 1337 (a
/// bare path). A URI naming another host, such as one sent from inside ssh, isn't local, and a bare
/// path has no host to check, so it must exist here.
pub fn reported_directory(reported: &[u8], hostname: &str) -> Option<std::path::PathBuf> {
    let reported = std::str::from_utf8(reported).ok()?;
    let path = match file_parts(reported) {
        Some((host, path)) => is_local_host(host, hostname).then_some(path)?,
        None => reported.to_owned(),
    };
    let path = std::path::PathBuf::from(path);
    let local = path.is_absolute() && (file_parts(reported).is_some() || path.is_dir());
    local.then_some(path)
}

fn is_local_host(host: &str, hostname: &str) -> bool {
    let short = hostname.split('.').next().unwrap_or(hostname);
    host.is_empty()
        || host.eq_ignore_ascii_case("localhost")
        || host.eq_ignore_ascii_case(hostname)
        || host.eq_ignore_ascii_case(short)
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        let escaped = (byte == b'%')
            .then(|| text.get(at + 1..at + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        decoded.push(escaped.unwrap_or(byte));
        at += if escaped.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn ends_token(character: char) -> bool {
    character.is_whitespace() || "<>\"'`".contains(character)
}

/// The columns around `column` that hold no `delimiter`.
fn token_at(row: &[char], column: usize, delimiter: impl Fn(char) -> bool) -> Option<Range<usize>> {
    if row.get(column).is_none_or(|&at| delimiter(at)) {
        return None;
    }
    let start = row[..column]
        .iter()
        .rposition(|&at| delimiter(at))
        .map_or(0, |at| at + 1);
    let end = row[column..]
        .iter()
        .position(|&at| delimiter(at))
        .map_or(row.len(), |at| column + at);
    Some(start..end)
}

/// `text` without the punctuation of the sentence or brackets around it.
fn trim_punctuation(mut text: &[char]) -> &[char] {
    while let Some((&last, rest)) = text.split_last() {
        let opener = match last {
            ')' => Some('('),
            ']' => Some('['),
            '}' => Some('{'),
            _ => None,
        };
        let count = |wanted| text.iter().filter(|&&c| c == wanted).count();
        let unbalanced = opener.is_some_and(|opener| count(last) > count(opener));
        if !(unbalanced || ".,;:!?".contains(last)) {
            break;
        }
        text = rest;
    }
    text
}

/// The URL under `column` in a logical line of cells, one `char` per column, and the columns it spans.
pub fn url_at(row: &[char], column: usize) -> Option<(Range<usize>, String)> {
    let Range { start, end } = token_at(row, column, ends_token)?;
    let token = &row[start..end];
    let offset = (0..token.len()).find(|&at| {
        (at == 0 || !token[at - 1].is_alphanumeric()) && {
            let rest: String = token[at..].iter().collect::<String>().to_ascii_lowercase();
            SCHEMES.iter().any(|scheme| rest.starts_with(scheme))
        }
    })?;
    let url = trim_punctuation(&token[offset..]);
    let span = start + offset..start + offset + url.len();
    let url: String = url.iter().collect();
    (span.contains(&column) && openable(&url)).then_some((span, url))
}

/// The file or folder named under `column`, as `url_at`, with the line number that a `:12` or
/// `:12:5` after it gives. Only one that exists counts, relative to `directory`.
pub fn file_at(
    row: &[char],
    column: usize,
    directory: Option<&Path>,
) -> Option<(Range<usize>, PathBuf, Option<u32>)> {
    // Names may hold brackets, as Next.js routes do, so those only end a token on the second try.
    let ends_name = |character: char| ends_token(character) || "()[]{},;=|@│".contains(character);
    file_in(row, token_at(row, column, ends_token)?, directory)
        .filter(|(span, ..)| span.contains(&column))
        .or_else(|| file_in(row, token_at(row, column, ends_name)?, directory))
        .filter(|(span, ..)| span.contains(&column))
}

fn file_in(
    row: &[char],
    token: Range<usize>,
    directory: Option<&Path>,
) -> Option<(Range<usize>, PathBuf, Option<u32>)> {
    let start = token.start;
    let text = trim_punctuation(&row[token]);
    let mut parts = text.split(|&character| character == ':');
    let name = parts.next()?;
    let path = existing_path(&name.iter().collect::<String>(), directory)?;
    let mut end = start + name.len();
    let mut line = None;
    let numbers = parts
        .take(2)
        .map_while(|part| Some((part.len(), part.iter().collect::<String>().parse().ok()?)));
    for (length, number) in numbers {
        end += 1 + length;
        line = line.or(Some(number));
    }
    Some((start..end, path, line))
}

fn existing_path(name: &str, directory: Option<&Path>) -> Option<PathBuf> {
    // A bare word such as `src` is more often prose than a path.
    if !name.contains(['/', '.']) || !name.contains(char::is_alphanumeric) {
        return None;
    }
    if name.contains(disguises) {
        return None;
    }
    let path = match name.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME")?).join(rest),
        None => directory.unwrap_or(Path::new("")).join(name),
    };
    let exists = path.is_absolute()
        && path
            .metadata()
            .is_ok_and(|metadata| metadata.is_file() || metadata.is_dir());
    exists.then_some(path)
}

/// What a clicked file opens in.
#[derive(Debug, PartialEq)]
pub enum Opener {
    Editor,
    /// The default app for the file at this path, which is an image or a PDF.
    DefaultApp(PathBuf),
    FileManager,
}

/// A file that can't be read goes to the editor, which says why.
pub fn opener(path: &Path) -> Opener {
    if !path.is_file() {
        return Opener::FileManager;
    }
    read_opener(path)
        .log_err("read file")
        .unwrap_or(Opener::Editor)
}

fn read_opener(path: &Path) -> io::Result<Opener> {
    // The system chooses an app by the name of the file a symlink leads to.
    let path = path.canonicalize()?;
    let mut start = Vec::new();
    File::open(&path)?.take(8000).read_to_end(&mut start)?;
    Ok(if is_document(&path, &start) {
        Opener::DefaultApp(path)
    } else if is_binary(&start) {
        Opener::FileManager
    } else {
        Opener::Editor
    })
}

/// Whether both the name and the contents are those of an image or a PDF. The contents alone
/// could belong to a `.command`, which the default app would run.
fn is_document(path: &Path, start: &[u8]) -> bool {
    let extension = path.extension().unwrap_or_default().to_string_lossy();
    match extension.to_ascii_lowercase().as_str() {
        "gif" => start.starts_with(b"GIF8"),
        "heic" => start.get(4..8) == Some(b"ftyp"),
        "jpg" | "jpeg" => start.starts_with(b"\xff\xd8\xff"),
        "pdf" => start.starts_with(b"%PDF-"),
        "png" => start.starts_with(b"\x89PNG"),
        "tif" | "tiff" => start.starts_with(b"II*\0") || start.starts_with(b"MM\0*"),
        "webp" => start.starts_with(b"RIFF") && start.get(8..12) == Some(b"WEBP"),
        _ => false,
    }
}

/// Git's test, a NUL near the start, except that UTF-16 text holds NULs and a PDF may not.
fn is_binary(start: &[u8]) -> bool {
    let utf16 = start.starts_with(b"\xff\xfe") || start.starts_with(b"\xfe\xff");
    start.starts_with(b"%PDF-") || (start.contains(&0) && !utf16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reported_directory_is_decoded_and_local() {
        let directory = |reported: &str| reported_directory(reported.as_bytes(), "Mac.local");
        let path = |path: &str| Some(std::path::PathBuf::from(path));
        assert_eq!(
            directory("file://mac.LOCAL/Users/me/My%20Dir"),
            path("/Users/me/My Dir")
        );
        assert_eq!(directory("file://MAC/tmp"), path("/tmp"));
        assert_eq!(directory("file:///tmp/caf%C3%A9"), path("/tmp/café"));
        assert_eq!(directory("file://localhost/"), path("/"));
        assert_eq!(directory("file://other.example/tmp"), None);
        assert_eq!(directory("file://mac.example/tmp"), None);
        assert_eq!(directory("file://host"), None);
        assert_eq!(directory("https://example.com/x"), None);
        assert_eq!(directory(""), None);
        assert_eq!(reported_directory(b"file:///\xff", "mac"), None);
    }

    #[test]
    fn a_bare_reported_path_must_be_a_local_directory() {
        let directory = |reported: &str| reported_directory(reported.as_bytes(), "mac");
        assert_eq!(directory("/tmp"), Some("/tmp".into()));
        assert_eq!(directory("/no/such/folder"), None);
        assert_eq!(directory("relative"), None);
    }

    fn at(text: &str, needle: &str) -> Option<String> {
        let row: Vec<char> = text.chars().collect();
        let column = text.find(needle)?;
        url_at(&row, text[..column].chars().count()).map(|(_, url)| url)
    }

    #[test]
    fn a_url_comes_with_the_columns_it_spans() {
        let row: Vec<char> = "go to https://a.te/x. ok".chars().collect();
        let (span, url) = url_at(&row, 10).unwrap();
        assert_eq!((span, url.as_str()), (6..20, "https://a.te/x"));
    }

    #[test]
    fn finds_a_url_from_any_column_within_it() {
        let text = "see https://example.com/a?b=1 now";
        for needle in ["https", "example", "b=1"] {
            assert_eq!(
                at(text, needle).as_deref(),
                Some("https://example.com/a?b=1")
            );
        }
        assert_eq!(at(text, "now"), None);
        assert_eq!(at(text, "see"), None);
    }

    #[test]
    fn trims_trailing_punctuation() {
        assert_eq!(
            at("go to https://example.com/x.", "example").as_deref(),
            Some("https://example.com/x")
        );
        assert_eq!(
            at("(see https://example.com/x), ok", "example").as_deref(),
            Some("https://example.com/x")
        );
    }

    #[test]
    fn keeps_balanced_parentheses() {
        assert_eq!(
            at("https://en.wikipedia.org/wiki/Rust_(language)", "wiki").as_deref(),
            Some("https://en.wikipedia.org/wiki/Rust_(language)")
        );
    }

    #[test]
    fn stops_at_quotes_and_angle_brackets() {
        assert_eq!(
            at("<a href=\"http://a.test/p\">", "a.test").as_deref(),
            Some("http://a.test/p")
        );
    }

    #[test]
    fn finds_file_and_mailto() {
        assert_eq!(
            at("open file:///tmp/a.txt please", "tmp").as_deref(),
            Some("file:///tmp/a.txt")
        );
        assert_eq!(
            at("mail mailto:me@example.com.", "me@").as_deref(),
            Some("mailto:me@example.com")
        );
    }

    #[test]
    fn ignores_other_schemes_and_bare_schemes() {
        assert_eq!(at("ssh://host/path", "host"), None);
        assert_eq!(at("see https:// here", "https"), None);
        assert_eq!(at("nothttps://x.test", "x.test"), None);
    }

    #[test]
    fn scheme_is_case_insensitive() {
        assert_eq!(
            at("HTTPS://X.TEST/a", "X.TEST").as_deref(),
            Some("HTTPS://X.TEST/a")
        );
    }

    #[test]
    fn web_and_mail_links_open_plainly() {
        assert_eq!(
            target("https://a.test/x"),
            Target::Url("https://a.test/x".to_owned())
        );
        assert_eq!(
            target("mailto:a@b.test"),
            Target::Url("mailto:a@b.test".to_owned())
        );
    }

    #[test]
    fn file_links_name_a_file() {
        let file = |path: &str| Target::File {
            path: path.into(),
            line: None,
        };
        assert_eq!(target("file:///tmp/a%20b.app"), file("/tmp/a b.app"));
        assert_eq!(target("FILE://localhost/tmp/x"), file("/tmp/x"));
    }

    /// The text and line of the file found at `needle`, in a folder holding a few files.
    fn file(text: &str, needle: &str) -> Option<(String, PathBuf, Option<u32>)> {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("src/(group)")).unwrap();
        for name in ["src/app.rs", "src/(group)/page.tsx", "Cargo.toml"] {
            std::fs::write(root.path().join(name), "").unwrap();
        }
        let row: Vec<char> = text.chars().collect();
        let column = text[..text.find(needle)?].chars().count();
        let (span, path, line) = file_at(&row, column, Some(root.path()))?;
        let relative = path.strip_prefix(root.path()).unwrap().to_owned();
        Some((row[span].iter().collect(), relative, line))
    }

    #[test]
    fn finds_a_file_with_its_line() {
        let app = |text: &str, line| Some((text.to_owned(), PathBuf::from("src/app.rs"), line));
        assert_eq!(file("see src/app.rs.", "app"), app("src/app.rs", None));
        let with_column = " --> src/app.rs:12:5";
        assert_eq!(file(with_column, "app"), app("src/app.rs:12:5", Some(12)));
        assert_eq!(file(with_column, ":5"), app("src/app.rs:12:5", Some(12)));
        for text in [
            "src/app.rs:12: error",
            "src/app.rs:12:fn main() {",
            "(src/app.rs:12)",
            "at run (src/app.rs:12), then",
            "--file=src/app.rs:12",
            "@src/app.rs:12",
        ] {
            assert_eq!(file(text, "app"), app("src/app.rs:12", Some(12)), "{text}");
        }
        assert_eq!(file("src/app.rs:12:fn main() {", "fn"), None);
    }

    #[test]
    fn a_file_name_may_hold_brackets() {
        let name = "src/(group)/page.tsx";
        assert_eq!(
            file("in src/(group)/page.tsx:3", "group"),
            Some((format!("{name}:3"), name.into(), Some(3)))
        );
    }

    #[test]
    fn only_a_path_that_exists_is_a_file() {
        assert!(file("edit Cargo.toml", "Cargo").is_some());
        assert_eq!(file("src/missing.rs", "missing"), None);
        assert_eq!(file("the src folder", "src"), None);
        assert_eq!(file("a / b", "/"), None);
        assert_eq!(file("wait ...", "..."), None);
        let row: Vec<char> = "src/app.rs".chars().collect();
        assert_eq!(file_at(&row, 0, None), None);
    }

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

    #[test]
    fn text_opens_in_the_editor_and_binaries_in_the_file_manager() {
        let root = tempfile::tempdir().unwrap();
        let opener_of = |contents: &[u8]| {
            let path = root.path().join("file");
            std::fs::write(&path, contents).unwrap();
            opener(&path)
        };
        for text in [
            b"".as_slice(),
            "fn main() {} // 日本語".as_bytes(),
            b"caf\xe9 in Latin-1",
            b"\xff\xfeh\0i\0",
            b"\xfe\xff\0h\0i",
        ] {
            assert_eq!(opener_of(text), Opener::Editor, "{text:?}");
        }
        for binary in [PNG, b"%PDF-1.7\n1 0 obj", b"\x7fELF\x02\x01\x01\0"] {
            assert_eq!(opener_of(binary), Opener::FileManager, "{binary:?}");
        }
        assert_eq!(opener(root.path()), Opener::FileManager);
        assert_eq!(opener(&root.path().join("missing")), Opener::FileManager);
    }

    #[test]
    fn only_a_file_named_and_made_as_a_document_opens_in_its_app() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let write = |name: &str, contents: &[u8]| {
            let path = root.join(name);
            std::fs::write(&path, contents).unwrap();
            path
        };
        for (name, contents) in [
            ("a.gif", b"GIF89a\0".as_slice()),
            ("a.heic", b"\0\0\0\x18ftypheic"),
            ("a.jpg", b"\xff\xd8\xff\xe0\0"),
            ("a.pdf", b"%PDF-1.7\n"),
            ("a.PNG", PNG),
            ("a.tiff", b"II*\0"),
            ("a.webp", b"RIFF\0\0\0\0WEBP"),
        ] {
            let path = write(name, contents);
            assert_eq!(opener(&path), Opener::DefaultApp(path.clone()), "{name}");
        }
        let pointer = write("lfs.png", b"version https://git-lfs.github.com/spec/v1");
        assert_eq!(opener(&pointer), Opener::Editor);
        let script = write("run.command", PNG);
        assert_eq!(opener(&script), Opener::FileManager);
        let disguise = root.join("link.png");
        std::os::unix::fs::symlink(&script, &disguise).unwrap();
        assert_eq!(opener(&disguise), Opener::FileManager);
    }

    #[test]
    fn a_link_that_could_read_as_another_is_refused() {
        for disguise in ["\u{202e}", "\u{200b}", "\n", "\u{85}", "\u{feff}"] {
            assert!(!openable(&format!("https://a.test/{disguise}x")));
        }
        assert!(openable("https://a.test/日本語"));
    }

    #[test]
    fn allow_list() {
        assert!(openable("https://a.test"));
        assert!(openable("HTTP://a.test"));
        assert!(openable("file:///tmp/a"));
        assert!(openable("mailto:a@b.test"));
        assert!(!openable("ssh://host"));
        assert!(!openable("javascript:alert(1)"));
        assert!(!openable("x-apple.systempreferences:"));
        assert!(!openable("https://"));
        assert!(!openable("-a Calculator"));
    }
}
