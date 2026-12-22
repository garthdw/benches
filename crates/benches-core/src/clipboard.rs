use base64::Engine;
use base64::engine::general_purpose::STANDARD;

/// How libghostty turns away a busy OSC 5522 read, before the request's options.
const KITTY_BUSY: &[u8] = b"\x1b]5522;type=read:status=EBUSY";
/// The most text one DATA packet may carry, before base64.
const KITTY_CHUNK: usize = 4096;

/// A program's clipboard read that waits for the UI. libghostty doesn't say which protocol asked,
/// but its reply to a busy read does, and echoes the options that the real answer must repeat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldRead {
    busy_reply: Vec<u8>,
}

impl HeldRead {
    pub fn new(busy_reply: &[u8]) -> Self {
        Self {
            busy_reply: busy_reply.to_vec(),
        }
    }

    /// The bytes to send the program; no text is a refusal, which OSC 52 can only show as an
    /// empty clipboard.
    pub(crate) fn answer(&self, text: Option<&str>) -> Vec<u8> {
        let terminator: &[u8] = if self.busy_reply.ends_with(b"\x07") {
            b"\x07"
        } else {
            b"\x1b\\"
        };
        let reply = (self.busy_reply.strip_suffix(terminator)).unwrap_or(&self.busy_reply);
        let Some(options) = reply.strip_prefix(KITTY_BUSY) else {
            let text = STANDARD.encode(text.unwrap_or_default());
            return [reply, text.as_bytes(), terminator].concat();
        };
        let packet = |status: &str, options: &[u8], payload: &str| {
            let status = format!("\x1b]5522;type=read:status={status}");
            [status.as_bytes(), options, payload.as_bytes(), terminator].concat()
        };
        let Some(text) = text else {
            return packet("EPERM", options, "");
        };
        // Only the first packet names the clipboard.
        let id = options.strip_prefix(b":loc=primary").unwrap_or(options);
        let mime = STANDARD.encode("text/plain");
        let mut answer = packet("OK", options, "");
        for chunk in text.as_bytes().chunks(KITTY_CHUNK) {
            let payload = format!(":mime={mime};{}", STANDARD.encode(chunk));
            answer.extend(packet("DATA", id, &payload));
        }
        answer.extend(packet("DONE", id, ""));
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(busy_reply: &str, text: Option<&str>) -> String {
        String::from_utf8(HeldRead::new(busy_reply.as_bytes()).answer(text)).unwrap()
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
}
