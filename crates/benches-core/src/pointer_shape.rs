use libghostty_vt::mouse;

/// Tracks whether the program picked the pointer's shape (OSC 22). libghostty holds the shape,
/// but gives `Text` both when a program asked for it and when none did.
#[derive(Default)]
pub(crate) struct PointerShape {
    picked: bool,
    tracking: bool,
}

impl PointerShape {
    /// Takes whether the program tracks the mouse. As in Ghostty, a change drops the shape.
    pub fn track(&mut self, tracking: bool) {
        if std::mem::replace(&mut self.tracking, tracking) != tracking {
            self.picked = false;
        }
    }

    /// Reads the contents of an OSC 22.
    pub fn read(&mut self, name: &[u8]) {
        // Kitty's queries and its stack start with a symbol, and libghostty ignores them.
        if name.first().is_none_or(u8::is_ascii_alphabetic) {
            self.picked = !name.is_empty();
        }
    }

    pub fn picked(&self, shape: mouse::Shape) -> Option<mouse::Shape> {
        self.picked.then_some(shape)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_picked(shape: &PointerShape) -> bool {
        shape.picked(mouse::Shape::Text).is_some()
    }

    #[test]
    fn a_shape_lasts_until_it_is_reset_or_mouse_tracking_changes() {
        let mut shape = PointerShape::default();
        assert!(!is_picked(&shape));
        shape.read(b"text");
        shape.track(false);
        assert!(is_picked(&shape));
        shape.read(b"");
        assert!(!is_picked(&shape));
        shape.read(b"text");
        shape.track(true);
        assert!(!is_picked(&shape));
    }

    #[test]
    fn kittys_queries_change_nothing() {
        let mut shape = PointerShape::default();
        shape.read(b"?__current__");
        assert!(!is_picked(&shape));
        shape.read(b"text");
        shape.read(b"?__current__");
        assert!(is_picked(&shape));
    }
}
