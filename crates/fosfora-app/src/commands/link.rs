//! Ableton Link: the session switch, the role, the bar length and transport.

use super::UiCommand;
use crate::app::App;
use crate::link::LinkMode;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LinkCommand {
    SetEnabled(bool),
    Mode(LinkMode),
    /// The bar length in beats.
    Quantum(f64),
    /// Whether the scene timeline starts and stops with the session.
    StartStopSync(bool),
}

impl From<LinkCommand> for UiCommand {
    fn from(c: LinkCommand) -> Self {
        UiCommand::Link(c)
    }
}

pub(super) fn apply(app: &mut App, command: LinkCommand) {
    match command {
        LinkCommand::SetEnabled(on) => app.link.set_enabled(on),
        LinkCommand::Mode(mode) => app.link.set_mode(mode),
        LinkCommand::Quantum(beats) => app.link.set_quantum(beats),
        LinkCommand::StartStopSync(on) => app.link.set_start_stop_sync(on),
    }
}
