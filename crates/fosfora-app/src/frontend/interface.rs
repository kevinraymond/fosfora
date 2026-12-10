//! One frame of the interface: gather what the panels show, then draw them.

use super::*;

pub(super) fn draw(app: &mut App) {
    // Collect layer info snapshots before UI (avoids borrow conflicts)
    let layer_infos = app.layer_infos();
    // Which layers' effects suggest exactly the post-processing
    // Master has now — the Master inspector's provenance line.
    let postfx_matches: Vec<bool> = app
        .layer_stack
        .layers
        .iter()
        .map(|l| l.postprocess == app.master_postprocess)
        .collect();
    let master_chain = app.master_chain_badge();
    let active_layer = app.layer_stack.active_layer;

    // Auto-show panels after startup delay
    app.egui_overlay.update_auto_show();

    // Point egui at the display target on the first frame; resizes
    // re-point it from App::resize.
    if app.egui_overlay.display_tex.is_none() {
        let view = app.display_view_for_egui();
        app.egui_overlay.set_display_texture(&app.gpu.device, &view);
    }

    // Prepare egui frame
    app.egui_overlay.begin_frame(&app.window);
    {
        let ctx = app.egui_overlay.context();

        // Get particle info from active layer
        let mut particle_info = app
            .layer_stack
            .active()
            .and_then(|l| l.as_effect())
            .and_then(|e| e.pass_executor.particle_system.as_ref())
            .map(|ps| {
                // One field decides both, so the label can no longer
                // name a source that is not the one on screen (#2011).
                let source_kind = ps.source.kind();
                let source_name = ps.source.display_name();
                let (video_playing, video_looping, video_speed) = match ps.source.playback() {
                    Some(p) => (p.playing, p.looping, p.speed),
                    None => (false, true, 1.0),
                };
                crate::ui::panels::particle_panel::ParticleInfo {
                    alive_count: ps.alive_count,
                    max_count: ps.max_particles,
                    emit_rate: ps.emit_rate,
                    burst_on_beat: ps.burst_on_beat,
                    lifetime: ps.def.lifetime,
                    initial_speed: ps.def.initial_speed,
                    initial_size: ps.def.initial_size,
                    size_end: ps.def.size_end,
                    drag: ps.def.drag,
                    live: ps.modulation,
                    attraction_strength: ps.def.attraction_strength,
                    blend_mode: ps.blend_mode,
                    has_flow_field: ps.def.flow_field,
                    has_trails: ps.trail_length() >= 2,
                    trail_length: ps.trail_length(),
                    has_interaction: ps.def.interaction,
                    has_sprite: ps.sprite.is_some(),
                    is_compute_raster: ps.is_compute_raster(),
                    max_scaled_count: ps.def.max_scaled_count,
                    has_image_source: ps.has_aux_data || ps.def.emitter.shape == "image",
                    source_kind,
                    source_name,
                    #[cfg(feature = "webcam")]
                    webcam_devices: std::sync::Arc::clone(&app.webcam_devices),
                    #[cfg(not(feature = "webcam"))]
                    webcam_devices: std::sync::Arc::default(),
                    #[cfg(feature = "webcam")]
                    webcam_device: ps
                        .webcam_device
                        .clone()
                        .or_else(|| app.default_webcam_name())
                        .unwrap_or_default(),
                    #[cfg(not(feature = "webcam"))]
                    webcam_device: String::new(),
                    video_playing,
                    video_looping,
                    video_speed,
                    video_position_secs: ps.source.video_position_secs(),
                    video_duration_secs: ps.source.video_duration_secs(),
                    is_transitioning: ps.source_transition.is_some(),
                    source_loading: false, // set below
                    source_loads: Vec::new(),
                    builtin_images: &[], // set below
                    model_yaw: ps.model_sample.yaw_degrees,
                    model_pitch: ps.model_sample.pitch_degrees,
                    model_scale: ps.model_sample.scale,
                    model_ambient: ps.model_sample.ambient,
                    model_light_mix: ps.model_sample.light_mix,
                    model_light_x: ps.model_sample.light_x,
                    model_light_y: ps.model_sample.light_y,
                    model_light_z: ps.model_sample.light_z,
                    model_ray_strength: ps.model_sample.ray_strength,
                    has_splat: ps.def.splat.is_some(),
                    splat_sorted: ps.is_splat_sorted(),
                    splat_sh_degree: ps.splat_sh_degree(),
                    splat_scene_name: ps
                        .splat_scene_path
                        .as_deref()
                        .and_then(|p| {
                            std::path::Path::new(p)
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                        })
                        .unwrap_or_default(),
                    splat_count: ps.splat_loaded_count,
                    splat_total: ps.splat_total_count,
                    // Loader + demo state overlaid below (app-level)
                    splat_loading: false,
                    splat_loading_name: String::new(),
                    splat_progress: 0,
                    splat_error: None,
                    splat_demo_available: false,
                    splat_demo_cached: false,
                    splat_demo_size_mb: 0,
                    splat_demo_downloading: false,
                    splat_demo_progress: 0,
                    has_morph: ps.morph_state.is_some(),
                    morph_target_count: ps.morph_state.as_ref().map_or(0, |m| m.target_count),
                    morph_source_index: ps.morph_state.as_ref().map_or(0, |m| m.source_index),
                    morph_dest_index: ps.morph_state.as_ref().map_or(0, |m| m.dest_index),
                    morph_progress: ps.morph_state.as_ref().map_or(0.0, |m| m.progress),
                    morph_transitioning: ps.morph_state.as_ref().map_or(false, |m| m.transitioning),
                    morph_transition_style: ps
                        .morph_state
                        .as_ref()
                        .map_or(0, |m| m.transition_style),
                    morph_auto_cycle: ps.morph_state.as_ref().map_or(0, |m| match m.auto_cycle {
                        crate::gpu::particle::morph::AutoCycle::Off => 0,
                        crate::gpu::particle::morph::AutoCycle::OnBeat => 1,
                        crate::gpu::particle::morph::AutoCycle::Timed(_) => 2,
                    }),
                    morph_hold_duration: ps.morph_state.as_ref().map_or(2.0, |m| m.hold_duration),
                    morph_target_labels: ps.def.morph_targets.as_ref().map_or_else(
                        Vec::new,
                        |targets| {
                            targets
                                .iter()
                                .map(|t| {
                                    if t.source == "random" {
                                        "random".to_string()
                                    } else if t.source == "snapshot" {
                                        "snap".to_string()
                                    } else if let Some(shape) = t.source.strip_prefix("geometry:") {
                                        shape.to_string()
                                    } else if let Some(img) = t.source.strip_prefix("image:") {
                                        let name = img.trim_end_matches(".png");
                                        let name = name.strip_prefix("raster_").unwrap_or(name);
                                        name.to_string()
                                    } else if let Some(text) = t.source.strip_prefix("text:") {
                                        ui::widgets::truncate_chars(text, 9)
                                    } else if let Some(rest) = t.source.strip_prefix("video:") {
                                        // "video:clip.mp4:f42" → "f42"
                                        rest.rsplit(':').next().unwrap_or(rest).to_string()
                                    } else {
                                        t.source.clone()
                                    }
                                })
                                .collect()
                        },
                    ),
                }
            });
        // Overlay loader state + built-in images onto particle info
        if let Some(ref mut pi) = particle_info {
            pi.source_loading = app.particle_source_loader.is_loading();
            pi.source_loads = app.particle_source_loader.loads();
            if pi.has_image_source {
                pi.builtin_images = crate::gpu::particle::builtin_raster_images();
            }
            if pi.has_splat {
                use crate::gpu::particle::splat_source;
                pi.splat_loading = app.splat_loader.loading;
                pi.splat_loading_name = app.splat_loader.loading_name.clone();
                pi.splat_progress = app
                    .splat_loader
                    .progress
                    .load(std::sync::atomic::Ordering::Relaxed);
                pi.splat_error = app.splat_loader.last_error.clone();
                if let Some(demo) = splat_source::demo_scene("default") {
                    pi.splat_demo_available = !demo.url.is_empty();
                    pi.splat_demo_cached = splat_source::demo_scene_cached("default");
                    pi.splat_demo_size_mb = demo.size_mb;
                }
                if let Some(ref dl) = app.splat_demo_download {
                    pi.splat_demo_downloading = dl.is_downloading();
                    pi.splat_demo_progress = dl.percent();
                }
            }
        }
        let particle_count = particle_info.as_ref().map(|p| p.max_count);

        // Lattice panel info — Some only when the active effect is a
        // Lattice effect (its particle system carries a LatticeSim).
        let lattice_info = app
            .layer_stack
            .active()
            .and_then(|l| l.as_effect())
            .and_then(|e| e.pass_executor.particle_system.as_ref())
            .filter(|ps| ps.lattice_enabled)
            .map(|ps| crate::ui::panels::lattice_panel::LatticeInfo {
                params: ps.lattice_params,
                defaults: ps.lattice_defaults,
            });

        // Helix panel info — Some only when the active effect is a
        // Helix effect (its particle system carries a HelixSim).
        let helix_info = app
            .layer_stack
            .active()
            .and_then(|l| l.as_effect())
            .and_then(|e| e.pass_executor.particle_system.as_ref())
            .filter(|ps| ps.helix_enabled)
            .map(|ps| crate::ui::panels::helix_panel::HelixInfo {
                params: ps.helix_params,
                defaults: ps.helix_defaults,
            });

        // Get obstacle info from active layer
        let obstacle_info = app
            .layer_stack
            .active()
            .and_then(|l| l.as_effect())
            .map(|e| {
                let has_particles = e.pass_executor.particle_system.is_some();
                let webcam_available = cfg!(feature = "webcam");
                let video_available = cfg!(feature = "video") && {
                    #[cfg(feature = "video")]
                    {
                        fosfora_app::media::video::ffmpeg_available()
                    }
                    #[cfg(not(feature = "video"))]
                    {
                        false
                    }
                };
                let depth_available = cfg!(feature = "depth");
                let depth_model_downloaded = {
                    #[cfg(feature = "depth")]
                    {
                        crate::depth::model::depth_ready()
                    }
                    #[cfg(not(feature = "depth"))]
                    {
                        false
                    }
                };
                let depth_downloading = {
                    #[cfg(feature = "depth")]
                    {
                        app.depth_download
                            .as_ref()
                            .filter(|p| p.is_downloading())
                            .map(|p| p.percent())
                    }
                    #[cfg(not(feature = "depth"))]
                    {
                        let _ = &app;
                        None::<u8>
                    }
                };
                let depth_download_error = {
                    #[cfg(feature = "depth")]
                    {
                        app.depth_download
                            .as_ref()
                            .filter(|p| p.is_error())
                            .and_then(|p| p.error_message.lock().ok().and_then(|m| m.clone()))
                    }
                    #[cfg(not(feature = "depth"))]
                    {
                        None::<String>
                    }
                };
                if let Some(ps) = &e.pass_executor.particle_system {
                    crate::ui::panels::obstacle_panel::ObstacleInfo {
                        enabled: ps.obstacle_enabled,
                        mode: ps.obstacle_mode,
                        fit: ps.obstacle_fit,
                        threshold: ps.obstacle_threshold,
                        elasticity: ps.obstacle_elasticity,
                        live_enabled: ps.modulation.obstacle_enabled,
                        live_threshold: ps.modulation.obstacle_threshold,
                        live_elasticity: ps.modulation.obstacle_elasticity,
                        source: ps.obstacle_source,
                        image_path: ps.obstacle_image_path.clone(),
                        has_particles,
                        webcam_available,
                        video_available,
                        depth_available,
                        depth_model_downloaded,
                        depth_downloading,
                        depth_download_error,
                        #[cfg(feature = "webcam")]
                        webcam_devices: std::sync::Arc::clone(&app.webcam_devices),
                        #[cfg(not(feature = "webcam"))]
                        webcam_devices: std::sync::Arc::default(),
                        #[cfg(feature = "webcam")]
                        webcam_device_index: app.webcam_device_index,
                        #[cfg(not(feature = "webcam"))]
                        webcam_device_index: 0,
                        water_enabled: ps.obstacle_water_enabled,
                        water_level: ps.obstacle_water_params.level_scale,
                        water_source: ps.obstacle_water_params.source_rate,
                        water_drain: ps.obstacle_water_params.drain,
                        water_flux: ps.obstacle_water_params.flux_gain,
                        model_spin: ps.obstacle_model_spin,
                        model_display: ps.obstacle_model_display,
                        fluid_enabled: ps.obstacle_fluid_enabled,
                        fluid_speed: ps.obstacle_fluid_params.flow_speed,
                        fluid_coupling: ps.obstacle_fluid_coupling,
                        fluid_vorticity: ps.obstacle_fluid_params.vorticity,
                        fluid_viscosity: ps.obstacle_fluid_params.viscosity,
                        fluid_grid: ps.obstacle_fluid_grid,
                    }
                } else {
                    crate::ui::panels::obstacle_panel::ObstacleInfo {
                        enabled: false,
                        mode: crate::gpu::particle::ObstacleMode::Bounce,
                        fit: crate::gpu::particle::ObstacleFit::Cover,
                        threshold: 0.5,
                        elasticity: 0.7,
                        live_enabled: None,
                        live_threshold: None,
                        live_elasticity: None,
                        source: None,
                        image_path: None,
                        has_particles,
                        webcam_available,
                        video_available,
                        depth_available,
                        depth_model_downloaded,
                        depth_downloading,
                        depth_download_error,
                        #[cfg(feature = "webcam")]
                        webcam_devices: std::sync::Arc::clone(&app.webcam_devices),
                        #[cfg(not(feature = "webcam"))]
                        webcam_devices: std::sync::Arc::default(),
                        #[cfg(feature = "webcam")]
                        webcam_device_index: app.webcam_device_index,
                        #[cfg(not(feature = "webcam"))]
                        webcam_device_index: 0,
                        water_enabled: false,
                        water_level: 1.5,
                        water_source: 0.01,
                        water_drain: 0.06,
                        water_flux: 0.18,
                        model_spin: 1.0,
                        model_display: 0.0,
                        fluid_enabled: false,
                        fluid_speed: 0.9,
                        fluid_coupling: 0.8,
                        fluid_vorticity: 0.18,
                        fluid_viscosity: 0.02,
                        fluid_grid: 256,
                    }
                }
            });

        // Get active layer's shader error
        let shader_error = app
            .layer_stack
            .active()
            .and_then(|l| l.shader_error().map(|s| s.to_string()));

        // Collect media info if active layer is media (before mutable borrow)
        let media_info = app.layer_stack.active().and_then(|l| {
            l.as_media().filter(|m| !m.is_live()).map(|m| {
                crate::ui::panels::media_panel::MediaInfo {
                    file_name: m.file_name.clone(),
                    media_width: m.media_width,
                    media_height: m.media_height,
                    frame_count: m.frame_count(),
                    is_animated: m.is_animated(),
                    is_video: m.is_video(),
                    playing: m.transport.playing,
                    looping: m.transport.looping,
                    speed: m.transport.speed,
                    direction: m.transport.direction,
                    current_frame: m.current_frame,
                    video_position_secs: m.position_secs(),
                    video_duration_secs: m.duration_secs(),
                }
            })
        });

        // Collect webcam info if active layer is a live webcam
        let webcam_info = app.layer_stack.active().and_then(|l| {
            l.as_media().filter(|m| m.is_live()).map(|m| {
                crate::ui::panels::webcam_panel::WebcamInfo {
                    device_name: m.file_name.clone(),
                    width: m.media_width,
                    height: m.media_height,
                    #[cfg(feature = "webcam")]
                    mirror: m.mirror,
                    #[cfg(not(feature = "webcam"))]
                    mirror: false,
                    #[cfg(feature = "webcam")]
                    available_devices: std::sync::Arc::clone(&app.webcam_devices),
                    #[cfg(not(feature = "webcam"))]
                    available_devices: std::sync::Arc::default(),
                    // This layer's camera, not the default one:
                    // layers can show different cameras.
                    #[cfg(feature = "webcam")]
                    device_index: app.webcam_device_index_of(&m.file_name).unwrap_or(u32::MAX),
                    #[cfg(not(feature = "webcam"))]
                    device_index: 0,
                    #[cfg(feature = "webcam")]
                    capture_running: app
                        .webcam_capture(&m.file_name)
                        .map_or(false, |c| c.is_running()),
                    #[cfg(not(feature = "webcam"))]
                    capture_running: false,
                }
            })
        });

        // Store NDI state in egui temp data for UI panels
        #[cfg(feature = "ndi")]
        {
            let ndi_info = crate::ui::panels::ndi_panel::NdiInfo {
                enabled: app.ndi.config.enabled,
                running: app.ndi.is_running(),
                ndi_available: crate::ndi::ffi::ndi_available(),
                source_name: app.ndi.config.source_name.clone(),
                resolution: app.ndi.config.resolution,
                frames_sent: app.ndi.frames_sent(),
                frames_dropped: app.ndi.pipeline.frames_dropped(),
                output_width: app.ndi.capture_dimensions().0,
                output_height: app.ndi.capture_dimensions().1,
                alpha_from_luma: app.ndi.config.alpha_from_luma,
                error: app.ndi.pipeline.last_error().map(String::from),
            };
            ctx.data_mut(|d| {
                d.insert_temp(egui::Id::new("ndi_info"), ndi_info);
                d.insert_temp(egui::Id::new("ndi_running"), app.ndi.is_running());
            });
        }

        // Store Ableton Link state in egui temp data for UI panels
        #[cfg(feature = "link")]
        {
            let tick = app.link.last_tick();
            let link_info = crate::ui::panels::link_panel::LinkInfo {
                enabled: app.link.config.enabled,
                mode: app.link.config.mode,
                quantum: app.link.config.quantum,
                start_stop_sync: app.link.config.start_stop_sync,
                peers: tick.map_or(0, |t| t.peers),
                session_tempo: tick.map_or(0.0, |t| t.tempo),
                quantum_phase: tick.map_or(0.0, |t| t.quantum_phase),
                playing: tick.is_some_and(|t| t.playing),
            };
            ctx.data_mut(|d| {
                d.insert_temp(egui::Id::new("link_info"), link_info);
            });
        }

        // Store v4l2 state in egui temp data for UI panels
        #[cfg(all(target_os = "linux", feature = "v4l2"))]
        {
            let v4l2_info = crate::ui::panels::v4l2_panel::V4l2Info {
                enabled: app.v4l2.config.enabled,
                running: app.v4l2.is_running(),
                devices: app
                    .v4l2
                    .devices
                    .iter()
                    .map(|d| (d.path.clone(), d.name.clone()))
                    .collect(),
                device_path: app.v4l2.config.device_path.clone(),
                resolved_path: app.v4l2.resolved_path().map(String::from),
                resolution: app.v4l2.config.resolution,
                pixel_format: app.v4l2.config.pixel_format,
                frames_sent: app.v4l2.frames_sent(),
                frames_dropped: app.v4l2.pipeline.frames_dropped(),
                output_width: app.v4l2.capture_dimensions().0,
                output_height: app.v4l2.capture_dimensions().1,
                error: app.v4l2.pipeline.last_error().map(String::from),
            };
            ctx.data_mut(|d| {
                d.insert_temp(egui::Id::new("v4l2_info"), v4l2_info);
                d.insert_temp(egui::Id::new("v4l2_running"), app.v4l2.is_running());
            });
        }

        // Store Spout state in egui temp data for UI panels
        #[cfg(all(target_os = "windows", feature = "spout"))]
        {
            let spout_info = crate::ui::panels::spout_panel::SpoutInfo {
                enabled: app.spout.config.enabled,
                running: app.spout.is_running(),
                sender_name: app.spout.config.sender_name.clone(),
                resolution: app.spout.config.resolution,
                frames_sent: app.spout.frames_sent(),
                frames_dropped: app.spout.pipeline.frames_dropped(),
                output_width: app.spout.capture_dimensions().0,
                output_height: app.spout.capture_dimensions().1,
                error: app.spout.pipeline.last_error().map(String::from),
            };
            ctx.data_mut(|d| {
                d.insert_temp(egui::Id::new("spout_info"), spout_info);
                d.insert_temp(egui::Id::new("spout_running"), app.spout.is_running());
            });
        }

        // Store Syphon state in egui temp data for UI panels
        #[cfg(all(target_os = "macos", feature = "syphon"))]
        {
            let syphon_info = crate::ui::panels::syphon_panel::SyphonInfo {
                available: crate::syphon::ffi::syphon_available(),
                enabled: app.syphon.config.enabled,
                running: app.syphon.is_running(),
                server_name: app.syphon.config.server_name.clone(),
                resolution: app.syphon.config.resolution,
                frames_sent: app.syphon.frames_sent(),
                frames_dropped: app.syphon.pipeline.frames_dropped(),
                output_width: app.syphon.capture_dimensions().0,
                output_height: app.syphon.capture_dimensions().1,
                error: app.syphon.pipeline.last_error().map(String::from),
            };
            ctx.data_mut(|d| {
                d.insert_temp(egui::Id::new("syphon_info"), syphon_info);
                d.insert_temp(egui::Id::new("syphon_running"), app.syphon.is_running());
            });
        }

        // Store recording state in egui temp data for UI panels
        {
            let rec_info = crate::ui::panels::recording_panel::RecordingInfo {
                recording: app.recording.is_recording(),
                has_audio: app.recording.has_audio(),
                ffmpeg_found: app.recording.encoder_info.ffmpeg_found,
                encoder_info: app.recording.encoder_info.clone(),
                config: app.recording.config.clone(),
                duration_secs: app.recording.duration().map_or(0.0, |d| d.as_secs_f64()),
                frames_encoded: app.recording.frames_encoded(),
                bytes_written: app.recording.total_bytes_written(),
                output_width: app.recording.capture_dimensions().0,
                output_height: app.recording.capture_dimensions().1,
                encoder_name: match &app.recording.state {
                    crate::recording::RecordingState::Recording { encoder_name, .. } => {
                        encoder_name.clone()
                    }
                    _ => String::new(),
                },
                error: match &app.recording.state {
                    crate::recording::RecordingState::Error(e) => Some(e.clone()),
                    _ => None,
                },
                audio_active: app.audio.active,
            };
            ctx.data_mut(|d| {
                d.insert_temp(egui::Id::new("recording_info"), rec_info);
            });
        }

        // Second output window (#3122): published for the shell
        // rather than passed to it as an argument.
        {
            let info = crate::ui::panels::output_window_panel::OutputWindowInfo {
                displays: app.displays.clone(),
                open_on: app.output_window.as_ref().map(|ow| ow.display_name.clone()),
                render_size: app.render_size(),
                last_display: app.settings.output_display.clone(),
            };
            crate::ui::panels::output_window_panel::publish(&ctx, info);
        }

        // Store preset loading state in egui temp data for UI panels
        {
            let loading_state = app.preset_loader.state.clone();
            let transition = (
                app.settings.preset_transition,
                app.settings.preset_transition_secs,
                app.settings.dissolve_keeps_moving,
            );
            ctx.data_mut(|d| {
                d.insert_temp(egui::Id::new("preset_loading_state"), loading_state);
                d.insert_temp(egui::Id::new("preset_transition"), transition);
            });
        }

        // Sync compile errors into shader editor
        if app.shader_editor.open {
            app.shader_editor.compile_error = app
                .layer_stack
                .active()
                .and_then(|l| l.shader_error().map(|s| s.to_string()));
        }

        // Collect scene info before mutable borrows
        let scene_info = app.scene_info();

        // Snapshot global volumetric state so a slider drag in the
        // panel below (which mutates it by &mut) marks the preset
        // dirty, like the other panels do.
        let vol_before = (app.volumetric_enabled, app.volumetric_params);
        // Same for Master's post-processing, which no panel marks.
        let pp_before = app.master_postprocess.clone();

        // In the workspace the chain editor and the binding matrix
        // are modals over Build, beside its output column (#3125):
        // opening either from anywhere goes to Build, and leaving
        // Build puts them away.
        if !app.shader_editor.open {
            use crate::ui::shell::Workspace;
            let was_id = egui::Id::new("v2_modals_were_open");
            let (was_trama, was_matrix): (bool, bool) =
                ctx.data(|d| d.get_temp(was_id).unwrap_or_default());
            let (trama, matrix) = (app.trama.canvas_open, app.binding_matrix.open);
            if (trama && !was_trama) || (matrix && !was_matrix) {
                Workspace::Build.write(&ctx);
            } else if Workspace::read(&ctx) != Workspace::Build {
                app.trama.canvas_open = false;
                app.binding_matrix.open = false;
            }
            let now = (app.trama.canvas_open, app.binding_matrix.open);
            ctx.data_mut(|d| d.insert_temp(was_id, now));
        }

        // Get active layer's param_store (mutable for MIDI badges)
        let active_params = app.layer_stack.active_mut();
        if let Some(layer) = active_params {
            if !app.shader_editor.open {
                // The First run tour, once (#3126).
                let auto_id = egui::Id::new("tour_auto_started");
                if app.egui_overlay.visible
                    && crate::ui::tour::should_auto_start(&app.settings)
                    && !ctx.data(|d| d.get_temp::<bool>(auto_id).unwrap_or(false))
                {
                    ctx.data_mut(|d| d.insert_temp(auto_id, true));
                    crate::ui::tour::start(&ctx, crate::ui::tour::Tour::FirstRun);
                }
                // v2 workspace shell (#3122)
                let mut shell = crate::ui::shell::ShellState {
                    audio: &mut app.audio,
                    params: &mut layer.param_store,
                    shader_error: &shader_error,
                    uniforms: &app.uniforms,
                    effect_loader: &app.effect_loader,
                    postprocess: &mut app.master_postprocess,
                    postprocess_previous: app.master_postprocess_previous.as_ref(),
                    postprocess_modulation: &app.master_postprocess_modulation,
                    volumetric_enabled: &mut app.volumetric_enabled,
                    volumetric_params: &mut app.volumetric_params,
                    particle_count,
                    midi: &mut app.midi,
                    osc: &mut app.osc,
                    web: &mut app.web,
                    preset_store: &app.preset_store,
                    layers: &layer_infos,
                    active_layer,
                    master_chain,
                    media_info,
                    webcam_info,
                    particle_info,
                    obstacle_info,
                    lattice_info,
                    helix_info,
                    status_error: &app.status_error,
                    settings: &app.settings,
                    layer_thumbs: Some(&app.layer_thumbs),
                    postfx_matches: &postfx_matches,
                    display: app.egui_overlay.display_tex.map(|t| {
                        (
                            t,
                            app.display.width.max(1) as f32 / app.display.height.max(1) as f32,
                        )
                    }),
                    catalog_thumbs: &mut app.catalog_thumbs,
                    scene: &scene_info,
                    bindings: &app.binding_bus,
                };
                crate::ui::shell::draw_shell(&ctx, app.egui_overlay.visible, &mut shell);
                // Before the modals read their requests; the
                // tour itself draws after them (#3127).
                crate::ui::tour::gate(&ctx);
            }
            // Sync the chain's switch from Master's post-processing
            app.post_process.enabled = app.master_postprocess.enabled;
        }
        if (app.volumetric_enabled, app.volumetric_params) != vol_before {
            app.preset_store.mark_dirty();
        }
        if app.master_postprocess != pp_before {
            app.preset_store.mark_dirty();
        }

        // Draw shader editor overlay (on top of everything)
        crate::ui::panels::shader_editor::draw_shader_editor(&ctx, &mut app.shader_editor);
        crate::ui::panels::shader_editor::draw_new_effect_prompt(&ctx, &mut app.shader_editor);

        // Trama graph canvas (C toggles; hosted here like the
        // shader editor). Preview
        // textures created during last frame's execute register
        // with egui here, right before the canvas needs their
        // TextureIds; dead ones are freed on the same call.
        app.trama
            .register_previews(&app.gpu.device, &mut app.egui_overlay.renderer);
        app.layer_thumbs
            .register(&app.gpu.device, &mut app.egui_overlay.renderer);
        crate::trama::ui::canvas::follow_tour(&ctx, &mut app.trama);
        if app.shader_editor.open {
            crate::trama::ui::canvas::draw_trama_window(&ctx, &mut app.trama, &mut app.layer_stack);
        } else if app.egui_overlay.visible {
            match crate::ui::modal::bounds(&ctx) {
                Some(bounds) => crate::trama::ui::canvas::draw_trama_modal(
                    &ctx,
                    &mut app.trama,
                    &mut app.layer_stack,
                    bounds,
                ),
                // No output column this frame: the floating window.
                None => crate::trama::ui::canvas::draw_trama_window(
                    &ctx,
                    &mut app.trama,
                    &mut app.layer_stack,
                ),
            }
        }

        // The binding matrix: its requests, then the matrix.
        crate::ui::panels::binding_matrix::frame(
            &ctx,
            &mut app.binding_matrix,
            &mut app.binding_bus,
            || {
                let layers = app
                    .layer_stack
                    .layers
                    .iter()
                    .enumerate()
                    .map(|(i, l)| {
                        let effect_name = l
                            .effect_index()
                            .and_then(|idx| app.effect_loader.effects.get(idx))
                            .map(|eff| eff.name.clone())
                            .unwrap_or_default();
                        let param_names = l
                            .param_store
                            .defs
                            .iter()
                            .filter(|d| {
                                matches!(
                                    d,
                                    crate::params::ParamDef::Float { .. }
                                        | crate::params::ParamDef::Bool { .. }
                                )
                            })
                            .map(|d| d.name().to_string())
                            .collect();
                        crate::ui::panels::binding_helpers::LayerParamInfo {
                            index: i,
                            effect_name,
                            param_names,
                        }
                    })
                    .collect();
                crate::ui::panels::binding_helpers::BindingPanelInfo {
                    layers,
                    active_layer,
                    layer_count: layer_infos.len(),
                    preset_name: app
                        .preset_store
                        .current_name()
                        .unwrap_or("(unsaved)")
                        .to_string(),
                }
            },
        );

        // Over everything it points at, the modals included.
        if !app.shader_editor.open && app.egui_overlay.visible {
            crate::ui::tour::draw(&ctx);
        }

        // GPU profiler panel
        #[cfg(feature = "profiling")]
        if app.egui_overlay.visible {
            egui::Window::new("GPU Profiler")
                .default_pos([10.0, 10.0])
                .default_size([250.0, 300.0])
                .resizable(true)
                .collapsible(true)
                .show(&ctx, |ui| {
                    app.gpu_profiler.ui(ui);
                });
        }

        // Way back from full output. Drawn while the panels are
        // hidden, so the window is never a dead end.
        {
            let a = app.egui_overlay.hide_hint_alpha();
            if a > 0.01 {
                let tc = crate::ui::theme::colors::theme_colors(&ctx);
                egui::Area::new(egui::Id::new("full_output_hint"))
                    .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -28.0))
                    .interactable(false)
                    .show(&ctx, |ui| {
                        egui::Frame::new()
                            .fill(egui::Color32::from_black_alpha((190.0 * a) as u8))
                            .corner_radius(14.0)
                            .inner_margin(egui::Margin::symmetric(14, 7))
                            .show(ui, |ui| {
                                ui.label(
                                    egui::RichText::new("Full output — Esc or D for the interface")
                                        .size(12.0)
                                        .color(tc.text_primary.gamma_multiply(a)),
                                );
                            });
                    });
                ctx.request_repaint();
            }
        }

        // Draw depth download confirmation modal
        crate::ui::panels::obstacle_panel::draw_depth_download_modal(&ctx);

        // Draw quit confirmation dialog
        if app.quit_requested {
            // Track whether dialog was already showing last frame.
            // On the first frame, the Esc that opened it is still in input state,
            // so skip Esc-to-cancel until the next frame.
            let dialog_id = egui::Id::new("quit_dialog_shown");
            let was_shown: bool = ctx.data(|d| d.get_temp(dialog_id).unwrap_or(false));
            ctx.data_mut(|d| d.insert_temp(dialog_id, true));

            let tc = crate::ui::theme::colors::theme_colors(&ctx);

            egui::Window::new("Quit Fosfora?")
                .collapsible(false)
                .resizable(false)
                .fixed_size(egui::Vec2::new(280.0, 0.0))
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .show(&ctx, |ui| {
                    ui.label(
                        egui::RichText::new("Are you sure you want to quit?")
                            .size(14.0)
                            .color(tc.text_primary),
                    );
                    ui.add_space(12.0);
                    let btn_size = egui::Vec2::new(100.0, 32.0);
                    let esc_cancel = was_shown && ui.input(|i| i.key_pressed(egui::Key::Escape));
                    ui.horizontal(|ui| {
                        let quit_fill = egui::Color32::from_rgba_unmultiplied(
                            tc.error.r(),
                            tc.error.g(),
                            tc.error.b(),
                            60,
                        );
                        if ui
                            .add(
                                egui::Button::new(egui::RichText::new("Quit").color(tc.error))
                                    .fill(quit_fill)
                                    .min_size(btn_size),
                            )
                            .clicked()
                        {
                            commands::send(ui.ctx(), commands::WindowCommand::Quit);
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(egui::Button::new("Cancel").min_size(btn_size))
                                .clicked()
                                || esc_cancel
                            {
                                app.quit_requested = false;
                            }
                        });
                    });
                });
        } else {
            // Clear the flag when dialog is dismissed
            ctx.data_mut(|d| d.remove_temp::<bool>(egui::Id::new("quit_dialog_shown")));
        }
    }
    app.egui_overlay.end_frame(&app.window);
}
