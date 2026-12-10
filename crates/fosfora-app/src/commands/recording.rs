//! Recording: start and stop, and the settings saved in `recording.json`.

use std::time::Instant;

use super::UiCommand;
use crate::app::App;
use crate::gpu::types::OutputResolution;
use crate::recording::encoder::AudioSource;
use crate::recording::types::{Container, RecordingConfig, VideoCodec};

#[derive(Debug, Clone, PartialEq)]
pub enum RecordingCommand {
    /// Start recording, or stop the recording that is running.
    Toggle,
    /// Change one setting and save the settings file.
    Set(RecordingSetting),
}

/// One recording setting with its new value.
#[derive(Debug, Clone, PartialEq)]
pub enum RecordingSetting {
    Codec(VideoCodec),
    Resolution(OutputResolution),
    Fps(u32),
    /// The encoder's constant-quality value; lower is the better picture.
    Quality(u32),
    Container(Container),
    PreferHardware(bool),
    RecordAudio(bool),
}

impl RecordingSetting {
    fn apply(self, config: &mut RecordingConfig) {
        match self {
            Self::Codec(v) => config.codec = v,
            Self::Resolution(v) => config.resolution = v,
            Self::Fps(v) => config.fps = v,
            Self::Quality(v) => config.quality = v,
            Self::Container(v) => config.container = v,
            Self::PreferHardware(v) => config.use_hw_encoder = v,
            Self::RecordAudio(v) => config.record_audio = v,
        }
    }
}

impl From<RecordingCommand> for UiCommand {
    fn from(c: RecordingCommand) -> Self {
        UiCommand::Recording(c)
    }
}

impl From<RecordingSetting> for UiCommand {
    fn from(s: RecordingSetting) -> Self {
        UiCommand::Recording(RecordingCommand::Set(s))
    }
}

pub(super) fn apply(app: &mut App, command: RecordingCommand) {
    match command {
        RecordingCommand::Toggle => toggle(app),
        RecordingCommand::Set(setting) => {
            setting.apply(&mut app.recording.config);
            app.recording.config.save();
        }
    }
}

fn toggle(app: &mut App) {
    if app.recording.is_recording() {
        app.recording.stop();
        return;
    }
    let audio_source = app.audio.active.then(|| AudioSource {
        ring: app.audio.recording_ring.clone(),
        sample_rate: app.audio.recording_rate,
    });
    let (width, height) = app.render_size();
    if let Err(e) =
        app.recording
            .start(&app.gpu.device, app.gpu.format, width, height, audio_source)
    {
        log::error!("Failed to start recording: {e}");
        app.status_error = Some((format!("Recording failed to start: {e}"), Instant::now()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A config whose every field differs from what the settings below set.
    fn before() -> RecordingConfig {
        RecordingConfig {
            codec: VideoCodec::H264,
            resolution: OutputResolution::Match,
            fps: 30,
            quality: 23,
            container: Container::Mp4,
            use_hw_encoder: false,
            record_audio: false,
            ..RecordingConfig::default()
        }
    }

    fn set(setting: RecordingSetting) -> RecordingConfig {
        let mut config = before();
        setting.apply(&mut config);
        config
    }

    // Each setting changes its own field and leaves the others as they were.
    #[test]
    fn each_setting_changes_its_own_field() {
        let b = before();
        assert_eq!(
            set(RecordingSetting::Codec(VideoCodec::AV1)),
            RecordingConfig {
                codec: VideoCodec::AV1,
                ..b.clone()
            }
        );
        assert_eq!(
            set(RecordingSetting::Resolution(OutputResolution::Res720p)),
            RecordingConfig {
                resolution: OutputResolution::Res720p,
                ..b.clone()
            }
        );
        assert_eq!(
            set(RecordingSetting::Fps(60)),
            RecordingConfig {
                fps: 60,
                ..b.clone()
            }
        );
        assert_eq!(
            set(RecordingSetting::Quality(31)),
            RecordingConfig {
                quality: 31,
                ..b.clone()
            }
        );
        assert_eq!(
            set(RecordingSetting::Container(Container::Mkv)),
            RecordingConfig {
                container: Container::Mkv,
                ..b.clone()
            }
        );
        assert_eq!(
            set(RecordingSetting::PreferHardware(true)),
            RecordingConfig {
                use_hw_encoder: true,
                ..b.clone()
            }
        );
        assert_eq!(
            set(RecordingSetting::RecordAudio(true)),
            RecordingConfig {
                record_audio: true,
                ..b
            }
        );
    }
}
