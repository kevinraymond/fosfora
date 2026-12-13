//! Results from the background loaders: the splat demo download, splat
//! scenes and particle sources.

use super::*;
use crate::gpu::GpuContext;
use crate::gpu::particle::system::ParticleSystem;
use crate::gpu::particle::{ParticleSourceResult, SourceRequest};
use fosfora_app::media::types::DecodedFrame;

pub(super) fn poll(app: &mut App) {
    demo_download(app);
    splat_scenes(app);
    particle_sources(app);
}

fn demo_download(app: &mut App) {
    // Poll the demo download: on completion, load the cached
    // scene onto the active splat layer.
    if let Some(dl) = app.splat_demo_download.clone() {
        if dl.is_complete() {
            app.splat_demo_download = None;
            let job = app
                .layer_stack
                .active()
                .and_then(|l| l.as_effect())
                .and_then(|e| e.pass_executor.particle_system.as_ref())
                .and_then(|ps| {
                    ps.def.splat.as_ref().map(|s| {
                        (
                            ps.max_particles,
                            crate::gpu::particle::splat_source::SceneOptions::from(s),
                        )
                    })
                });
            if let (Ok(path), Some((target, opts))) = (
                crate::gpu::particle::splat_source::resolve_source("demo:default"),
                job,
            ) {
                app.splat_loader
                    .load(path, target, opts, app.layer_stack.active_layer);
            }
        } else if dl.is_error() {
            app.splat_demo_download = None;
            let msg = dl
                .error_message
                .lock()
                .ok()
                .and_then(|m| m.clone())
                .unwrap_or_else(|| "demo download failed".to_string());
            log::error!("Splat demo download failed: {msg}");
            app.splat_loader.last_error = Some(msg);
        }
    }
}

fn splat_scenes(app: &mut App) {
    // Drain background splat scene loader results (#1800).
    // Targets the layer the load was requested for (not the
    // active layer); a stale result — layer swapped to a
    // non-splat effect meanwhile — is dropped harmlessly.
    if let Some(result) = app.splat_loader.try_recv() {
        match result {
            crate::gpu::particle::SplatLoadResult::Loaded { layer_idx, cloud } => {
                let ps = app
                    .layer_stack
                    .layers
                    .get_mut(layer_idx)
                    .and_then(|l| l.as_effect_mut())
                    .and_then(|e| e.pass_executor.particle_system.as_mut())
                    .filter(|ps| ps.def.splat.is_some());
                if let Some(ps) = ps {
                    ps.upload_splat_cloud(&app.gpu.device, &app.gpu.queue, &cloud);
                    // The scene path round-trips through the
                    // preset — light the unsaved-changes bar.
                    app.preset_store.mark_dirty();
                } else {
                    log::info!(
                        "Splat scene for layer {layer_idx} arrived after the layer changed — dropped"
                    );
                }
            }
            crate::gpu::particle::SplatLoadResult::Error { layer_idx, message } => {
                log::error!("Splat scene load failed (layer {layer_idx}): {message}");
            }
        }
    }
}

/// A finished particle source goes to the layer that asked for it, not to
/// whatever is selected now: the dialog ran on another thread and the user
/// may have moved on (#2012). A layer that is gone, or no longer an effect
/// with a particle system, drops the result.
fn particle_sources(app: &mut App) {
    let Some((request, result)) = app.particle_source_loader.try_recv() else {
        return;
    };
    let Some(ps) = app
        .layer_stack
        .layers
        .get_mut(request.layer_idx)
        .and_then(|layer| layer.as_effect_mut())
        .and_then(|effect| effect.pass_executor.particle_system.as_mut())
    else {
        return;
    };
    let failed = match result {
        ParticleSourceResult::Image {
            path,
            data,
            width,
            height,
        } => {
            image(ps, &app.gpu, &request, path, &data, width, height);
            None
        }
        ParticleSourceResult::Animated {
            path,
            frames,
            delays_ms,
        } => {
            animated(ps, &app.gpu, &request, path, frames, delays_ms);
            None
        }
        ParticleSourceResult::Model { path } => model(ps, &app.gpu, &request, &path),
        ParticleSourceResult::Error(e) => {
            log::error!("Particle source load failed: {e}");
            Some(format!("Particle source: {e}"))
        }
    };
    if let Some(message) = failed {
        app.status_error = Some((message, std::time::Instant::now()));
    }
}

fn image(
    ps: &mut ParticleSystem,
    gpu: &GpuContext,
    request: &SourceRequest,
    path: String,
    data: &[u8],
    width: u32,
    height: u32,
) {
    let aux = crate::gpu::particle::image_source::sample_rgba_buffer(
        data,
        width,
        height,
        &ps.sample_def,
        ps.max_particles,
    );
    // Load into morph slot if pending, otherwise normal source
    if request.as_morph_target {
        if !aux.is_empty() {
            if let Some(ref mut morph) = ps.morph_state {
                let slot = request.morph_slot.unwrap_or_else(|| {
                    (ps.def.morph_targets.as_ref().map_or(0, |t| t.len()) as u32).min(3)
                });
                morph.load_target(slot, aux);
                let filename = std::path::Path::new(&path)
                    .file_name()
                    .map(|f| f.to_string_lossy().to_string())
                    .unwrap_or_default();
                let def = crate::gpu::particle::types::MorphTargetDef {
                    source: format!("image:{}", filename),
                    color: None,
                };
                if let Some(ref mut targets) = ps.def.morph_targets {
                    while targets.len() <= slot as usize {
                        targets.push(crate::gpu::particle::types::MorphTargetDef {
                            source: String::new(),
                            color: None,
                        });
                    }
                    targets[slot as usize] = def;
                }
                log::info!(
                    "Loaded morph target image into slot {}: {} ({}x{})",
                    slot,
                    path,
                    width,
                    height
                );
            }
            ps.upload_morph_targets(&gpu.device, &gpu.queue);
        }
    } else if !aux.is_empty() {
        // Start transition from current aux
        if !ps.current_aux.is_empty() {
            ps.source_transition = Some(crate::gpu::particle::SourceTransition {
                from_aux: ps.current_aux.clone(),
                to_aux: aux.clone(),
                progress: 0.0,
                duration_secs: 0.5,
            });
        } else {
            ps.update_aux_in_place(&gpu.queue, &aux);
        }
        ps.store_current_aux(aux);
        ps.has_aux_data = true;
        // Retires whatever was there — model
        // included, which used to need its own
        // hand-written clear here (#2011).
        ps.set_source(crate::gpu::particle::ParticleSource::Image { path: path.clone() });
    }
    log::info!(
        "Loaded particle image source: {} ({}x{})",
        path,
        width,
        height
    );
}

fn animated(
    ps: &mut ParticleSystem,
    gpu: &GpuContext,
    request: &SourceRequest,
    path: String,
    frames: Vec<DecodedFrame>,
    delays_ms: Vec<u32>,
) {
    if request.as_morph_target {
        // Load evenly-spaced frames into morph slots
        if let Some(ref mut morph) = ps.morph_state {
            // When full, replace all 4 slots with video frames
            let def_count = ps.def.morph_targets.as_ref().map_or(0, |t| t.len()) as u32;
            let num_slots = if def_count >= 4 {
                4u32
            } else {
                (4 - def_count).min(4)
            };
            let start_slot = if def_count >= 4 { 0u32 } else { def_count };
            let targets = crate::gpu::particle::morph::load_video_morph_targets(
                &frames,
                num_slots,
                ps.max_particles,
                &path,
            );
            for (i, (label, data)) in targets.into_iter().enumerate() {
                let slot = start_slot + i as u32;
                if slot < 4 && !data.is_empty() {
                    morph.load_target(slot, data);
                    let def = crate::gpu::particle::types::MorphTargetDef {
                        source: label.clone(),
                        color: None,
                    };
                    if let Some(ref mut defs) = ps.def.morph_targets {
                        while defs.len() <= slot as usize {
                            defs.push(crate::gpu::particle::types::MorphTargetDef {
                                source: String::new(),
                                color: None,
                            });
                        }
                        defs[slot as usize] = def;
                    }
                    log::info!("Loaded morph video frame into slot {}: {}", slot, label);
                }
            }
            ps.upload_morph_targets(&gpu.device, &gpu.queue);
        }
    } else {
        #[cfg(feature = "video")]
        {
            let path_clone = path.clone();
            if request.as_obstacle {
                ps.set_obstacle_video(&gpu.device, &gpu.queue, frames, delays_ms, path_clone);
                log::info!("Loaded obstacle video: {}", path);
            } else {
                ps.set_video_source(&gpu.queue, frames, delays_ms, path_clone);
                // A preset restore carries the
                // transport it saved (#3159).
                if let Some(playback) = ps.source.playback_mut() {
                    if let Some(spd) = request.video_speed {
                        playback.speed = spd;
                    }
                    if let Some(lp) = request.video_looping {
                        playback.looping = lp;
                    }
                }
                log::info!("Loaded animated particle source: {path}");
            }
        }
        #[cfg(not(feature = "video"))]
        {
            // Without the video feature this really
            // IS a still — the first frame and
            // nothing more. It used to set only
            // has_aux_data, leaving every source
            // field pointing at whatever was loaded
            // before it (#2011).
            if let Some(frame) = frames.first() {
                let aux = crate::gpu::particle::image_source::sample_rgba_buffer(
                    &frame.data,
                    frame.width,
                    frame.height,
                    &ps.sample_def,
                    ps.max_particles,
                );
                if !aux.is_empty() {
                    ps.update_aux_in_place(&gpu.queue, &aux);
                    ps.store_current_aux(aux);
                    ps.has_aux_data = true;
                }
            }
            ps.set_source(crate::gpu::particle::ParticleSource::Image { path: path.clone() });
            let _ = (path, delays_ms);
        }
    }
}

/// The dialog thread only picked the file (#1993). Rastering it needs the
/// device, so the work lands here. The error to show, when it fails.
fn model(
    ps: &mut ParticleSystem,
    gpu: &GpuContext,
    request: &SourceRequest,
    path: &str,
) -> Option<String> {
    // The dialog thread only picked the file
    // (#1993); rastering it needs the device,
    // so the work lands here.
    let def = ps.model_sample.clone();
    let p = std::path::Path::new(&path);
    // A morph effect has no meaningful "base"
    // source — its aux is four interleaved
    // slots — so a model always becomes a
    // TARGET there, whether it arrived from the
    // morph row or from the main picker.
    let outcome = if ps.morph_state.is_some() {
        ps.apply_model_morph_target(&gpu.device, &gpu.queue, p, &def, request.morph_slot)
            .map(|(slot, n)| format!("morph slot {slot} ({n} particles)"))
    } else {
        ps.apply_model_source(&gpu.device, &gpu.queue, p, &def)
            .map(|n| format!("source ({n} particles)"))
    };
    match outcome {
        Ok(where_) => {
            log::info!("Loaded particle model {path} into {where_}");
            None
        }
        Err(e) => {
            log::error!("Model source load failed: {e}");
            Some(format!("Model source: {e}"))
        }
    }
}
