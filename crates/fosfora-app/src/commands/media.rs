//! Media and camera layers: adding one, and the selected layer's transport,
//! camera and mirror.

use std::path::PathBuf;

use super::UiCommand;
use crate::app::App;
use crate::media::MediaLayer;
use crate::media::types::PlayDirection;

#[derive(Debug, Clone, PartialEq)]
pub enum MediaCommand {
    /// Ask for an image, GIF or video file and add it as a layer.
    AddLayer,
    /// Stop a decode that has not finished, by its place in the list of
    /// loads the panel was given.
    CancelLoad(usize),
    /// Add a camera layer on the camera a new layer takes. A build without
    /// the webcam does nothing, as with the three after it.
    AddWebcamLayer,
    /// Show another camera on the selected camera layer, by its place in the
    /// camera list.
    SwitchWebcam(u32),
    WebcamMirror(bool),
    /// Remove the selected camera layer.
    RemoveWebcamLayer,
    /// Play when paused, pause when playing.
    TogglePlaying,
    Looping(bool),
    Speed(f32),
    Direction(PlayDirection),
    /// Jump to a time in seconds.
    Seek(f64),
}

impl From<MediaCommand> for UiCommand {
    fn from(c: MediaCommand) -> Self {
        UiCommand::Media(c)
    }
}

pub(super) fn apply(app: &mut App, command: MediaCommand) {
    match command {
        MediaCommand::AddLayer => open_dialog(app),
        MediaCommand::CancelLoad(index) => app.cancel_media_load(index),
        MediaCommand::AddWebcamLayer => add_webcam_layer(app),
        MediaCommand::SwitchWebcam(index) => switch_webcam(app, index),
        MediaCommand::WebcamMirror(on) => webcam_mirror(app, on),
        MediaCommand::RemoveWebcamLayer => remove_webcam_layer(app),
        MediaCommand::TogglePlaying => {
            if let Some(m) = media(app) {
                m.transport.playing = !m.transport.playing;
            }
        }
        MediaCommand::Looping(on) => {
            if let Some(m) = media(app) {
                m.transport.looping = on;
            }
        }
        MediaCommand::Speed(speed) => {
            if let Some(m) = media(app) {
                m.transport.speed = speed;
            }
        }
        MediaCommand::Direction(direction) => {
            if let Some(m) = media(app) {
                m.transport.direction = direction;
            }
        }
        MediaCommand::Seek(secs) => {
            if let Some(m) = media(app) {
                m.seek_to_secs(secs);
            }
        }
    }
}

/// The selected layer, when it is a media layer.
fn media(app: &mut App) -> Option<&mut MediaLayer> {
    app.layer_stack.active_mut()?.as_media_mut()
}

const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "bmp", "webp"];

/// The file dialog for a new media layer, with the kinds this build can
/// decode.
fn dialog() -> rfd::FileDialog {
    #[cfg(feature = "video")]
    if crate::media::video::ffmpeg_available() {
        let video = crate::media::decoder::VIDEO_EXTENSIONS;
        let all: Vec<&str> = IMAGE_EXTENSIONS.iter().chain(video).copied().collect();
        return rfd::FileDialog::new()
            .add_filter("All Media", &all)
            .add_filter("Images", IMAGE_EXTENSIONS)
            .add_filter("Video", video);
    }
    rfd::FileDialog::new().add_filter("Images", IMAGE_EXTENSIONS)
}

/// Open the file dialog on its own thread, unless one is open already.
/// [`App::poll_media_dialog`] takes the answer.
fn open_dialog(app: &mut App) {
    if app.media_dialog.is_some() {
        return;
    }
    let (tx, rx) = crossbeam_channel::bounded::<PathBuf>(1);
    let spawned = std::thread::Builder::new()
        .name("file-dialog".into())
        .spawn(move || {
            if let Some(path) = dialog().pick_file() {
                let _ = tx.send(path);
            }
        });
    match spawned {
        Ok(_) => app.media_dialog = Some(rx),
        Err(e) => log::error!("Failed to spawn file dialog thread: {e}"),
    }
}

impl App {
    /// Start decoding the file the media dialog returned, if it has
    /// answered. A cancelled dialog is forgotten.
    pub fn poll_media_dialog(&mut self) {
        let Some(rx) = &self.media_dialog else {
            return;
        };
        match rx.try_recv() {
            Ok(path) => {
                self.media_dialog = None;
                self.start_media_layer(path);
            }
            // The dialog was cancelled: its thread ended without an answer.
            Err(crossbeam_channel::TryRecvError::Disconnected) => self.media_dialog = None,
            Err(crossbeam_channel::TryRecvError::Empty) => {}
        }
    }
}

#[cfg(feature = "webcam")]
fn add_webcam_layer(app: &mut App) {
    // Listed afresh, so a camera plugged in or a virtual camera started
    // since launch can be added.
    app.refresh_webcam_devices();
    match app.webcam_for_new_layer() {
        Some(name) => {
            app.add_webcam_layer(&name);
            app.preset_store.mark_dirty();
        }
        None => {
            app.status_error = Some(("No camera found".into(), std::time::Instant::now()));
        }
    }
}

/// Other layers keep their cameras: each camera has its own capture.
#[cfg(feature = "webcam")]
fn switch_webcam(app: &mut App, index: u32) {
    let started = app
        .webcam_device_name(index)
        .ok_or_else(|| "Camera is no longer connected".to_string())
        .and_then(|name| app.ensure_webcam(&name).map(|_| name));
    match started {
        Ok(name) => {
            if let Some(m) = media(app).filter(|m| m.is_live()) {
                m.set_live_device(&name);
            }
            // The pick becomes the default camera too, unless that would
            // move a particle source or an obstacle to another camera.
            if !app.default_webcam_in_use() {
                app.set_default_webcam(index);
            }
            app.cleanup_webcam_if_unused();
            app.preset_store.mark_dirty();
        }
        Err(e) => {
            log::error!("Failed to switch webcam device: {e}");
            app.status_error = Some((format!("Camera failed: {e}"), std::time::Instant::now()));
            app.refresh_webcam_devices();
        }
    }
}

#[cfg(feature = "webcam")]
fn webcam_mirror(app: &mut App, on: bool) {
    let queue = app.gpu.queue.clone();
    if let Some(m) = media(app) {
        m.set_mirror(&queue, on);
    }
}

/// The layer's camera stops unless another layer shows it too.
#[cfg(feature = "webcam")]
fn remove_webcam_layer(app: &mut App) {
    let active = app.layer_stack.active_layer;
    app.remove_layer(active);
    app.sync_active_layer();
    app.cleanup_webcam_if_unused();
    app.preset_store.mark_dirty();
}

#[cfg(not(feature = "webcam"))]
fn add_webcam_layer(_: &mut App) {}
#[cfg(not(feature = "webcam"))]
fn switch_webcam(_: &mut App, _: u32) {}
#[cfg(not(feature = "webcam"))]
fn webcam_mirror(_: &mut App, _: bool) {}
#[cfg(not(feature = "webcam"))]
fn remove_webcam_layer(_: &mut App) {}
