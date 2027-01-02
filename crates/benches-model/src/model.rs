//! What the app knows, and what its commands and shortcuts are, without the views or what runs them.

pub mod action;
pub mod contributions;
pub mod dock;
pub mod fleet;
pub mod jump;
pub mod keymap;
pub mod palette_state;
pub mod row_icons;
pub mod secure_input;
pub mod state;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod work;
pub mod workspace;
