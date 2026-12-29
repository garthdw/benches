use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
pub use libghostty_vt::effect::ClipboardLocation;

/// How libghostty turns away a busy OSC 5522 read, before the request's options.
const KITTY_BUSY: &str = "\x1b]5522;type=read:status=EBUSY";
/// The most text one DATA packet may carry, before base64.
const KITTY_CHUNK: usize = 4096;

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
        terminator: Terminator,
    },
}

impl ClipboardRequest {
    /// Reads the request from libghostty's reply to it as busy, as libghostty doesn't say which
    /// protocol asked, but the reply is in that protocol and echoes the request's options.
    pub(crate) fn from_busy_reply(reply: &[u8]) -> Result<Self> {
        Self::parse(reply).with_context(|| format!("unknown reply {}", reply.escape_ascii()))
    }

    fn parse(reply: &[u8]) -> Option<Self> {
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
            terminator,
        })
    }

    /// The bytes to send the program; no text is a refusal, which OSC 52 can only show as an
    /// empty clipboard.
    pub(crate) fn answer(&self, text: Option<&str>) -> Vec<u8> {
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
                let text = STANDARD.encode(text.unwrap_or_default());
                format!("\x1b]52;{selector};{text}{}", terminator.as_str())
            }
            Self::Kitty {
                primary,
                id,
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
                match text {
                    None => packet("EPERM", &options),
                    Some(text) => {
                        let mime = STANDARD.encode("text/plain");
                        let mut answer = packet("OK", &options);
                        for chunk in text.as_bytes().chunks(KITTY_CHUNK) {
                            let chunk = STANDARD.encode(chunk);
                            answer += &packet("DATA", &format!("{id}:mime={mime};{chunk}"));
                        }
                        answer + &packet("DONE", &id)
                    }
                }
            }
        }
        .into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(busy_reply: &str, text: Option<&str>) -> String {
        let request = ClipboardRequest::from_busy_reply(busy_reply.as_bytes()).unwrap();
        String::from_utf8(request.answer(text)).unwrap()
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
    fn a_reply_in_no_known_protocol_is_not_a_request() {
        for reply in [
            "\x1b[?1;2c",
            "\x1b]52;c;",
            "\x1b]52;x;\x07",
            "\x1b]5522;type=read:status=EBUSY:new=1\x07",
        ] {
            assert!(ClipboardRequest::from_busy_reply(reply.as_bytes()).is_err());
        }
    }
}
