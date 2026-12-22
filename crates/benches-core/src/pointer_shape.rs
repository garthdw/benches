use libghostty_vt::mouse;

use crate::osc::OscScanner;

/// Tracks whether the program picked the pointer's shape (OSC 22). libghostty holds the shape,
/// but gives `Text` both when a program asked for it and when none did.
pub(crate) struct PointerShape {
    scanner: OscScanner,
    picked: bool,
    tracking: bool,
}

impl Default for PointerShape {
    fn default() -> Self {
        Self {
            scanner: OscScanner::new(b"\x1b]22;"),
            picked: false,
            tracking: false,
        }
    }
}

impl PointerShape {
    /// `tracking` is whether the program tracks the mouse after `output`.
    pub fn read(&mut self, output: &[u8], tracking: bool) {
        // As in Ghostty, turning mouse tracking on or off drops the shape.
        if std::mem::replace(&mut self.tracking, tracking) != tracking {
            self.picked = false;
        }
        self.scanner.read(output, |name| {
            // Kitty's queries and its stack start with a symbol, and libghostty ignores them.
            if name.first().is_none_or(u8::is_ascii_alphabetic) {
                self.picked = !name.is_empty();
            }
        });
    }

    pub fn picked(&self, shape: mouse::Shape) -> Option<mouse::Shape> {
        self.picked.then_some(shape)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether a shape is picked after `outputs`, each with whether it leaves the mouse tracked.
    fn picks(outputs: &[(&str, bool)]) -> bool {
        let mut shape = PointerShape::default();
        for (output, tracking) in outputs {
            shape.read(output.as_bytes(), *tracking);
        }
        shape.picked(mouse::Shape::Text).is_some()
    }

    #[test]
    fn a_shape_lasts_until_it_is_reset_or_mouse_tracking_changes() {
        let text = "\x1b]22;text\x07";
        assert!(!picks(&[("$ ", false)]));
        assert!(picks(&[(text, false), ("$ ", false)]));
        assert!(!picks(&[(text, false), ("\x1b]22;\x07", false)]));
        assert!(picks(&[(text, true)]));
        assert!(!picks(&[(text, true), ("\x1b[?1000l", false)]));
    }

    #[test]
    fn a_shape_split_across_outputs_is_picked() {
        assert!(picks(&[("\x1b]22;te", false), ("xt\x07", false)]));
    }

    #[test]
    fn kittys_queries_pick_nothing() {
        assert!(!picks(&[("\x1b]22;?__current__\x07", false)]));
    }
}
