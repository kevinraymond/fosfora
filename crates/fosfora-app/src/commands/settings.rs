//! The settings saved in `settings.json`, and what each change does to the
//! running app.

#[cfg(feature = "webcam")]
use std::time::Instant;

use super::UiCommand;
use crate::app::App;
use crate::settings::{AlphaOutputMode, BandScale, FlashLimit, ParticleQuality, RtmpStream};

#[derive(Debug, Clone, PartialEq)]
pub enum SettingsCommand {
    /// What the alpha channel carries, on screen and in every stream.
    OutputAlpha(AlphaOutputMode),
    /// The particle count scale. The selected layer's effect is loaded again
    /// at the new size.
    ParticleQuality(ParticleQuality),
    /// How the analyzer scales the bands. The audio pipeline is rebuilt.
    BandScale(BandScale),
    /// Save the input trim in dB. The slider has already set it live.
    InputTrim(f32),
    /// Save the audio-to-picture offset in ms. The slider has already set it
    /// live.
    SyncOffset(f32),
    /// Whether a lost audio device is opened again by itself.
    AutoReconnect(bool),
    FlashLimit(FlashLimit),
    /// The audio input by name; `None` is the system's default.
    AudioDevice(Option<String>),
    /// Save the structure tuning the audio thread holds now.
    SaveStructureTuning,
    /// Save the tempo settings the audio thread holds now.
    SaveTempo,
    /// A tour finished or was skipped, so it no longer starts by itself.
    TourDone(&'static str),
    /// Open cameras through FFmpeg or natively. A build without the webcam
    /// does nothing.
    WebcamThroughFfmpeg(bool),
    /// The RTMP streams offered as cameras. A build without the webcam does
    /// nothing.
    RtmpStreams(Vec<RtmpStream>),
}

impl From<SettingsCommand> for UiCommand {
    fn from(c: SettingsCommand) -> Self {
        UiCommand::Settings(c)
    }
}

/// Add a tour to the ones seen. False when it was there already.
fn record_tour(done: &mut Vec<String>, key: &str) -> bool {
    if done.iter().any(|k| k == key) {
        return false;
    }
    done.push(key.to_string());
    true
}

pub(super) fn apply(app: &mut App, command: SettingsCommand) {
    match command {
        SettingsCommand::OutputAlpha(mode) => app.settings.output_alpha = mode,
        SettingsCommand::ParticleQuality(quality) => {
            app.settings.particle_quality = quality;
            app.settings.save();
            // The particle buffers are sized when an effect loads.
            let active = app.layer_stack.active_layer;
            let effect = app
                .layer_stack
                .layers
                .get(active)
                .and_then(|l| l.effect_index());
            if let Some(effect) = effect {
                app.load_effect_on_layer(active, effect);
            }
            return;
        }
        SettingsCommand::BandScale(scale) => {
            app.settings.band_scale = scale;
            app.audio.set_band_scale(scale);
        }
        SettingsCommand::InputTrim(db) => app.settings.input_trim_db = db,
        SettingsCommand::SyncOffset(ms) => app.settings.sync_offset_ms = ms,
        SettingsCommand::AutoReconnect(on) => {
            app.settings.auto_reconnect = on;
            app.audio.set_auto_reconnect(on);
        }
        SettingsCommand::FlashLimit(limit) => app.settings.flash_limit = limit,
        SettingsCommand::AudioDevice(device) => {
            app.audio.switch_device(device.as_deref());
            app.settings.audio_device = device;
        }
        // The sliders reach the audio thread through the shared value, so
        // these two only copy what it holds into the settings.
        SettingsCommand::SaveStructureTuning => {
            app.settings.structure_tuning =
                *app.audio.tuning().lock().unwrap_or_else(|e| e.into_inner());
        }
        SettingsCommand::SaveTempo => {
            app.settings.tempo = app
                .audio
                .tempo()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .config;
        }
        SettingsCommand::TourDone(key) => {
            if !record_tour(&mut app.settings.tours_done, key) {
                return;
            }
        }
        SettingsCommand::WebcamThroughFfmpeg(on) => return webcam_through_ffmpeg(app, on),
        SettingsCommand::RtmpStreams(streams) => return rtmp_streams(app, streams),
    }
    app.settings.save();
}

#[cfg(feature = "webcam")]
fn webcam_through_ffmpeg(app: &mut App, on: bool) {
    if on && !crate::media::webcam_ffmpeg::ffmpeg_available() {
        app.status_error = Some((
            "FFmpeg not found in PATH. Install FFmpeg to use this feature.".into(),
            Instant::now(),
        ));
        return;
    }
    app.set_webcam_backend(on);
    let backend = if on { "FFmpeg" } else { "native" };
    let found = app.webcam_devices.len();
    log::info!("Webcam backend switched to {backend}, {found} device(s) found");
    app.status_error = Some((
        format!("Webcam: {backend} backend, {found} device(s) found"),
        Instant::now(),
    ));
}

#[cfg(not(feature = "webcam"))]
fn webcam_through_ffmpeg(_: &mut App, _: bool) {}

#[cfg(feature = "webcam")]
fn rtmp_streams(app: &mut App, streams: Vec<RtmpStream>) {
    app.set_rtmp_streams(streams);
}

#[cfg(not(feature = "webcam"))]
fn rtmp_streams(_: &mut App, _: Vec<RtmpStream>) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tour_is_recorded_once() {
        let mut done = vec!["first_run".to_string()];
        assert!(record_tour(&mut done, "trama"));
        assert_eq!(done, ["first_run", "trama"]);
        assert!(
            !record_tour(&mut done, "trama"),
            "a second time adds nothing"
        );
        assert_eq!(done, ["first_run", "trama"]);
    }
}
