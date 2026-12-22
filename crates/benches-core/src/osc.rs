use memchr::memmem;

/// Longer than any sequence read here, so output that never ends one isn't gathered forever.
const LONGEST: usize = 1024;

/// Finds one kind of OSC sequence in the raw output, for what libghostty keeps to itself.
pub(crate) struct OscScanner {
    prefix: &'static [u8],
    /// The end of the last output, when it may be the start of a sequence.
    unfinished: Vec<u8>,
}

impl OscScanner {
    /// `prefix` runs from the escape to the semicolon after the number.
    pub fn new(prefix: &'static [u8]) -> Self {
        Self {
            prefix,
            unfinished: Vec::new(),
        }
    }

    /// Calls `found` with each sequence, without its prefix and terminator.
    pub fn read(&mut self, output: &[u8], mut found: impl FnMut(&[u8])) {
        let joined;
        let mut rest = if self.unfinished.is_empty() {
            output
        } else {
            self.unfinished.extend_from_slice(output);
            joined = std::mem::take(&mut self.unfinished);
            &joined
        };
        while let Some(start) = memmem::find(rest, self.prefix) {
            let (_, from_prefix) = rest.split_at(start);
            let (_, sequence) = from_prefix.split_at(self.prefix.len());
            let Some(end) = memchr::memchr2(b'\x07', b'\x1b', sequence) else {
                if sequence.len() <= LONGEST {
                    self.unfinished = from_prefix.to_vec();
                }
                return;
            };
            let (sequence, after) = sequence.split_at(end);
            found(sequence);
            rest = after;
        }
        if let Some(length) = (1..self.prefix.len())
            .rev()
            .find(|&length| rest.ends_with(&self.prefix[..length]))
        {
            self.unfinished = self.prefix[..length].to_vec();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sequence_that_never_ends_is_dropped() {
        let mut scanner = OscScanner::new(b"\x1b]133;");
        let mut found = 0;
        scanner.read(b"\x1b]133;A;", |_| found += 1);
        for _ in 0..100 {
            scanner.read(&[b'x'; 100], |_| found += 1);
        }
        assert!(scanner.unfinished.is_empty());
        assert_eq!(found, 0);
    }
}
