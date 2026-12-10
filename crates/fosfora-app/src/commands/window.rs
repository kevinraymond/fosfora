//! What only the frontend can do: it has the event loop and the windows.
//! The frontend takes these from the queue itself. [`App::apply`] does not
//! carry them out.
//!
//! [`App::apply`]: crate::app::App::apply

use super::UiCommand;

#[derive(Debug, Clone, PartialEq)]
pub enum WindowCommand {
    /// The quit dialog's Quit.
    Quit,
    /// Hide the interface and leave the output, as F does.
    HideInterface,
    /// Open the output window on a display, by its place in the display
    /// list (#3122).
    OpenOutput(usize),
    CloseOutput,
}

impl From<WindowCommand> for UiCommand {
    fn from(c: WindowCommand) -> Self {
        UiCommand::Window(c)
    }
}
