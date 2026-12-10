//! The selected layer's particles: the simulation settings, where the
//! particles come from, and a video source's transport.

use std::time::Instant;

use super::UiCommand;
use crate::app::App;
use crate::effect::loader::EffectLoader;
use crate::gpu::GpuContext;
use crate::gpu::particle::splat_source::{self, SceneOptions};
use crate::gpu::particle::system::ParticleSystem;
use crate::gpu::particle::types::{ModelSampleDef, ParticleDef};
use crate::gpu::particle::{ParticleSource, SourceRequest};

#[derive(Debug, Clone, PartialEq)]
pub enum ParticleCommand {
    /// Change one simulation setting. A user effect's file is saved with it.
    Set(ParticleSetting),
    /// Take the particles from one of the built-in pictures, by name.
    SelectBuiltinImage(String),
    /// Ask for a picture file and take the particles from it.
    LoadImage,
    /// Ask for a video file. A build without video does nothing.
    LoadVideo,
    /// Ask for a 3D model file.
    LoadModel,
    /// Turn or relight the model the particles come from and sample it again.
    ModelPose(ModelSampleDef),
    /// Ask for a splat scene file.
    LoadSplatScene,
    /// Fetch the demo splat scene.
    DownloadSplatDemo,
    /// Take the particles from a camera, by name; `None` is the default
    /// camera. A build without the webcam does nothing.
    UseWebcam(Option<String>),
    /// A video source's transport.
    Video(VideoTransport),
    /// Stop a source decode that has not finished, by the number the loader
    /// gave it.
    CancelSourceLoad(usize),
}

/// One simulation setting with its new value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ParticleSetting {
    EmitRate(f32),
    BurstOnBeat(u32),
    Lifetime(f32),
    Speed(f32),
    Size(f32),
    Drag(f32),
    /// Points per trail; below 2 is no trail.
    TrailLength(u32),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VideoTransport {
    Playing(bool),
    Looping(bool),
    Speed(f32),
    /// Jump to a time in seconds.
    Seek(f64),
}

impl ParticleSetting {
    /// Write the value into the definition, which is what a save and a preset
    /// capture read.
    fn apply(self, def: &mut ParticleDef) {
        match self {
            Self::EmitRate(v) => def.emit_rate = v,
            Self::BurstOnBeat(v) => def.burst_on_beat = v,
            Self::Lifetime(v) => def.lifetime = v,
            Self::Speed(v) => def.initial_speed = v,
            Self::Size(v) => def.initial_size = v,
            Self::Drag(v) => def.drag = v,
            Self::TrailLength(v) => def.trail_length = v,
        }
    }
}

impl From<ParticleCommand> for UiCommand {
    fn from(c: ParticleCommand) -> Self {
        UiCommand::Particle(c)
    }
}

impl From<ParticleSetting> for UiCommand {
    fn from(s: ParticleSetting) -> Self {
        UiCommand::Particle(ParticleCommand::Set(s))
    }
}

impl From<VideoTransport> for UiCommand {
    fn from(t: VideoTransport) -> Self {
        UiCommand::Particle(ParticleCommand::Video(t))
    }
}

pub(super) fn apply(app: &mut App, command: ParticleCommand) {
    match command {
        ParticleCommand::Set(setting) => set(app, setting),
        ParticleCommand::SelectBuiltinImage(name) => {
            if app.particle_source_loader.is_loading() {
                return;
            }
            let path = crate::gpu::particle::builtin_raster_path(&name);
            if let Err(e) = app.particle_source_loader.load_image(path, request(app)) {
                log::error!("Failed to spawn particle source loader thread: {e}");
            }
            app.preset_store.mark_dirty();
        }
        ParticleCommand::LoadImage => {
            if app.particle_source_loader.is_loading() {
                return;
            }
            let opened = app.particle_source_loader.open_image_dialog(request(app));
            dialog_opened(app, opened);
        }
        ParticleCommand::LoadVideo => load_video(app),
        ParticleCommand::LoadModel => {
            if app.particle_source_loader.is_loading() {
                return;
            }
            let opened = app.particle_source_loader.open_model_dialog(request(app));
            dialog_opened(app, opened);
        }
        ParticleCommand::ModelPose(pose) => model_pose(app, &pose),
        ParticleCommand::LoadSplatScene => load_splat_scene(app),
        ParticleCommand::DownloadSplatDemo => {
            if app.splat_demo_download.is_none() {
                app.splat_demo_download = Some(splat_source::download_demo_scene("default"));
            }
        }
        ParticleCommand::UseWebcam(device) => use_webcam(app, device),
        ParticleCommand::Video(transport) => video(app, transport),
        ParticleCommand::CancelSourceLoad(index) => app.particle_source_loader.cancel(index),
    }
}

/// The selected layer's particle system, when it has one.
fn particles(app: &mut App) -> Option<&mut ParticleSystem> {
    app.layer_stack
        .active_mut()?
        .as_effect_mut()?
        .pass_executor
        .particle_system
        .as_mut()
}

/// A source request for the layer selected now. The layer rides with the
/// request, so the result lands there whichever layer is selected when the
/// dialog returns (#2012).
fn request(app: &App) -> SourceRequest {
    SourceRequest {
        layer_idx: app.layer_stack.active_layer,
        ..Default::default()
    }
}

fn dialog_opened(app: &mut App, opened: std::io::Result<()>) {
    if let Err(e) = opened {
        log::error!("Failed to spawn particle source dialog thread: {e}");
    }
    app.preset_store.mark_dirty();
}

#[cfg(feature = "video")]
fn load_video(app: &mut App) {
    if app.particle_source_loader.is_loading() {
        return;
    }
    let opened = app.particle_source_loader.open_video_dialog(request(app));
    dialog_opened(app, opened);
}

#[cfg(not(feature = "video"))]
fn load_video(_: &mut App) {}

fn set(app: &mut App, setting: ParticleSetting) {
    // The preset holds the particle settings, so an edit leaves it unsaved.
    app.preset_store.mark_dirty();
    // The trail length reallocates the trail buffer.
    let device = app.gpu.device.clone();
    let Some(effect) = app.layer_stack.active_mut().and_then(|l| l.as_effect_mut()) else {
        return;
    };
    let effect_index = effect.effect_index;
    let Some(ps) = effect.pass_executor.particle_system.as_mut() else {
        return;
    };
    setting.apply(&mut ps.def);
    match setting {
        ParticleSetting::EmitRate(v) => ps.emit_rate = v,
        ParticleSetting::BurstOnBeat(v) => ps.burst_on_beat = v,
        // The per-frame uniform sync then shows the new length live.
        ParticleSetting::TrailLength(v) => {
            ps.set_trail_length(&device, GpuContext::hdr_format(), v);
        }
        _ => {}
    }
    if let Some(index) = effect_index {
        let def = ps.def.clone();
        save_user_effect(app, index, def);
    }
}

/// Write the particle settings into a user effect's file. A built-in effect
/// keeps its change for the run only; a preset or a copy of the effect keeps
/// it for good.
fn save_user_effect(app: &mut App, index: usize, def: ParticleDef) {
    let Some(effect) = app.effect_loader.effects.get_mut(index) else {
        return;
    };
    if EffectLoader::is_builtin(effect) {
        return;
    }
    effect.particles = Some(def);
    let Some(path) = &effect.source_path else {
        return;
    };
    let Ok(json) = serde_json::to_string_pretty(effect) else {
        return;
    };
    if let Err(e) = std::fs::write(path, json) {
        log::error!("Effect save failed: {e}");
        app.status_error = Some((format!("Effect save failed: {e}"), Instant::now()));
    }
}

fn model_pose(app: &mut App, pose: &ModelSampleDef) {
    let (device, queue) = (app.gpu.device.clone(), app.gpu.queue.clone());
    if let Some(ps) = particles(app) {
        // Only a live model source samples again. A stale path here is what
        // put the model back over a picture the user had just loaded (#2011).
        if let ParticleSource::Model { path } = &ps.source {
            let path = path.clone();
            match ps.apply_model_source(&device, &queue, std::path::Path::new(&path), pose) {
                Ok(n) => log::info!("Re-sampled model at new pose: {n} particles"),
                Err(e) => log::warn!("Model re-sample failed: {e}"),
            }
        }
    }
    app.preset_store.mark_dirty();
}

fn load_splat_scene(app: &mut App) {
    if app.splat_loader.loading {
        return;
    }
    // The scene is loaded at the selected layer's particle count and splat
    // transform. The effect file stays as it is.
    let job = particles(app).and_then(|ps| {
        let splat = ps.def.splat.as_ref()?;
        Some((ps.max_particles, SceneOptions::from(splat)))
    });
    if let Some((target, options)) = job {
        app.splat_loader
            .open_dialog(target, options, app.layer_stack.active_layer);
        app.preset_store.mark_dirty();
    }
}

#[cfg(feature = "webcam")]
fn use_webcam(app: &mut App, device: Option<String>) {
    let layer = app.layer_stack.active_layer;
    if let Err(e) = app.set_particle_webcam(layer, device) {
        log::error!("Failed to start webcam: {e}");
        app.status_error = Some((format!("Webcam failed: {e}"), Instant::now()));
    }
    app.cleanup_webcam_if_unused();
    app.preset_store.mark_dirty();
}

#[cfg(not(feature = "webcam"))]
fn use_webcam(_: &mut App, _: Option<String>) {}

fn video(app: &mut App, transport: VideoTransport) {
    if let Some(ps) = particles(app) {
        match (transport, ps.source.playback_mut()) {
            (VideoTransport::Seek(secs), _) => ps.source.seek_to_secs(secs),
            (VideoTransport::Playing(v), Some(playback)) => playback.playing = v,
            (VideoTransport::Looping(v), Some(playback)) => playback.looping = v,
            (VideoTransport::Speed(v), Some(playback)) => playback.speed = v,
            (_, None) => {}
        }
    }
    // A preset holds the loop switch and the speed, and not the position.
    if matches!(
        transport,
        VideoTransport::Looping(_) | VideoTransport::Speed(_)
    ) {
        app.preset_store.mark_dirty();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A definition whose every field differs from what the settings below
    /// set.
    fn before() -> ParticleDef {
        let mut def: ParticleDef = serde_json::from_str(r#"{"emitter":{}}"#).unwrap();
        def.emit_rate = 100.0;
        def.burst_on_beat = 0;
        def.lifetime = 1.0;
        def.initial_speed = 0.1;
        def.initial_size = 0.01;
        def.drag = 0.9;
        def.trail_length = 0;
        def
    }

    // Each setting changes its own field and leaves the others as they were.
    #[test]
    fn each_setting_changes_its_own_field() {
        type Change = fn(&mut ParticleDef);
        let cases: [(ParticleSetting, Change); 7] = [
            (ParticleSetting::EmitRate(250.0), |d| d.emit_rate = 250.0),
            (ParticleSetting::BurstOnBeat(40), |d| d.burst_on_beat = 40),
            (ParticleSetting::Lifetime(3.5), |d| d.lifetime = 3.5),
            (ParticleSetting::Speed(0.7), |d| d.initial_speed = 0.7),
            (ParticleSetting::Size(0.05), |d| d.initial_size = 0.05),
            (ParticleSetting::Drag(0.5), |d| d.drag = 0.5),
            (ParticleSetting::TrailLength(16), |d| d.trail_length = 16),
        ];
        for (setting, change) in cases {
            let mut got = before();
            setting.apply(&mut got);
            let mut want = before();
            change(&mut want);
            assert_eq!(got, want, "{setting:?}");
            assert_ne!(got, before(), "{setting:?} changes the definition");
        }
    }
}
