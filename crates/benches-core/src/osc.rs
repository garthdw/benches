use memchr::memmem;

const START: &[u8] = b"\x1b]";
/// Longer than any sequence read here, so output that never ends one isn't gathered forever.
const LONGEST: usize = 1024;

/// The OSC sequences read from the raw output, for what libghostty keeps to itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Osc {
    PointerShape,
    PromptMark,
}

impl Osc {
    fn numbered(number: &[u8]) -> Option<Self> {
        match number {
            b"22" => Some(Self::PointerShape),
            b"133" => Some(Self::PromptMark),
            _ => None,
        }
    }
}

/// Finds every kind of `Osc` in one pass over the output, as each pass costs time in a flood.
#[derive(Default)]
pub(crate) struct OscScanner {
    /// The end of the last output, when it may be the start of a sequence.
    unfinished: Vec<u8>,
}

impl OscScanner {
    /// Calls `found` with each sequence's contents, which follow its number and semicolon.
    pub fn read(&mut self, output: &[u8], mut found: impl FnMut(Osc, &[u8])) {
        let joined;
        let mut rest = if self.unfinished.is_empty() {
            output
        } else {
            self.unfinished.extend_from_slice(output);
            joined = std::mem::take(&mut self.unfinished);
            &joined
        };
        while let Some(start) = memmem::find(rest, START) {
            let (_, sequence) = rest.split_at(start);
            let (_, body) = sequence.split_at(START.len());
            let digits = body.iter().take_while(|byte| byte.is_ascii_digit()).count();
            let (number, after) = body.split_at(digits);
            let after = match (after.split_first(), Osc::numbered(number)) {
                (Some((b';', contents)), Some(osc)) => memchr::memchr2(b'\x07', b'\x1b', contents)
                    .map(|end| {
                        let (contents, after) = contents.split_at(end);
                        found(osc, contents);
                        after
                    }),
                (Some(_), _) => Some(after),
                (None, _) => None,
            };
            let Some(after) = after else {
                if body.len() <= LONGEST {
                    self.unfinished = sequence.to_vec();
                }
                return;
            };
            rest = after;
        }
        if rest.ends_with(b"\x1b") {
            self.unfinished.push(b'\x1b');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(outputs: &[&[u8]]) -> Vec<(Osc, String)> {
        let mut scanner = OscScanner::default();
        let mut found = Vec::new();
        for output in outputs {
            scanner.read(output, |osc, contents| {
                found.push((osc, String::from_utf8_lossy(contents).into_owned()));
            });
        }
        found
    }

    #[test]
    fn sequences_are_found_among_others_wherever_the_output_splits() {
        let output =
            b"ok\x1b]133;A;cl=line\x1b\\$ \x1b[1m\x1b]8;;https://a.b\x07x\x1b]L\x1b]22;\x07\
            \x1b]2;133;A\x07\x1b]1337;A\x07\x1b]133\x07\x1b\x1b]22;text\x1b\\";
        let want = [
            (Osc::PromptMark, "A;cl=line".to_owned()),
            (Osc::PointerShape, String::new()),
            (Osc::PointerShape, "text".to_owned()),
        ];
        for split in 0..=output.len() {
            let (start, end) = output.split_at(split);
            assert_eq!(found(&[start, end]), want, "{split}");
        }
        let bytes: Vec<&[u8]> = output.chunks(1).collect();
        assert_eq!(found(&bytes), want);
    }

    #[test]
    fn a_sequence_that_never_ends_is_dropped() {
        for start in [&b"\x1b]133;A;"[..], b"\x1b]"] {
            let mut scanner = OscScanner::default();
            scanner.read(start, |osc, _| panic!("found {osc:?}"));
            for _ in 0..100 {
                scanner.read(&[b'1'; 100], |osc, _| panic!("found {osc:?}"));
            }
            assert!(scanner.unfinished.is_empty());
        }
    }

    #[test]
    fn a_long_sequence_of_another_kind_is_not_gathered() {
        let mut scanner = OscScanner::default();
        scanner.read(b"\x1b]52;c;aGk", |osc, _| panic!("found {osc:?}"));
        assert!(scanner.unfinished.is_empty());
    }
}
