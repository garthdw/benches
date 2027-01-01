//! The projects and what can be done in them, shared by every window and knowing nothing of any.

pub mod action;
pub mod config;
pub mod contributions;
pub mod dock;
pub mod fleet;
pub mod jump;
pub mod keymap;
pub mod row_icons;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod work;
pub mod workspace;
