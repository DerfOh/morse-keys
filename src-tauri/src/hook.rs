//! What every platform's key hook reports back to the app.

use crate::config::Role;

#[derive(Clone, Debug)]
pub enum Status {
    /// The hook could not be installed: a system permission is missing.
    NoPermission,
    /// Morse keying switched on or off.
    Active(bool),
    /// A key was pressed while waiting to assign one (None = cancelled).
    Captured(Target, Option<String>),
}

/// What a captured key press is being assigned to.
#[derive(Clone, Copy, Debug)]
pub enum Target {
    Role(Role),
    Toggle,
}
