use memchr::memmem;

const PREFIX: &[u8] = b"\x1b]133;";
/// Longer than any prompt mark, so output that never ends one isn't gathered forever.
const LONGEST_MARK: usize = 1024;

/// How the shell asked to be told about a click at its prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PromptClick {
    /// As a mouse press at the clicked cell of the screen (`click_events=1`).
    ScreenPress,
    /// As a mouse press with its row counted from the prompt's first (`click_events=2`).
    PromptPress,
    /// As the arrow keys that move the cursor there (`cl`).
    Arrows,
}

impl PromptClick {
    /// What an OSC 133 mark, without its prefix and terminator, asks for.
    fn parse(mark: &[u8]) -> Option<Self> {
        let mut fields = mark.split(|&byte| byte == b';');
        if !matches!(fields.next(), Some(b"A" | b"N")) {
            return None;
        }
        let mut arrows = None;
        for field in fields {
            match field {
                b"click_events=1" => return Some(Self::ScreenPress),
                b"click_events=2" => return Some(Self::PromptPress),
                b"cl=line" | b"cl=m" | b"cl=v" | b"cl=w" => arrows = Some(Self::Arrows),
                _ => {}
            }
        }
        arrows
    }
}

/// Reads from the output what the shell's prompt marks say about clicks, which libghostty keeps
/// to itself.
#[derive(Default)]
pub(crate) struct PromptMarks {
    /// The end of the last output, when it may be the start of a mark.
    unfinished: Vec<u8>,
    pub click: Option<PromptClick>,
}

impl PromptMarks {
    pub fn read(&mut self, output: &[u8]) {
        let joined;
        let mut rest = if self.unfinished.is_empty() {
            output
        } else {
            self.unfinished.extend_from_slice(output);
            joined = std::mem::take(&mut self.unfinished);
            &joined
        };
        while let Some(start) = memmem::find(rest, PREFIX) {
            let (_, from_mark) = rest.split_at(start);
            let (_, mark) = from_mark.split_at(PREFIX.len());
            let Some(end) = memchr::memchr2(b'\x07', b'\x1b', mark) else {
                if mark.len() <= LONGEST_MARK {
                    self.unfinished = from_mark.to_vec();
                }
                return;
            };
            let (mark, after) = mark.split_at(end);
            // A later mark without the option, such as a nested shell's, leaves it set, as in Ghostty.
            self.click = PromptClick::parse(mark).or(self.click);
            rest = after;
        }
        if let Some(length) = (1..PREFIX.len())
            .rev()
            .find(|&length| rest.ends_with(&PREFIX[..length]))
        {
            self.unfinished = PREFIX[..length].to_vec();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn click(output: &[&[u8]]) -> Option<PromptClick> {
        let mut marks = PromptMarks::default();
        for output in output {
            marks.read(output);
        }
        marks.click
    }

    #[test]
    fn a_prompt_mark_says_how_to_report_clicks() {
        let asked = [
            (
                &b"\x1b]133;A;click_events=1\x1b\\$ "[..],
                Some(PromptClick::ScreenPress),
            ),
            (
                b"\x1b]133;A;click_events=2\x07",
                Some(PromptClick::PromptPress),
            ),
            (
                b"\x1b]133;A;redraw=last;cl=line;aid=7\x07",
                Some(PromptClick::Arrows),
            ),
            (b"\x1b]133;N;cl=m\x07", Some(PromptClick::Arrows)),
            (
                b"\x1b]133;A;cl=line;click_events=1\x07",
                Some(PromptClick::ScreenPress),
            ),
            (b"\x1b]133;A;click_events=0\x07", None),
            (b"\x1b]133;A\x07", None),
            (b"\x1b]133;C;cl=line\x07", None),
            (b"133;A;cl=line", None),
        ];
        for (output, want) in asked {
            assert_eq!(click(&[output]), want, "{}", output.escape_ascii());
        }
    }

    #[test]
    fn the_last_mark_with_an_option_counts() {
        let first = b"\x1b]133;A;cl=line\x07$ \x1b]133;B\x07";
        assert_eq!(
            click(&[first, b"\x1b]133;A\x07"]),
            Some(PromptClick::Arrows)
        );
        assert_eq!(
            click(&[first, b"\x1b]133;A;click_events=1\x07"]),
            Some(PromptClick::ScreenPress)
        );
    }

    #[test]
    fn a_mark_split_anywhere_is_read() {
        let output = b"ok\x1b]133;A;click_events=1\x1b\\$ ";
        for split in 0..output.len() {
            let (start, end) = output.split_at(split);
            assert_eq!(
                click(&[start, end]),
                Some(PromptClick::ScreenPress),
                "{split}"
            );
        }
        let bytes: Vec<&[u8]> = output.chunks(1).collect();
        assert_eq!(click(&bytes), Some(PromptClick::ScreenPress));
    }

    #[test]
    fn a_mark_that_never_ends_is_dropped() {
        let mut marks = PromptMarks::default();
        marks.read(b"\x1b]133;A;");
        for _ in 0..100 {
            marks.read(&[b'x'; 100]);
        }
        assert!(marks.unfinished.is_empty());
    }
}
