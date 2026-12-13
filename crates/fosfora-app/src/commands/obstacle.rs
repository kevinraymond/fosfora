//! The obstacle the selected layer's particles collide with: its settings,
//! where its shape comes from, and the water and fluid over it.

use std::path::{Path, PathBuf};

use crossbeam_channel::{Receiver, TryRecvError};

use super::UiCommand;
use super::sim::system;
use crate::app::App;
use crate::gpu::particle::system::ParticleSystem;
use crate::gpu::particle::{ObstacleFit, ObstacleMode};

#[derive(Debug, Clone, PartialEq)]
pub enum ObstacleCommand {
    Set(ObstacleSetting),
    /// Ask for a picture and use it as the obstacle.
    LoadImage,
    /// Ask for a video and use it as the obstacle. A build without video
    /// does nothing.
    LoadVideo,
    /// Ask for a 3D model and use it as the obstacle.
    LoadModel,
    /// Use the camera as the obstacle. A build without the webcam does
    /// nothing.
    UseWebcam,
    /// Use the camera's estimated depth as the obstacle. A build without
    /// depth does nothing, as with the download after it.
    UseDepth,
    DownloadDepthModel,
    Clear,
    /// Use another camera, by its place in the camera list.
    SwitchWebcam(u32),
}

/// One obstacle setting and its new value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ObstacleSetting {
    Enabled(bool),
    Mode(ObstacleMode),
    Fit(ObstacleFit),
    Threshold(f32),
    Elasticity(f32),
    WaterEnabled(bool),
    WaterLevel(f32),
    WaterSource(f32),
    WaterDrain(f32),
    WaterFlux(f32),
    ModelSpin(f32),
    ModelDisplay(f32),
    FluidEnabled(bool),
    FluidSpeed(f32),
    FluidCoupling(f32),
    FluidVorticity(f32),
    FluidViscosity(f32),
    FluidGrid(u32),
}

impl From<ObstacleCommand> for UiCommand {
    fn from(c: ObstacleCommand) -> Self {
        UiCommand::Obstacle(c)
    }
}

impl From<ObstacleSetting> for UiCommand {
    fn from(s: ObstacleSetting) -> Self {
        UiCommand::Obstacle(ObstacleCommand::Set(s))
    }
}

const IMAGE_EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "webp", "bmp"];
/// A mesh (`.glb`, `.gltf`) or a point cloud (`.ply`, `.splat`), #1851.
const MODEL_EXTENSIONS: [&str; 4] = ["glb", "gltf", "ply", "splat"];

pub(super) fn apply(app: &mut App, command: ObstacleCommand) {
    use ObstacleCommand as C;
    if let C::SwitchWebcam(index) = command {
        return switch_webcam(app, index);
    }
    app.preset_store.mark_dirty();
    // The rest act on the selected layer's particles.
    if system(&mut app.layer_stack).is_none() {
        return;
    }
    match command {
        C::Set(setting) => {
            if let Some(ps) = system(&mut app.layer_stack) {
                setting.apply(ps);
            }
        }
        C::LoadImage => open_dialog(app, "obstacle-dialog", "Images", &IMAGE_EXTENSIONS),
        C::LoadModel => open_dialog(app, "obstacle-model-dialog", "3D model", &MODEL_EXTENSIONS),
        C::LoadVideo => load_video(app),
        C::UseWebcam => use_webcam(app),
        C::UseDepth => use_depth(app),
        C::DownloadDepthModel => download_depth_model(app),
        C::Clear => {
            if let Some(ps) = system(&mut app.layer_stack) {
                ps.clear_obstacle(&app.gpu.device, &app.gpu.queue);
            }
            release_camera(app);
        }
        C::SwitchWebcam(_) => {}
    }
}

impl ObstacleSetting {
    fn apply(self, ps: &mut ParticleSystem) {
        use ObstacleSetting as S;
        match self {
            S::Enabled(on) => ps.obstacle_enabled = on,
            S::Mode(mode) => ps.obstacle_mode = mode,
            S::Fit(fit) => ps.obstacle_fit = fit,
            S::Threshold(v) => ps.obstacle_threshold = v,
            S::Elasticity(v) => ps.obstacle_elasticity = v,
            S::WaterEnabled(on) => ps.obstacle_water_enabled = on,
            S::WaterLevel(v) => ps.obstacle_water_params.level_scale = v,
            S::WaterSource(v) => ps.obstacle_water_params.source_rate = v,
            S::WaterDrain(v) => ps.obstacle_water_params.drain = v,
            S::WaterFlux(v) => ps.obstacle_water_params.flux_gain = v,
            S::ModelSpin(v) => ps.obstacle_model_spin = v,
            S::ModelDisplay(v) => ps.obstacle_model_display = v,
            S::FluidEnabled(on) => ps.obstacle_fluid_enabled = on,
            S::FluidSpeed(v) => ps.obstacle_fluid_params.flow_speed = v,
            S::FluidCoupling(v) => ps.obstacle_fluid_coupling = v,
            S::FluidVorticity(v) => ps.obstacle_fluid_params.vorticity = v,
            S::FluidViscosity(v) => ps.obstacle_fluid_params.viscosity = v,
            S::FluidGrid(g) => ps.obstacle_fluid_grid = g,
        }
    }
}

/// Stop the depth thread, and the camera when nothing else shows it. The
/// obstacle has left the camera for another source, or for none.
fn release_camera(app: &mut App) {
    #[cfg(feature = "depth")]
    {
        app.depth_thread = None;
    }
    #[cfg(feature = "webcam")]
    app.cleanup_webcam_if_unused();
    #[cfg(not(any(feature = "depth", feature = "webcam")))]
    let _ = app;
}

/// Ask for a file on a thread of its own. One dialog at a time.
fn open_dialog(app: &mut App, thread: &str, filter: &'static str, extensions: &'static [&str]) {
    if app.obstacle_dialog.is_some() {
        return;
    }
    let (tx, rx) = crossbeam_channel::bounded::<PathBuf>(1);
    let spawned = std::thread::Builder::new()
        .name(thread.into())
        .spawn(move || {
            let dialog = rfd::FileDialog::new().add_filter(filter, extensions);
            if let Some(path) = dialog.pick_file() {
                let _ = tx.send(path);
            }
        });
    match spawned {
        Ok(_) => app.obstacle_dialog = Some(rx),
        Err(e) => log::error!("Failed to spawn the obstacle dialog thread: {e}"),
    }
}

/// What a file dialog has said so far.
#[derive(Debug, PartialEq)]
enum Answer {
    Waiting,
    /// Its thread ended without a file.
    Cancelled,
    Picked(PathBuf),
}

fn answer(rx: &Receiver<PathBuf>) -> Answer {
    match rx.try_recv() {
        Ok(path) => Answer::Picked(path),
        Err(TryRecvError::Empty) => Answer::Waiting,
        Err(TryRecvError::Disconnected) => Answer::Cancelled,
    }
}

/// Is this a 3D model, by its extension? Any other file is read as a picture.
fn is_model(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| MODEL_EXTENSIONS.contains(&e.to_lowercase().as_str()))
}

impl App {
    /// Use the file the obstacle dialog returned, if it has answered. A
    /// cancelled dialog is forgotten, so the next one can open.
    pub fn poll_obstacle_dialog(&mut self) {
        let Some(rx) = &self.obstacle_dialog else {
            return;
        };
        let path = match answer(rx) {
            Answer::Waiting => return,
            Answer::Cancelled => {
                self.obstacle_dialog = None;
                return;
            }
            Answer::Picked(path) => path,
        };
        self.obstacle_dialog = None;
        if is_model(&path) {
            self.load_obstacle_model(&path);
        } else {
            self.load_obstacle_image(&path);
        }
        release_camera(self);
        self.preset_store.mark_dirty();
    }

    fn load_obstacle_model(&mut self, path: &Path) {
        let Some(ps) = system(&mut self.layer_stack) else {
            return;
        };
        match ps.set_obstacle_model(&self.gpu.device, path) {
            Ok(_) => log::info!("Loaded obstacle model: {}", path.display()),
            Err(e) => {
                log::error!("Failed to load obstacle model: {e}");
                self.status_error =
                    Some((format!("Model load failed: {e}"), std::time::Instant::now()));
            }
        }
    }

    fn load_obstacle_image(&mut self, path: &Path) {
        let rgba = match image::open(path) {
            Ok(img) => img.to_rgba8(),
            Err(e) => {
                log::error!("Failed to load obstacle image: {e}");
                return;
            }
        };
        let (w, h) = rgba.dimensions();
        if let Some(ps) = system(&mut self.layer_stack) {
            ps.set_obstacle_image(
                &self.gpu.device,
                &self.gpu.queue,
                &rgba,
                w,
                h,
                Some(path.to_string_lossy().to_string()),
            );
        }
    }
}

/// The dialog and the decode both run on the loader's thread. The result
/// lands through the particle source drain (#3159).
#[cfg(feature = "video")]
fn load_video(app: &mut App) {
    let request = crate::gpu::particle::SourceRequest {
        layer_idx: app.layer_stack.active_layer,
        as_obstacle: true,
        ..Default::default()
    };
    if let Err(e) = app.particle_source_loader.open_video_dialog(request) {
        log::error!("Could not open the obstacle video dialog: {e}");
    }
}

#[cfg(not(feature = "video"))]
fn load_video(_: &mut App) {}

#[cfg(feature = "webcam")]
fn use_webcam(app: &mut App) {
    if let Some(ps) = system(&mut app.layer_stack) {
        ps.obstacle_enabled = true;
        ps.obstacle_source = Some(crate::gpu::particle::ObstacleSource::Webcam);
        ps.obstacle_image_path = None;
    }
    start_camera(app, "obstacle");
}

#[cfg(not(feature = "webcam"))]
fn use_webcam(_: &mut App) {}

#[cfg(feature = "webcam")]
fn start_camera(app: &mut App, what: &str) {
    if let Err(e) = app.ensure_default_webcam() {
        log::error!("Failed to start webcam for {what}: {e}");
        app.status_error = Some((format!("Webcam failed: {e}"), std::time::Instant::now()));
    }
}

#[cfg(feature = "depth")]
fn use_depth(app: &mut App) {
    if !crate::depth::model::ort_available() {
        log::error!("ONNX Runtime not available for depth estimation");
        return;
    }
    if let Some(ps) = system(&mut app.layer_stack) {
        ps.obstacle_enabled = true;
        ps.obstacle_source = Some(crate::gpu::particle::ObstacleSource::Depth);
        ps.obstacle_image_path = None;
    }
    #[cfg(feature = "webcam")]
    start_camera(app, "depth obstacle");
    if app.depth_thread.is_some() {
        return;
    }
    match crate::depth::thread::DepthThread::start(crate::depth::model::model_path()) {
        Ok(thread) => {
            app.depth_thread = Some(thread);
            log::info!("Depth estimation thread started");
        }
        Err(e) => log::error!("Failed to start depth thread: {e}"),
    }
}

#[cfg(not(feature = "depth"))]
fn use_depth(_: &mut App) {}

#[cfg(feature = "depth")]
fn download_depth_model(app: &mut App) {
    if app
        .depth_download
        .as_ref()
        .is_none_or(|p| !p.is_downloading())
    {
        app.depth_download = Some(crate::depth::model::download_model());
        log::info!("Starting depth model download");
    }
}

#[cfg(not(feature = "depth"))]
fn download_depth_model(_: &mut App) {}

/// The camera in use keeps running until the new one is, so a camera that
/// fails to open changes nothing.
#[cfg(feature = "webcam")]
fn switch_webcam(app: &mut App, index: u32) {
    let started = app
        .webcam_device_name(index)
        .ok_or_else(|| "Camera is no longer connected".to_string())
        .and_then(|name| app.ensure_webcam(&name));
    match started {
        Ok(_) => {
            app.set_default_webcam(index);
            app.cleanup_webcam_if_unused();
        }
        Err(e) => {
            log::error!("Failed to switch obstacle webcam device: {e}");
            app.status_error = Some((format!("Camera failed: {e}"), std::time::Instant::now()));
            app.refresh_webcam_devices();
        }
    }
}

#[cfg(not(feature = "webcam"))]
fn switch_webcam(_: &mut App, _: u32) {}

#[cfg(test)]
mod tests {
    use super::*;

    // The dialog's thread drops its sender without a file when the dialog
    // is cancelled. Read as still waiting, that kept every later dialog
    // from opening.
    #[test]
    fn a_cancelled_dialog_is_not_still_waiting() {
        let (tx, rx) = crossbeam_channel::bounded::<PathBuf>(1);
        assert_eq!(answer(&rx), Answer::Waiting);
        drop(tx);
        assert_eq!(answer(&rx), Answer::Cancelled);

        let (tx, rx) = crossbeam_channel::bounded::<PathBuf>(1);
        tx.send("rock.png".into()).unwrap();
        drop(tx);
        assert_eq!(answer(&rx), Answer::Picked("rock.png".into()));
    }

    #[test]
    fn a_model_is_told_from_a_picture_by_its_extension() {
        for name in ["a.glb", "a.gltf", "a.ply", "a.splat", "A.GLB"] {
            assert!(is_model(Path::new(name)), "{name}");
        }
        for name in ["a.png", "a.jpg", "glb", "a.glb.png", "a"] {
            assert!(!is_model(Path::new(name)), "{name}");
        }
    }
}
