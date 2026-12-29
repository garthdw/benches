use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
pub use libghostty_vt::effect::{ClipboardLocation, ClipboardReadError};

/// How libghostty turns away a busy OSC 5522 read, before the request's options.
const KITTY_BUSY: &str = "\x1b]5522;type=read:status=EBUSY";
/// The most one DATA packet may carry, before base64.
const KITTY_CHUNK: usize = 4096;
const TEXT: &str = "text/plain";

/// How a program ended its request, which the answer repeats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Terminator {
    Bell,
    StringTerminator,
}

impl Terminator {
    fn as_str(self) -> &'static str {
        match self {
            Self::Bell => "\x07",
            Self::StringTerminator => "\x1b\\",
        }
    }
}

/// A program's clipboard read that waits for the UI, in the protocol that it asked in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardRequest {
    Osc52 {
        location: ClipboardLocation,
        terminator: Terminator,
    },
    /// OSC 5522.
    Kitty {
        primary: bool,
        id: Option<String>,
        wanted: Wanted,
        terminator: Terminator,
    },
}

/// What an OSC 5522 read asks for, which libghostty's busy reply leaves out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Wanted {
    pub mimes: Vec<String>,
    /// Whether to list the types that the clipboard holds.
    pub list: bool,
}

/// What the UI read from the clipboard for a program.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipboardAnswer {
    /// The types that the clipboard holds, for a request that lists them.
    pub available: Vec<String>,
    /// The wanted types that the clipboard holds, each with its data.
    pub contents: Vec<(String, Vec<u8>)>,
}

impl ClipboardRequest {
    /// Reads the request from libghostty's reply to it as busy, as libghostty doesn't say which
    /// protocol asked, but the reply is in that protocol and echoes the request's options.
    pub(crate) fn from_busy_reply(reply: &[u8], wanted: Wanted) -> Result<Self> {
        Self::parse(reply, wanted)
            .with_context(|| format!("unknown reply {}", reply.escape_ascii()))
    }

    fn parse(reply: &[u8], wanted: Wanted) -> Option<Self> {
        let reply = std::str::from_utf8(reply).ok()?;
        let (reply, terminator) = [Terminator::Bell, Terminator::StringTerminator]
            .into_iter()
            .find_map(|end| Some((reply.strip_suffix(end.as_str())?, end)))?;
        let Some(options) = reply.strip_prefix(KITTY_BUSY) else {
            let location = match reply.strip_prefix("\x1b]52;")? {
                "c;" => ClipboardLocation::Standard,
                "s;" => ClipboardLocation::Selection,
                "p;" => ClipboardLocation::Primary,
                _ => return None,
            };
            return Some(Self::Osc52 {
                location,
                terminator,
            });
        };
        let rest = options.strip_prefix(":loc=primary");
        let id = match rest.unwrap_or(options) {
            "" => None,
            id => Some(id.strip_prefix(":id=")?.to_owned()),
        };
        Some(Self::Kitty {
            primary: rest.is_some(),
            id,
            wanted,
            terminator,
        })
    }

    /// Whether the program wants the selection rather than the clipboard.
    pub fn primary(&self) -> bool {
        match self {
            Self::Osc52 { location, .. } => *location != ClipboardLocation::Standard,
            Self::Kitty { primary, .. } => *primary,
        }
    }

    pub fn wanted(&self) -> Wanted {
        match self {
            Self::Osc52 { .. } => Wanted {
                mimes: vec![TEXT.to_owned()],
                list: false,
            },
            Self::Kitty { wanted, .. } => wanted.clone(),
        }
    }

    /// The bytes to send the program. OSC 52 can only show an error as an empty clipboard.
    pub(crate) fn answer(&self, answer: Result<&ClipboardAnswer, ClipboardReadError>) -> Vec<u8> {
        match self {
            Self::Osc52 {
                location,
                terminator,
            } => {
                let selector = match location {
                    ClipboardLocation::Standard => 'c',
                    ClipboardLocation::Selection => 's',
                    ClipboardLocation::Primary => 'p',
                };
                let text = (answer.ok())
                    .and_then(|answer| answer.contents.first())
                    .map(|(_, text)| STANDARD.encode(text))
                    .unwrap_or_default();
                format!("\x1b]52;{selector};{text}{}", terminator.as_str())
            }
            Self::Kitty {
                primary,
                id,
                wanted,
                terminator,
            } => {
                let id = (id.as_ref()).map_or_else(String::new, |id| format!(":id={id}"));
                let packet = |status: &str, rest: &str| {
                    let end = terminator.as_str();
                    format!("\x1b]5522;type=read:status={status}{rest}{end}")
                };
                // Only the first packet names the clipboard.
                let location = if *primary { ":loc=primary" } else { "" };
                let options = format!("{location}{id}");
                let data = |mime: &str, payload: &[u8]| {
                    let (mime, payload) = (STANDARD.encode(mime), STANDARD.encode(payload));
                    packet("DATA", &format!("{id}:mime={mime};{payload}"))
                };
                match answer {
                    Err(ClipboardReadError::Denied) => packet("EPERM", &options),
                    Err(_) => packet("EIO", &options),
                    Ok(answer) => {
                        let mut packets = packet("OK", &options);
                        if wanted.list {
                            packets += &data(".", listing(&answer.available).as_bytes());
                        }
                        for (mime, contents) in &answer.contents {
                            for chunk in contents.chunks(KITTY_CHUNK) {
                                packets += &data(mime, chunk);
                            }
                        }
                        packets + &packet("DONE", &id)
                    }
                }
            }
        }
        .into_bytes()
    }
}

/// The types in one DATA packet, separated by spaces and ended by a newline, as Kitty lists them.
fn listing(available: &[String]) -> String {
    let mut listing = String::new();
    for mime in available {
        if mime.contains(char::is_whitespace) {
            continue;
        }
        if listing.len() + mime.len() + 1 > KITTY_CHUNK {
            break;
        }
        if !listing.is_empty() {
            listing.push(' ');
        }
        listing += mime;
    }
    listing.push('\n');
    listing
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: &str) -> ClipboardAnswer {
        ClipboardAnswer {
            available: Vec::new(),
            contents: vec![(TEXT.to_owned(), text.into())],
        }
    }

    fn reply(
        busy_reply: &str,
        wanted: Wanted,
        answer: Result<&ClipboardAnswer, ClipboardReadError>,
    ) -> String {
        let request = ClipboardRequest::from_busy_reply(busy_reply.as_bytes(), wanted).unwrap();
        String::from_utf8(request.answer(answer)).unwrap()
    }

    fn answer(busy_reply: &str, contents: Option<&str>) -> String {
        let contents = contents.map(text);
        let answer = contents.as_ref().ok_or(ClipboardReadError::Denied);
        reply(busy_reply, Wanted::default(), answer)
    }

    #[test]
    fn an_osc_52_answer_is_the_text_in_base64() {
        for (busy, text, want) in [
            ("\x1b]52;c;\x07", Some("hi"), "\x1b]52;c;aGk=\x07"),
            ("\x1b]52;p;\x1b\\", Some("hi"), "\x1b]52;p;aGk=\x1b\\"),
            ("\x1b]52;c;\x1b\\", None, "\x1b]52;c;\x1b\\"),
        ] {
            assert_eq!(answer(busy, text), want);
        }
    }

    #[test]
    fn a_kitty_answer_repeats_the_requests_options() {
        let busy = "\x1b]5522;type=read:status=EBUSY:loc=primary:id=r\x1b\\";
        assert_eq!(
            answer(busy, Some("hi")),
            concat!(
                "\x1b]5522;type=read:status=OK:loc=primary:id=r\x1b\\",
                "\x1b]5522;type=read:status=DATA:id=r:mime=dGV4dC9wbGFpbg==;aGk=\x1b\\",
                "\x1b]5522;type=read:status=DONE:id=r\x1b\\",
            )
        );
        assert_eq!(
            answer(busy, None),
            "\x1b]5522;type=read:status=EPERM:loc=primary:id=r\x1b\\"
        );
    }

    #[test]
    fn a_kitty_answer_splits_long_text_and_sends_no_data_for_none() {
        let busy = "\x1b]5522;type=read:status=EBUSY\x07";
        let long = answer(busy, Some(&"a".repeat(KITTY_CHUNK + 1)));
        assert_eq!(long.matches("status=DATA").count(), 2);
        assert!(long.contains(";YQ==\x07"));
        assert_eq!(
            answer(busy, Some("")),
            "\x1b]5522;type=read:status=OK\x07\x1b]5522;type=read:status=DONE\x07"
        );
    }

    #[test]
    fn a_kitty_answer_lists_the_types_and_holds_each_wanted_one() {
        let wanted = Wanted {
            mimes: vec!["image/png".to_owned(), TEXT.to_owned()],
            list: true,
        };
        let answer = ClipboardAnswer {
            available: ["text/plain", "a b", "image/png"].map(str::to_owned).into(),
            contents: vec![("image/png".to_owned(), vec![0xff, 0x00])],
        };
        let list = STANDARD.encode("text/plain image/png\n");
        assert_eq!(
            reply("\x1b]5522;type=read:status=EBUSY\x07", wanted, Ok(&answer)),
            [
                "\x1b]5522;type=read:status=OK\x07",
                &format!("\x1b]5522;type=read:status=DATA:mime=Lg==;{list}\x07"),
                "\x1b]5522;type=read:status=DATA:mime=aW1hZ2UvcG5n;/wA=\x07",
                "\x1b]5522;type=read:status=DONE\x07",
            ]
            .concat()
        );
    }

    #[test]
    fn a_listing_stays_within_one_packet() {
        let available = vec!["x".repeat(1000); 5];
        let listing = listing(&available);
        assert!(listing.len() <= KITTY_CHUNK, "{}", listing.len());
        assert!(listing.ends_with("x\n"));
    }

    #[test]
    fn a_failed_read_names_its_error_or_leaves_osc_52_empty() {
        let failed = |busy| reply(busy, Wanted::default(), Err(ClipboardReadError::IoError));
        assert_eq!(
            failed("\x1b]5522;type=read:status=EBUSY:id=r\x07"),
            "\x1b]5522;type=read:status=EIO:id=r\x07"
        );
        assert_eq!(failed("\x1b]52;c;\x07"), "\x1b]52;c;\x07");
    }

    #[test]
    fn a_reply_in_no_known_protocol_is_not_a_request() {
        for reply in [
            "\x1b[?1;2c",
            "\x1b]52;c;",
            "\x1b]52;x;\x07",
            "\x1b]5522;type=read:status=EBUSY:new=1\x07",
        ] {
            assert!(
                ClipboardRequest::from_busy_reply(reply.as_bytes(), Wanted::default()).is_err()
            );
        }
    }
}
