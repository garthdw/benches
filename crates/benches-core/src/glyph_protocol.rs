//! The Glyph Protocol, with which a program registers the glyphs of its own icons. Section numbers
//! are those of <https://github.com/raphamorim/rio/blob/main/specs/glyph-protocol.md>.

use std::collections::HashMap;
use std::sync::Arc;

use benches_font::glyph::{FORMATS, Glyph, REGISTRATION_BLOCK, Rejection};
use benches_font::sprite;
use memchr::memmem;

/// How a program's message starts.
const START: &[u8] = b"\x1b_25a1;";
/// How `Claim` makes a message's contents start.
const CLAIMED: &[u8] = b"25a1:";
/// Room for the largest payload, 32 KiB, in base64 with its keys. A message cut off here still
/// holds enough of its payload to be refused as too large.
pub(crate) const MAX_MESSAGE: usize = 48 * 1024;

/// The most codepoints a grapheme query may name (§5.1).
const MAX_GRAPHEME: usize = 32;

/// Keeps the protocol's messages from libghostty, which would store the glyphs without a way to read
/// them, and accept a version of the protocol that programs no longer speak. With one byte changed,
/// a message is of a kind that libghostty doesn't know, so it reports it in order with the rest of
/// the output, whole however the output was split.
#[derive(Default)]
pub(crate) struct Claim {
    /// How much of `START` the last output ended with.
    matched: usize,
}

impl Claim {
    pub fn claim(&mut self, output: &mut [u8]) {
        let claimed = CLAIMED[CLAIMED.len() - 1];
        let continued = START[self.matched..]
            .iter()
            .zip(output.iter())
            .take_while(|(expected, byte)| expected == byte)
            .count();
        if self.matched > 0 && self.matched + continued == START.len() {
            output[continued - 1] = claimed;
        } else if self.matched > 0 && continued == output.len() {
            self.matched += continued;
            return;
        }
        let mut from = 0;
        while let Some(start) = output
            .get(from..)
            .and_then(|rest| memmem::find(rest, START))
        {
            from += start + START.len();
            output[from - 1] = claimed;
        }
        self.matched = (1..START.len())
            .rev()
            .find(|&length| output.ends_with(&START[..length]))
            .unwrap_or(0);
    }
}

/// The message in an unknown APC sequence's contents, if it is one of the protocol's.
pub(crate) fn message(contents: &[u8]) -> Option<&[u8]> {
    contents.strip_prefix(CLAIMED)
}

/// The glyphs that a session's programs have registered, by codepoint.
pub type Glyphs = Arc<HashMap<char, Arc<Glyph>>>;

/// Which replies to a message its program wants (§6.1).
#[derive(Clone, Copy, PartialEq)]
enum Replies {
    None,
    All,
    Failures,
}

fn field<'a>(fields: &[&'a str], name: &str) -> Option<&'a str> {
    fields
        .iter()
        .filter_map(|field| field.split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
}

fn codepoint(hex: &str) -> Option<char> {
    // `from_str_radix` also takes a sign.
    if hex.starts_with('+') {
        return None;
    }
    char::from_u32(u32::from_str_radix(hex, 16).ok()?)
}

fn sequence(message: &str) -> String {
    format!("\x1b_25a1;{message}\x1b\\")
}

/// Acts on a message, which follows `25a1;`, and gives the reply to send. Only a glyph that changes
/// replaces `glyphs`, so sending the same ones again redraws nothing.
pub fn receive(glyphs: &mut Glyphs, message: &str) -> Option<String> {
    let fields: Vec<&str> = message.split(';').collect();
    let (&verb, fields) = fields.split_first()?;
    match verb {
        "s" => Some(sequence(&format!("s;fmt={}", FORMATS.join(",")))),
        "q" => Some(sequence(&query(glyphs, fields))),
        "r" => {
            let (payload, keys) = fields.split_last().unwrap_or((&"", &[]));
            let registered = in_block(field(keys, "cp")).and_then(|character| {
                let glyph = Glyph::parse(&|name| field(keys, name), payload)?;
                if glyphs.get(&character).is_none_or(|old| **old != glyph) {
                    Arc::make_mut(glyphs).insert(character, Arc::new(glyph));
                }
                Ok(())
            });
            outcome("r", keys, registered)
        }
        "c" => {
            let cleared = match field(fields, "cp") {
                None => {
                    clear(glyphs);
                    Ok(())
                }
                cp => in_block(cp).map(|character| {
                    if glyphs.contains_key(&character) {
                        Arc::make_mut(glyphs).remove(&character);
                    }
                }),
            };
            outcome("c", fields, cleared)
        }
        _ => None,
    }
}

pub(crate) fn clear(glyphs: &mut Glyphs) {
    if !glyphs.is_empty() {
        *glyphs = Glyphs::default();
    }
}

fn in_block(cp: Option<&str>) -> Result<char, Rejection> {
    cp.and_then(codepoint)
        .filter(|character| REGISTRATION_BLOCK.contains(character))
        .ok_or(Rejection::OutOfNamespace)
}

fn outcome(verb: &str, keys: &[&str], outcome: Result<(), Rejection>) -> Option<String> {
    let replies = match field(keys, "reply") {
        Some("0") => Replies::None,
        Some("2") => Replies::Failures,
        _ => Replies::All,
    };
    if replies == Replies::None || (replies == Replies::Failures && outcome.is_ok()) {
        return None;
    }
    // Only what parsed is echoed, so that a program can't have the terminal type its text.
    let cp = field(keys, "cp")
        .and_then(codepoint)
        .map(|character| format!(";cp={:x}", u32::from(character)))
        .unwrap_or_default();
    Some(sequence(&match outcome {
        Ok(()) => format!("{verb}{cp};status=0"),
        Err(rejection) => format!("{verb}{cp};status=1;reason={}", rejection.reason()),
    }))
}

/// Which sources can draw a codepoint (§5). The fonts are on other threads and slow to search, so
/// the answer for a character that only they could draw is that it isn't known.
fn query(glyphs: &Glyphs, fields: &[&str]) -> String {
    match (field(fields, "cp"), field(fields, "grapheme")) {
        (Some(cp), None) => match codepoint(cp) {
            Some(character) => {
                let answer = if sprite::draws(character) {
                    "status=system"
                } else if !REGISTRATION_BLOCK.contains(&character) {
                    "reason=unknown"
                } else if glyphs.contains_key(&character) {
                    "status=glossary"
                } else {
                    "status="
                };
                format!("q;cp={:x};{answer}", u32::from(character))
            }
            None => "q;reason=malformed_query".to_owned(),
        },
        (None, Some(grapheme)) => {
            let characters: Option<Vec<char>> = grapheme.split(',').map(codepoint).collect();
            match characters.filter(|characters| characters.len() <= MAX_GRAPHEME) {
                Some(characters) => {
                    let echoed: Vec<String> = characters
                        .into_iter()
                        .map(|character| format!("{:x}", u32::from(character)))
                        .collect();
                    format!("q;grapheme={};reason=unsupported", echoed.join(","))
                }
                None => "q;reason=malformed_query".to_owned(),
            }
        }
        _ => "q;reason=malformed_query".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ICON: &str = "fmt=vg;vb=0,0,9,9;fill=nonzero,fg:M0 0H9V9z";

    fn claimed(outputs: &[&[u8]]) -> Vec<u8> {
        let mut claim = Claim::default();
        let mut all = Vec::new();
        for output in outputs {
            let mut output = output.to_vec();
            claim.claim(&mut output);
            all.extend(output);
        }
        all
    }

    #[test]
    fn messages_are_claimed_wherever_the_output_is_split() {
        let output = b"a\x1b_25a1;s\x1b\\b\x1b\x1b_25a1;c\x1b\\\x1b_Gq;1\x1b\\25a1;";
        let expected = b"a\x1b_25a1:s\x1b\\b\x1b\x1b_25a1:c\x1b\\\x1b_Gq;1\x1b\\25a1;";
        for first in 0..=output.len() {
            for second in first..=output.len() {
                let split = [&output[..first], &output[first..second], &output[second..]];
                assert_eq!(claimed(&split), expected, "split at {first} and {second}");
            }
        }
    }

    #[test]
    fn a_registration_answers_as_much_as_it_was_asked_to() {
        let mut glyphs = Glyphs::default();
        let mut send = |message: &str| receive(&mut glyphs, message).unwrap_or_default();
        let ok = "\x1b_25a1;r;cp=100000;status=0\x1b\\";
        let refused = "\x1b_25a1;r;cp=e0a0;status=1;reason=out_of_namespace\x1b\\";
        for (message, reply) in [
            (format!("r;cp=100000;{ICON}"), ok),
            (format!("r;cp=100000;reply=1;{ICON}"), ok),
            (format!("r;cp=100000;reply=2;{ICON}"), ""),
            (format!("r;cp=100000;reply=0;{ICON}"), ""),
            (format!("r;cp=e0a0;{ICON}"), refused),
            (format!("r;cp=e0a0;reply=2;{ICON}"), refused),
            (format!("r;cp=e0a0;reply=0;{ICON}"), ""),
            (
                "r;cp=1003ff;fmt=colrv0;AAAA".to_owned(),
                "\x1b_25a1;r;cp=1003ff;status=1;reason=unsupported_format\x1b\\",
            ),
            (
                // What isn't a codepoint isn't echoed.
                format!("r;cp=rm -rf;{ICON}"),
                "\x1b_25a1;r;status=1;reason=out_of_namespace\x1b\\",
            ),
        ] {
            assert_eq!(send(&message), reply, "{message}");
        }
        assert_eq!(glyphs.keys().collect::<Vec<_>>(), [&'\u{100000}']);
    }

    #[test]
    fn support_and_queries_are_answered() {
        let mut glyphs = Glyphs::default();
        receive(&mut glyphs, &format!("r;cp=100000;{ICON}"));
        for (message, reply) in [
            ("s", "s;fmt=vg,glyf"),
            ("q;cp=100000", "q;cp=100000;status=glossary"),
            ("q;cp=100001", "q;cp=100001;status="),
            ("q;cp=E0A0", "q;cp=e0a0;reason=unknown"),
            ("q;cp=f5d0", "q;cp=f5d0;status=system"),
            ("q;cp=2500", "q;cp=2500;status=system"),
            ("q;cp=f60e", "q;cp=f60e;reason=unknown"),
            ("q;cp=d800", "q;reason=malformed_query"),
            ("q;cp=+61", "q;reason=malformed_query"),
            ("q", "q;reason=malformed_query"),
            ("q;cp=61;grapheme=61", "q;reason=malformed_query"),
            (
                "q;grapheme=1f468,200d,1f469",
                "q;grapheme=1f468,200d,1f469;reason=unsupported",
            ),
        ] {
            assert_eq!(
                receive(&mut glyphs, message),
                Some(sequence(reply)),
                "{message}"
            );
        }
        assert_eq!(receive(&mut glyphs, "x;cp=100000"), None);
    }

    #[test]
    fn clearing_removes_one_glyph_or_all() {
        let mut glyphs = Glyphs::default();
        for cp in ["100000", "100001", "100002"] {
            receive(&mut glyphs, &format!("r;cp={cp};{ICON}"));
        }
        let reply = receive(&mut glyphs, "c;cp=100001");
        assert_eq!(reply, Some(sequence("c;cp=100001;status=0")));
        assert_eq!(glyphs.len(), 2);
        let reply = receive(&mut glyphs, "c;cp=61");
        assert_eq!(
            reply,
            Some(sequence("c;cp=61;status=1;reason=out_of_namespace"))
        );
        assert_eq!(receive(&mut glyphs, "c;reply=2"), None);
        assert!(glyphs.is_empty());
        assert_eq!(receive(&mut glyphs, "c"), Some(sequence("c;status=0")));
    }

    #[test]
    fn registering_the_same_glyph_again_changes_nothing() {
        let mut glyphs = Glyphs::default();
        receive(&mut glyphs, &format!("r;cp=100000;{ICON}"));
        let before = glyphs.clone();
        receive(&mut glyphs, &format!("r;cp=100000;{ICON}"));
        assert!(Arc::ptr_eq(&before, &glyphs));
        receive(&mut glyphs, &format!("r;cp=100000;width=2;{ICON}"));
        assert!(!Arc::ptr_eq(&before, &glyphs));
        assert_eq!(before[&'\u{100000}'].width, 1);
    }
}
