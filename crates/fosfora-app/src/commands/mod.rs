//! What the interface asks the app to do.
//!
//! A panel calls [`send`] with a [`UiCommand`]. The frontend takes the queued
//! commands once the interface is drawn and hands each to [`App::apply`]. The
//! queue has one key and one type, so a request cannot be lost to a mistyped
//! key or to a reader that expects another type.
//!
//! The string-keyed requests in `main.rs` move here one area at a time (GH
//! #144). Until they all have, `main.rs` takes each area's commands with
//! [`take_where`] at the place it used to read that area's keys, which keeps
//! the order of work within a frame.

mod appearance;
mod effect;
mod layer;
#[cfg(feature = "link")]
mod link;
mod media;
mod morph;
mod obstacle;
mod output;
mod particle;
mod preset;
mod recording;
mod scene;
mod settings;
mod sim;
mod window;

pub use appearance::AppearanceCommand;
pub use effect::EffectCommand;
pub use layer::LayerCommand;
#[cfg(feature = "link")]
pub use link::LinkCommand;
pub use media::MediaCommand;
pub use morph::MorphCommand;
pub use obstacle::{ObstacleCommand, ObstacleSetting};
pub use output::{OutputCommand, Stream};
pub use particle::{ParticleCommand, ParticleSetting, VideoTransport};
pub use preset::PresetCommand;
pub use recording::{RecordingCommand, RecordingSetting};
pub use scene::{SceneCommand, TimelineEdit};
pub use settings::SettingsCommand;
pub use sim::SimCommand;
pub use window::WindowCommand;

use crate::app::App;

/// One request from the interface.
#[derive(Debug, Clone, PartialEq)]
pub enum UiCommand {
    Appearance(AppearanceCommand),
    Effect(EffectCommand),
    Layer(LayerCommand),
    #[cfg(feature = "link")]
    Link(LinkCommand),
    Media(MediaCommand),
    Morph(MorphCommand),
    Obstacle(ObstacleCommand),
    Output(OutputCommand),
    Particle(ParticleCommand),
    Preset(PresetCommand),
    Recording(RecordingCommand),
    Scene(SceneCommand),
    Settings(SettingsCommand),
    Sim(SimCommand),
    Window(WindowCommand),
}

/// The commands sent since the last take, oldest first.
#[derive(Clone, Default)]
struct Queue(Vec<UiCommand>);

fn queue_id() -> egui::Id {
    egui::Id::new("ui_commands")
}

/// Queue a command for the app.
pub fn send(ctx: &egui::Context, command: impl Into<UiCommand>) {
    let command = command.into();
    ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<Queue>(queue_id())
            .0
            .push(command);
    });
}

/// Take the queued commands `pick` accepts, in the order they were sent.
/// The others stay queued, in their order.
pub fn take_where(ctx: &egui::Context, mut pick: impl FnMut(&UiCommand) -> bool) -> Vec<UiCommand> {
    ctx.data_mut(|d| {
        let queue = &mut d.get_temp_mut_or_default::<Queue>(queue_id()).0;
        let (taken, kept) = std::mem::take(queue).into_iter().partition(|c| pick(c));
        *queue = kept;
        taken
    })
}

/// Is a command `pick` accepts queued? For tests, which look before the
/// frontend takes it.
#[cfg(test)]
pub(crate) fn any_queued(ctx: &egui::Context, pick: impl FnMut(&UiCommand) -> bool) -> bool {
    ctx.data(|d| {
        d.get_temp::<Queue>(queue_id())
            .is_some_and(|q| q.0.iter().any(pick))
    })
}

impl App {
    /// Carry out one request from the interface.
    pub fn apply(&mut self, command: UiCommand) {
        match command {
            UiCommand::Appearance(c) => appearance::apply(self, c),
            UiCommand::Effect(c) => effect::apply(self, c),
            UiCommand::Layer(c) => layer::apply(self, c),
            #[cfg(feature = "link")]
            UiCommand::Link(c) => link::apply(self, c),
            UiCommand::Media(c) => media::apply(self, c),
            UiCommand::Morph(c) => morph::apply(self, c),
            UiCommand::Obstacle(c) => obstacle::apply(self, c),
            UiCommand::Output(c) => output::apply(self, c),
            UiCommand::Particle(c) => particle::apply(self, c),
            UiCommand::Preset(c) => preset::apply(self, c),
            UiCommand::Recording(c) => recording::apply(self, c),
            UiCommand::Scene(c) => scene::apply(self, c),
            UiCommand::Settings(c) => settings::apply(self, c),
            UiCommand::Sim(c) => sim::apply(self, c),
            UiCommand::Window(c) => {
                log::warn!("{c:?} reached App::apply; the frontend takes window commands");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fps(n: u32) -> UiCommand {
        RecordingSetting::Fps(n).into()
    }

    #[test]
    fn commands_come_back_in_the_order_sent() {
        let ctx = egui::Context::default();
        send(&ctx, RecordingSetting::Fps(30));
        send(&ctx, RecordingCommand::Toggle);
        send(&ctx, RecordingSetting::Fps(60));
        assert_eq!(
            take_where(&ctx, |_| true),
            vec![fps(30), RecordingCommand::Toggle.into(), fps(60)]
        );
        assert_eq!(take_where(&ctx, |_| true), vec![]);
    }

    #[test]
    fn a_take_leaves_what_it_did_not_pick() {
        let ctx = egui::Context::default();
        send(&ctx, RecordingSetting::Fps(30));
        send(&ctx, RecordingCommand::Toggle);
        send(&ctx, RecordingSetting::Fps(60));
        let toggle = UiCommand::from(RecordingCommand::Toggle);
        assert_eq!(take_where(&ctx, |c| *c == toggle), vec![toggle.clone()]);
        assert_eq!(take_where(&ctx, |_| true), vec![fps(30), fps(60)]);
    }
}
