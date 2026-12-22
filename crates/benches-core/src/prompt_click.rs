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
    /// What the contents of an OSC 133 ask for.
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

/// What the shell's prompt marks say about clicks, which libghostty keeps to itself.
#[derive(Default)]
pub(crate) struct PromptMarks {
    pub click: Option<PromptClick>,
}

impl PromptMarks {
    /// Reads the contents of an OSC 133.
    pub fn read(&mut self, mark: &[u8]) {
        // A later mark without the option, such as a nested shell's, leaves it set, as in Ghostty.
        self.click = PromptClick::parse(mark).or(self.click);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn click(contents: &[&[u8]]) -> Option<PromptClick> {
        let mut marks = PromptMarks::default();
        for mark in contents {
            marks.read(mark);
        }
        marks.click
    }

    #[test]
    fn a_prompt_mark_says_how_to_report_clicks() {
        let asked = [
            (&b"A;click_events=1"[..], Some(PromptClick::ScreenPress)),
            (b"A;click_events=2", Some(PromptClick::PromptPress)),
            (b"A;redraw=last;cl=line;aid=7", Some(PromptClick::Arrows)),
            (b"N;cl=m", Some(PromptClick::Arrows)),
            (b"A;cl=line;click_events=1", Some(PromptClick::ScreenPress)),
            (b"A;click_events=0", None),
            (b"A", None),
            (b"C;cl=line", None),
        ];
        for (mark, want) in asked {
            assert_eq!(click(&[mark]), want, "{}", mark.escape_ascii());
        }
    }

    #[test]
    fn the_last_mark_with_an_option_counts() {
        assert_eq!(
            click(&[b"A;cl=line", b"B", b"A"]),
            Some(PromptClick::Arrows)
        );
        assert_eq!(
            click(&[b"A;cl=line", b"B", b"A;click_events=1"]),
            Some(PromptClick::ScreenPress)
        );
    }
}
