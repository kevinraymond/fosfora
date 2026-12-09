use egui::{RichText, Ui};

use crate::commands::{self, MorphCommand, ParticleCommand, ParticleSetting, VideoTransport};
use crate::gpu::particle::ParticleSourceKind;
use crate::gpu::particle::morph::AutoCycle;
use crate::gpu::particle::types::ModelSampleDef;
use crate::ui::theme::colors::theme_colors;
use crate::ui::theme::tokens::*;
use crate::ui::widgets::rows;

/// Snapshot of particle system state, collected before UI borrow.
#[derive(Clone)]
pub struct ParticleInfo {
    pub alive_count: u32,
    pub max_count: u32,
    pub max_scaled_count: u32,
    pub emit_rate: f32,
    pub burst_on_beat: u32,
    pub lifetime: f32,
    /// This frame's binding output over the fields above (#4055): the rows
    /// mark it under their sliders.
    pub live: crate::gpu::particle::system::ParticleModulation,
    pub initial_speed: f32,
    pub initial_size: f32,
    #[allow(dead_code)]
    pub size_end: f32,
    pub drag: f32,
    #[allow(dead_code)]
    pub attraction_strength: f32,
    pub blend_mode: crate::gpu::particle::ParticleBlend,
    pub has_flow_field: bool,
    pub has_trails: bool,
    pub trail_length: u32,
    pub has_interaction: bool,
    pub has_sprite: bool,
    pub is_compute_raster: bool,
    // Image source info
    pub has_image_source: bool,
    /// Which kind of source is live. Typed rather than a string, so the panel
    /// cannot disagree with the particle system about what it is showing (#2011).
    pub source_kind: ParticleSourceKind,
    /// Source filename or device name
    pub source_name: String,
    /// The cameras a webcam source can be fed by, and the name of the one
    /// feeding it.
    pub webcam_devices: std::sync::Arc<[(u32, String)]>,
    pub webcam_device: String,
    pub video_playing: bool,
    pub video_looping: bool,
    pub video_speed: f32,
    pub video_position_secs: f64,
    pub video_duration_secs: f64,
    #[allow(dead_code)]
    pub is_transitioning: bool,
    pub source_loading: bool,
    /// Every source or obstacle decode in flight, for the progress rows.
    pub source_loads: Vec<crate::gpu::particle::SourceLoading>,
    /// Built-in image names (e.g. "skull", "phoenix") available for quick select.
    pub builtin_images: &'static [String],
    /// Pose + shading the live model source was sampled at (#1993). Only shown
    /// when `source_kind` is [`ParticleSourceKind::Model`].
    pub model_yaw: f32,
    pub model_pitch: f32,
    pub model_scale: f32,
    pub model_ambient: f32,
    /// Point light and god rays the same sample was lit by (#1996).
    pub model_light_mix: f32,
    pub model_light_x: f32,
    pub model_light_y: f32,
    pub model_light_z: f32,
    pub model_ray_strength: f32,
    // Splat scene state (#1800)
    pub has_splat: bool,
    /// Sorted alpha-over path active (vs weighted-average OIT). Drives the badge.
    pub splat_sorted: bool,
    /// SH degree of the loaded scene: 0 = DC only (no badge), 1–3 = view-dependent.
    pub splat_sh_degree: u8,
    /// Loaded scene filename, or empty when no scene has landed yet.
    pub splat_scene_name: String,
    /// Splats uploaded (post cull/subsample) / splats in the source file.
    pub splat_count: u32,
    pub splat_total: u32,
    pub splat_loading: bool,
    pub splat_loading_name: String,
    pub splat_progress: u8,
    pub splat_error: Option<String>,
    /// The demo scene has a published download URL (board #1859).
    pub splat_demo_available: bool,
    pub splat_demo_cached: bool,
    pub splat_demo_size_mb: u32,
    pub splat_demo_downloading: bool,
    pub splat_demo_progress: u8,
    // Morph state
    pub has_morph: bool,
    pub morph_target_count: u32,
    pub morph_source_index: u32,
    pub morph_dest_index: u32,
    pub morph_progress: f32,
    pub morph_transitioning: bool,
    pub morph_transition_style: u32,
    pub morph_auto_cycle: u32, // 0=Off, 1=OnBeat, 2=Timed
    pub morph_hold_duration: f32,
    pub morph_target_labels: Vec<String>,
}

pub fn draw_particle_panel(ui: &mut Ui, info: &ParticleInfo) {
    let tc = theme_colors(ui.ctx());

    // Alive / max count with utilization bar
    let util = if info.max_count > 0 {
        info.alive_count as f32 / info.max_count as f32
    } else {
        0.0
    };

    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format_count(info.alive_count))
                .size(SMALL_SIZE)
                .strong()
                .color(tc.text_primary),
        );
        ui.label(
            RichText::new(format!(
                "/ {} alive ({:.0}%)",
                format_count(info.max_count),
                util * 100.0,
            ))
            .size(SMALL_SIZE)
            .color(tc.text_secondary),
        );
    });

    // Utilization bar
    let bar_height = 3.0;
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), bar_height),
        egui::Sense::hover(),
    );
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 2.0, tc.widget_bg);
    let mut fill_rect = rect;
    fill_rect.set_right(rect.left() + rect.width() * util.min(1.0));
    let bar_color = if util > 0.9 {
        egui::Color32::from_rgb(0xC0, 0x40, 0x40) // Red when near capacity
    } else if util > 0.7 {
        egui::Color32::from_rgb(0xC0, 0x90, 0x30) // Yellow
    } else {
        egui::Color32::from_rgb(0x40, 0x90, 0x60) // Green
    };
    painter.rect_filled(fill_rect, 2.0, bar_color);

    ui.add_space(6.0);

    // All labels in a single wrapping row
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        // Blend mode — a sorted splat effect bypasses the OIT framebuffer, so show
        // the true active path ("sorted") rather than the pfx blend string ("oit").
        if info.splat_sorted {
            feature_badge(ui, "sorted", tc.accent);
        } else {
            feature_badge(ui, info.blend_mode.as_str(), tc.text_secondary);
        }
        // View-dependent SH bands present in the capture (#1862) — absent for a
        // DC-only scene, which is the common case for .splat and older exports.
        if info.splat_sh_degree > 0 {
            feature_badge_with_tooltip(
                ui,
                &format!("sh{}", info.splat_sh_degree),
                tc.accent,
                "Capture carries view-dependent spherical harmonics: colour \
                 re-shades as the camera orbits",
            );
        }
        // Max scaled count
        if info.max_scaled_count > 0 {
            feature_badge_with_tooltip(
                ui,
                &format!("msc: {}", format_count(info.max_scaled_count)),
                tc.text_secondary,
                &format!(
                    "Max scaled count: {} — quality multiplier won't push past this ceiling",
                    format_count(info.max_scaled_count)
                ),
            );
        }
        if info.has_flow_field {
            feature_badge(ui, "flow field", tc.accent);
        }
        if info.has_trails {
            feature_badge(ui, &format!("trails ({}pt)", info.trail_length), tc.accent);
        }
        if info.has_interaction {
            feature_badge(ui, "interaction", tc.accent);
        }
        if info.has_sprite {
            feature_badge(ui, "sprite", tc.accent);
        }
        if info.is_compute_raster {
            feature_badge(ui, "COMPUTE", egui::Color32::from_rgb(0x40, 0xC0, 0xC0));
        }
    });

    // Splat scene section (#1800, shown only for splat effects)
    if info.has_splat {
        ui.add_space(6.0);
        rows::group_label(ui, "SPLAT SCENE");

        // Scene status row
        if info.splat_scene_name.is_empty() {
            ui.label(
                RichText::new("no scene loaded")
                    .size(SMALL_SIZE)
                    .color(tc.text_secondary),
            );
        } else {
            ui.label(
                RichText::new(format!(
                    "{} — {} / {} splats",
                    info.splat_scene_name,
                    format_count(info.splat_count),
                    format_count(info.splat_total)
                ))
                .size(SMALL_SIZE)
                .color(tc.text_primary),
            );
        }

        if info.splat_loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new(format!(
                        "Loading {} ({}%)",
                        info.splat_loading_name, info.splat_progress
                    ))
                    .size(SMALL_SIZE)
                    .color(tc.text_secondary),
                );
            });
        }
        if let Some(ref err) = info.splat_error {
            ui.label(
                RichText::new(err)
                    .size(SMALL_SIZE)
                    .color(egui::Color32::from_rgb(0xC0, 0x50, 0x50)),
            );
        }

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if ui
                .add(
                    egui::Button::new(RichText::new("Load Scene…").size(SMALL_SIZE))
                        .min_size(egui::vec2(0.0, 24.0)),
                )
                .on_hover_text("Load a 3DGS capture (.ply or .splat)")
                .clicked()
            {
                commands::send(ui.ctx(), ParticleCommand::LoadSplatScene);
            }

            if info.splat_demo_downloading {
                ui.add(
                    egui::ProgressBar::new(info.splat_demo_progress as f32 / 100.0)
                        .desired_width(90.0)
                        .text(RichText::new("demo…").size(SMALL_SIZE)),
                );
            } else if info.splat_demo_available && !info.splat_demo_cached {
                if ui
                    .add(
                        egui::Button::new(RichText::new("Download Demo").size(SMALL_SIZE))
                            .min_size(egui::vec2(0.0, 24.0)),
                    )
                    .on_hover_text(format!(
                        "Fetch the demo capture (~{} MB, cached locally)",
                        info.splat_demo_size_mb
                    ))
                    .clicked()
                {
                    commands::send(ui.ctx(), ParticleCommand::DownloadSplatDemo);
                }
            }
        });
        if !info.splat_demo_available && !info.splat_demo_cached && info.splat_scene_name.is_empty()
        {
            ui.label(
                RichText::new(
                    "No demo published yet — use Load Scene… or drop a file at \
                     ~/.config/fosfora/splats/phosphor_demo.splat",
                )
                .size(SMALL_SIZE)
                .color(tc.text_secondary),
            );
        }
    }

    // Image source section (shown only for image emitter effects)
    if info.has_image_source {
        // --- Source picker ---
        // Every effect here re-makes whatever media it is pointed at, so being able to
        // change that media is the whole point of them. Emits the three signals main.rs
        // has always consumed (particle_select_builtin / particle_load_image /
        // particle_load_video) — before this the handlers were unreachable and the only
        // way to change a source was to edit the .pfx by hand (board #2002).
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;

            let mut selected_builtin = String::new();
            // Distinct salt: the combo's own widget state must not share an Id with the
            // temp slot the selection is handed off in.
            egui::ComboBox::from_id_salt("particle_builtin_combo")
                .selected_text(RichText::new("Built-in").size(SMALL_SIZE))
                .width(90.0)
                .show_ui(ui, |ui| {
                    for name in info.builtin_images {
                        if ui.selectable_label(false, name.as_str()).clicked() {
                            selected_builtin = name.clone();
                        }
                    }
                });
            if !selected_builtin.is_empty() {
                commands::send(
                    ui.ctx(),
                    ParticleCommand::SelectBuiltinImage(selected_builtin),
                );
            }

            if ui
                .add_enabled(
                    !info.source_loading,
                    egui::Button::new(RichText::new("Image…").size(SMALL_SIZE))
                        .min_size(egui::vec2(0.0, 24.0)),
                )
                .on_hover_text("Load a still, GIF or animated WebP as the source")
                .clicked()
            {
                commands::send(ui.ctx(), ParticleCommand::LoadImage);
            }

            #[cfg(feature = "video")]
            if ui
                .add_enabled(
                    !info.source_loading,
                    egui::Button::new(RichText::new("Video…").size(SMALL_SIZE))
                        .min_size(egui::vec2(0.0, 24.0)),
                )
                .on_hover_text("Load a video file as the source (needs ffmpeg on PATH)")
                .clicked()
            {
                commands::send(ui.ctx(), ParticleCommand::LoadVideo);
            }

            // Live camera source. main.rs has handled `particle_webcam` all along, and
            // presets restore it, but nothing sent it, so a webcam source could only
            // come from a preset file (#105).
            #[cfg(feature = "webcam")]
            if ui
                .add_enabled(
                    !info.source_loading,
                    egui::Button::new(RichText::new("Webcam").size(SMALL_SIZE))
                        .min_size(egui::vec2(0.0, 24.0)),
                )
                .on_hover_text("Use the live camera as the source")
                .clicked()
            {
                commands::send(ui.ctx(), ParticleCommand::UseWebcam(None));
            }

            // 3D model source (#1993). Rendered to a frame and sampled like an
            // image, so it works in every effect on this panel.
            if ui
                .add_enabled(
                    !info.source_loading,
                    egui::Button::new(RichText::new("Model…").size(SMALL_SIZE))
                        .min_size(egui::vec2(0.0, 24.0)),
                )
                .on_hover_text(
                    "Load a 3D model (.glb/.gltf mesh or .ply/.splat cloud) as the source",
                )
                .clicked()
            {
                commands::send(ui.ctx(), ParticleCommand::LoadModel);
            }
        });

        // Which source is actually live. Without it there is no way to tell a failed load
        // from one that silently landed on the same-looking frame.
        if !info.source_name.is_empty() {
            let kind = match info.source_kind {
                ParticleSourceKind::Video => "video",
                ParticleSourceKind::Webcam => "webcam",
                ParticleSourceKind::Model => "model",
                ParticleSourceKind::Image | ParticleSourceKind::None => "image",
            };
            ui.label(
                RichText::new(format!("{kind}: {}", info.source_name))
                    .size(SMALL_SIZE)
                    .color(tc.text_secondary),
            );
        }

        // Which camera or stream feeds a webcam source. Saved with the
        // preset, so presets can each use another one.
        if info.source_kind == ParticleSourceKind::Webcam && info.webcam_devices.len() > 1 {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Camera")
                        .size(SMALL_SIZE)
                        .color(tc.text_secondary),
                );
                let shown = crate::ui::widgets::truncate_chars(&info.webcam_device, 24);
                egui::ComboBox::from_id_salt("particle_webcam_device_combo")
                    .selected_text(RichText::new(shown).size(SMALL_SIZE))
                    .width(ui.available_width() - 4.0)
                    .show_ui(ui, |ui| {
                        for (_, name) in info.webcam_devices.iter() {
                            let selected = *name == info.webcam_device;
                            if ui
                                .selectable_label(selected, RichText::new(name).size(SMALL_SIZE))
                                .clicked()
                                && !selected
                            {
                                commands::send(
                                    ui.ctx(),
                                    ParticleCommand::UseWebcam(Some(name.clone())),
                                );
                            }
                        }
                    });
            });
        }

        // One row per source or obstacle still decoding: what, how far, and a
        // way to stop it (#3159). A video decodes every frame before it plays.
        for l in &info.source_loads {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new(format!("Loading {}", l.name))
                        .size(SMALL_SIZE)
                        .color(tc.text_secondary),
                );
                let (fraction, words) = if l.total > 0 {
                    (
                        l.done as f32 / l.total as f32,
                        format!("{} of {} frames", l.done.min(l.total), l.total),
                    )
                } else {
                    (0.0, "reading the file".to_string())
                };
                ui.add(
                    egui::ProgressBar::new(fraction.clamp(0.0, 1.0))
                        .desired_width(120.0)
                        .text(RichText::new(words).size(SMALL_SIZE)),
                );
                ui.label(
                    RichText::new(format!("{:.0} s", l.secs))
                        .size(SMALL_SIZE)
                        .color(tc.text_secondary),
                );
                if ui.small_button("Cancel").clicked() {
                    ui.ctx()
                        .data_mut(|d| d.insert_temp(egui::Id::new("cancel_source_load"), l.index));
                }
            });
            ui.ctx().request_repaint();
        }

        // Model pose and lighting (#1993, #1996). A model source is a STILL:
        // moving one of these re-rasters and re-samples, which is why they commit
        // on release rather than on every tick — sampling per drag-frame would
        // stall on a 16MB readback each time.
        if info.source_kind == ParticleSourceKind::Model {
            ui.add_space(2.0);
            let mut pose = [
                info.model_yaw,
                info.model_pitch,
                info.model_scale,
                info.model_ambient,
                info.model_light_mix,
                info.model_light_x,
                info.model_light_y,
                info.model_light_z,
                info.model_ray_strength,
            ];
            // (label, index, range, decimals, suffix). The suffix is carried
            // rather than inferred from the index — the old formatter keyed "x"
            // off `idx == 2`, which silently mislabels the moment a row moves.
            //
            // Light XYZ span slightly beyond the unit bounding radius every model
            // is normalized to, so the light reaches from dead centre (inside a
            // hollow form — the #1996 picture) to just outside the silhouette.
            let rows: [(&str, usize, std::ops::RangeInclusive<f32>, usize, &str); 9] = [
                ("Yaw", 0, -180.0..=180.0, 0, "°"),
                // Full turn, not ±90. glTF is Y-up but Blender exports Z-up, so a
                // model that arrives lying on its back or fully inverted is
                // ordinary — and ±90 cannot reach the 180° that rights it. The
                // raster itself preserves orientation (there is a test), so the
                // only thing standing between a user and a correct model was
                // slider range.
                ("Pitch", 1, -180.0..=180.0, 0, "°"),
                ("Zoom", 2, 0.3..=3.0, 2, "x"),
                ("Ambient", 3, 0.0..=1.0, 2, ""),
                ("Light mix", 4, 0.0..=1.0, 2, ""),
                ("Light X", 5, -1.5..=1.5, 2, ""),
                ("Light Y", 6, -1.5..=1.5, 2, ""),
                ("Light Z", 7, -1.5..=1.5, 2, ""),
                ("Rays", 8, 0.0..=1.0, 2, ""),
            ];
            let mut committed = false;
            for (label, idx, range, decimals, suffix) in rows {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(label)
                            .size(SMALL_SIZE)
                            .color(tc.text_secondary),
                    );
                    let r = ui.add(
                        egui::Slider::new(&mut pose[idx], range)
                            .show_value(true)
                            .custom_formatter(move |v, _| format!("{:.*}{}", decimals, v, suffix)),
                    );
                    // Commit on release, not on change: a live drag would re-raster
                    // and read back the whole 2048² frame every tick.
                    if r.drag_stopped() || (r.changed() && !r.dragged()) {
                        committed = true;
                    }
                });
            }
            if committed {
                commands::send(
                    ui.ctx(),
                    ParticleCommand::ModelPose(ModelSampleDef {
                        yaw_degrees: pose[0],
                        pitch_degrees: pose[1],
                        scale: pose[2],
                        ambient: pose[3],
                        light_mix: pose[4],
                        light_x: pose[5],
                        light_y: pose[6],
                        light_z: pose[7],
                        ray_strength: pose[8],
                    }),
                );
            }
        }

        // Video transport controls (only when video source is active)
        if info.source_kind == ParticleSourceKind::Video {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let play_label = if info.video_playing { "Pause" } else { "Play" };
                if ui
                    .add(
                        egui::Button::new(RichText::new(play_label).size(SMALL_SIZE))
                            .min_size(egui::vec2(0.0, 24.0)),
                    )
                    .clicked()
                {
                    commands::send(ui.ctx(), VideoTransport::Playing(!info.video_playing));
                }
                let loop_label = if info.video_looping {
                    "Loop: On"
                } else {
                    "Loop: Off"
                };
                if ui
                    .add(
                        egui::Button::new(RichText::new(loop_label).size(SMALL_SIZE))
                            .min_size(egui::vec2(0.0, 24.0)),
                    )
                    .clicked()
                {
                    commands::send(ui.ctx(), VideoTransport::Looping(!info.video_looping));
                }
            });

            // Speed slider
            let mut speed = info.video_speed;
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Speed")
                        .size(SMALL_SIZE)
                        .color(tc.text_secondary),
                );
                let r = ui.add(
                    egui::Slider::new(&mut speed, 0.1..=4.0)
                        .show_value(true)
                        .custom_formatter(|v, _| format!("{:.1}x", v)),
                );
                if r.changed() {
                    commands::send(ui.ctx(), VideoTransport::Speed(speed));
                }
            });

            // Seek bar
            if info.video_duration_secs > 0.0 {
                let mut pos = info.video_position_secs as f32;
                let dur = info.video_duration_secs as f32;
                ui.horizontal(|ui| {
                    let r = ui.add(
                        egui::Slider::new(&mut pos, 0.0..=dur)
                            .show_value(false)
                            .custom_formatter(|v, _| {
                                let s = v as u32;
                                format!("{}:{:02}", s / 60, s % 60)
                            }),
                    );
                    ui.label(
                        RichText::new(format!(
                            "{:.0}:{:02.0} / {:.0}:{:02.0}",
                            (info.video_position_secs as u32) / 60,
                            (info.video_position_secs as u32) % 60,
                            (info.video_duration_secs as u32) / 60,
                            (info.video_duration_secs as u32) % 60,
                        ))
                        .size(SMALL_SIZE)
                        .color(tc.text_secondary),
                    );
                    if r.changed() {
                        commands::send(ui.ctx(), VideoTransport::Seek(pos as f64));
                    }
                });
            }
        }
        ui.add_space(4.0);
    }

    // Morph section
    if info.has_morph {
        let morph_purple = egui::Color32::from_rgb(0xC0, 0x80, 0xE0);

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            feature_badge(ui, "MORPH", morph_purple);
            if info.morph_transitioning {
                ui.label(
                    RichText::new(format!("{:.0}%", info.morph_progress * 100.0))
                        .size(SMALL_SIZE - 1.0)
                        .color(tc.accent),
                );
            }
        });

        // Transition progress bar
        let bar_height = 3.0;
        let (rect, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), bar_height),
            egui::Sense::hover(),
        );
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 2.0, tc.widget_bg);
        if info.morph_transitioning {
            let mut fill_rect = rect;
            fill_rect.set_right(rect.left() + rect.width() * info.morph_progress.min(1.0));
            painter.rect_filled(fill_rect, 2.0, morph_purple);
        }

        ui.add_space(4.0);

        // --- Target slot grid ---
        // Track which slot is selected for replacement (persisted across frames)
        let sel_id = egui::Id::new("morph_selected_slot");
        let selected_slot: Option<u32> = ui.ctx().data(|d| d.get_temp(sel_id));

        // 4 fixed slots in a row: click to morph, right-click or select to replace
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            for i in 0..4u32 {
                let has_target = i < info.morph_target_count;
                let label = if has_target {
                    info.morph_target_labels
                        .get(i as usize)
                        .cloned()
                        .unwrap_or_else(|| format!("{}", i))
                } else {
                    "empty".to_string()
                };
                let is_current =
                    has_target && !info.morph_transitioning && i == info.morph_dest_index;
                let is_morphing_to =
                    has_target && info.morph_transitioning && i == info.morph_dest_index;
                let is_selected = selected_slot == Some(i);

                // Each state in words or fill, not in hue (#3125): the shape
                // it holds is the selection fill, the one it is morphing to has
                // an arrow and an outline, the slot picked for replacing says so.
                let sz = SMALL_SIZE;
                let btn = if is_selected {
                    egui::Button::new(RichText::new(format!("Replace: {label}")).size(sz))
                        .stroke(egui::Stroke::new(2.0_f32, tc.text_primary))
                } else if is_current {
                    egui::Button::new(RichText::new(&label).size(sz).color(tc.on_selection))
                        .fill(tc.selection)
                } else if is_morphing_to {
                    egui::Button::new(RichText::new(format!("\u{2192} {label}")).size(sz))
                        .stroke(egui::Stroke::new(2.0_f32, tc.text_primary))
                } else if !has_target {
                    egui::Button::new(
                        RichText::new(&label)
                            .size(sz)
                            .color(tc.text_secondary.gamma_multiply(0.5)),
                    )
                } else {
                    egui::Button::new(RichText::new(&label).size(sz))
                };

                let resp = ui.add(btn.min_size(egui::vec2(0.0, 20.0)));

                if resp.clicked() && has_target {
                    if is_selected {
                        // Deselect
                        ui.ctx().data_mut(|d| d.remove_temp::<u32>(sel_id));
                    } else {
                        // Morph to this target
                        commands::send(ui.ctx(), MorphCommand::Trigger(i));
                    }
                }
                if resp.secondary_clicked() {
                    // Toggle select for replacement
                    if is_selected {
                        ui.ctx().data_mut(|d| d.remove_temp::<u32>(sel_id));
                    } else {
                        ui.ctx().data_mut(|d| d.insert_temp(sel_id, i));
                    }
                }
                if !has_target && resp.clicked() {
                    // Select empty slot
                    ui.ctx().data_mut(|d| d.insert_temp(sel_id, i));
                }
            }
        });

        // Show slot action hint
        if let Some(slot) = selected_slot {
            let slot_label = if slot < info.morph_target_count {
                info.morph_target_labels
                    .get(slot as usize)
                    .cloned()
                    .unwrap_or_else(|| format!("{}", slot))
            } else {
                "empty".to_string()
            };
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("Slot {} [{}]", slot, slot_label))
                        .size(SMALL_SIZE - 1.0)
                        .color(egui::Color32::from_rgb(0xA0, 0x60, 0x30)),
                );
                if slot < info.morph_target_count {
                    if ui
                        .add(
                            egui::Button::new(RichText::new("Clear").size(SMALL_SIZE - 1.0))
                                .min_size(egui::vec2(0.0, 18.0)),
                        )
                        .clicked()
                    {
                        ui.ctx().data_mut(|d| d.remove_temp::<u32>(sel_id));
                        commands::send(ui.ctx(), MorphCommand::ClearSlot(slot));
                    }
                }
            });
        }

        // --- Manual blend slider ---
        if info.morph_target_count >= 2 {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                // Source/dest selectors
                let src_label = info
                    .morph_target_labels
                    .get(info.morph_source_index as usize)
                    .cloned()
                    .unwrap_or_else(|| format!("{}", info.morph_source_index));
                let dst_label = info
                    .morph_target_labels
                    .get(info.morph_dest_index as usize)
                    .cloned()
                    .unwrap_or_else(|| format!("{}", info.morph_dest_index));

                // Source picker
                let mut src = info.morph_source_index;
                egui::ComboBox::from_id_salt("morph_blend_src")
                    .selected_text(RichText::new(&src_label).size(SMALL_SIZE - 1.0))
                    .width(50.0)
                    .show_ui(ui, |ui| {
                        for i in 0..info.morph_target_count {
                            let label = info
                                .morph_target_labels
                                .get(i as usize)
                                .cloned()
                                .unwrap_or_else(|| format!("{}", i));
                            if ui.selectable_label(src == i, &label).clicked() {
                                src = i;
                            }
                        }
                    });

                // Progress slider
                let mut progress = info.morph_progress;
                let r = ui.add(
                    egui::Slider::new(&mut progress, 0.0..=1.0)
                        .show_value(false)
                        .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
                );

                // Dest picker
                let mut dst = info.morph_dest_index;
                egui::ComboBox::from_id_salt("morph_blend_dst")
                    .selected_text(RichText::new(&dst_label).size(SMALL_SIZE - 1.0))
                    .width(50.0)
                    .show_ui(ui, |ui| {
                        for i in 0..info.morph_target_count {
                            let label = info
                                .morph_target_labels
                                .get(i as usize)
                                .cloned()
                                .unwrap_or_else(|| format!("{}", i));
                            if ui.selectable_label(dst == i, &label).clicked() {
                                dst = i;
                            }
                        }
                    });

                // Emit changes
                if r.dragged() || r.changed() {
                    commands::send(ui.ctx(), MorphCommand::Blend(progress));
                }
                if src != info.morph_source_index {
                    commands::send(ui.ctx(), MorphCommand::SetSource(src));
                }
                if dst != info.morph_dest_index {
                    commands::send(ui.ctx(), MorphCommand::Trigger(dst));
                }
            });
        }

        ui.add_space(2.0);

        // --- Add targets row ---
        // The selected slot (or next empty, or last) is the destination
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            if ui
                .add(
                    egui::Button::new(RichText::new("Image").size(SMALL_SIZE - 1.0))
                        .min_size(egui::vec2(0.0, 20.0)),
                )
                .clicked()
            {
                {
                    let slot = take_selected_slot(ui.ctx());
                    commands::send(ui.ctx(), MorphCommand::LoadImage { slot });
                };
            }
            // Geometry dropdown
            let geo_shapes = ["circle", "ring", "grid", "spiral", "heart", "star"];
            let mut selected_geo = String::new();
            egui::ComboBox::from_id_salt("morph_add_geometry")
                .selected_text(RichText::new("Shape").size(SMALL_SIZE - 1.0))
                .width(55.0)
                .show_ui(ui, |ui| {
                    for shape in &geo_shapes {
                        if ui.selectable_label(false, *shape).clicked() {
                            selected_geo = (*shape).to_string();
                        }
                    }
                });
            if !selected_geo.is_empty() {
                {
                    let slot = take_selected_slot(ui.ctx());
                    commands::send(
                        ui.ctx(),
                        MorphCommand::AddGeometry {
                            slot,
                            shape: selected_geo,
                        },
                    );
                };
            }
            if ui
                .add(
                    egui::Button::new(RichText::new("Snap").size(SMALL_SIZE - 1.0))
                        .min_size(egui::vec2(0.0, 20.0)),
                )
                .clicked()
            {
                {
                    let slot = take_selected_slot(ui.ctx());
                    commands::send(ui.ctx(), MorphCommand::Snapshot { slot });
                };
            }
            #[cfg(feature = "video")]
            if ui
                .add(
                    egui::Button::new(RichText::new("Video").size(SMALL_SIZE - 1.0))
                        .min_size(egui::vec2(0.0, 20.0)),
                )
                .clicked()
            {
                {
                    let slot = take_selected_slot(ui.ctx());
                    commands::send(ui.ctx(), MorphCommand::LoadVideo { slot });
                };
            }
            // A model can only ever be a morph TARGET (#1993) — the base aux is four
            // interleaved slots, so writing a flat source over it does not replace the
            // picture.
            if ui
                .add(
                    egui::Button::new(RichText::new("Model").size(SMALL_SIZE - 1.0))
                        .min_size(egui::vec2(0.0, 20.0)),
                )
                .on_hover_text("Load a 3D model into the selected slot (or the next empty one)")
                .clicked()
            {
                {
                    let slot = take_selected_slot(ui.ctx());
                    commands::send(ui.ctx(), MorphCommand::LoadModel { slot });
                };
            }
        });

        // Text input
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            let text_id = egui::Id::new("morph_text_input_buf");
            let mut text_buf: String = ui
                .ctx()
                .data_mut(|d| d.get_persisted_mut_or_default::<String>(text_id).clone());
            let te = ui.add(
                egui::TextEdit::singleline(&mut text_buf)
                    .desired_width(ui.available_width() - 42.0)
                    .hint_text("Text...")
                    .font(egui::TextStyle::Small),
            );
            if te.changed() {
                let buf = text_buf.clone();
                ui.ctx().data_mut(|d| {
                    *d.get_persisted_mut_or_default::<String>(text_id) = buf;
                });
            }
            let enter_pressed = te.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let add_clicked = ui
                .add(
                    egui::Button::new(RichText::new("Add").size(SMALL_SIZE - 1.0))
                        .min_size(egui::vec2(0.0, 20.0)),
                )
                .clicked();
            if (add_clicked || enter_pressed) && !text_buf.is_empty() {
                let text = text_buf.clone();
                ui.ctx().data_mut(|d| {
                    *d.get_persisted_mut_or_default::<String>(text_id) = String::new();
                });
                let slot = take_selected_slot(ui.ctx());
                commands::send(ui.ctx(), MorphCommand::AddText { slot, text });
            }
        });

        ui.add_space(2.0);

        // --- Settings (compact) ---
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            // Style
            let style_labels = ["Spring", "Explode", "Flow", "Cascade", "Direct"];
            let mut style = info.morph_transition_style;
            egui::ComboBox::from_id_salt("morph_style")
                .selected_text(
                    RichText::new(style_labels[style.min(4) as usize]).size(SMALL_SIZE - 1.0),
                )
                .width(60.0)
                .show_ui(ui, |ui| {
                    for (i, label) in style_labels.iter().enumerate() {
                        if ui.selectable_label(style == i as u32, *label).clicked() {
                            style = i as u32;
                            commands::send(ui.ctx(), MorphCommand::Style(style));
                        }
                    }
                });
            // Cycle
            let cycle_labels = ["Off", "Beat", "Timed"];
            let mut cycle_mode = info.morph_auto_cycle;
            egui::ComboBox::from_id_salt("morph_auto_cycle")
                .selected_text(
                    RichText::new(cycle_labels[cycle_mode.min(2) as usize]).size(SMALL_SIZE - 1.0),
                )
                .width(48.0)
                .show_ui(ui, |ui| {
                    for (i, label) in cycle_labels.iter().enumerate() {
                        if ui
                            .selectable_label(cycle_mode == i as u32, *label)
                            .clicked()
                        {
                            cycle_mode = i as u32;
                            commands::send(
                                ui.ctx(),
                                MorphCommand::AutoCycle(match i {
                                    0 => AutoCycle::Off,
                                    1 => AutoCycle::OnBeat,
                                    _ => AutoCycle::Timed(4.0),
                                }),
                            );
                        }
                    }
                });
            // Hold
            let mut hold = info.morph_hold_duration;
            // Temporarily shrink body text for this widget
            let prev = ui.style().text_styles[&egui::TextStyle::Body].size;
            ui.style_mut()
                .text_styles
                .get_mut(&egui::TextStyle::Body)
                .expect("egui always has Body text style")
                .size = SMALL_SIZE - 1.0;
            let r = ui.add(
                egui::DragValue::new(&mut hold)
                    .range(0.0..=8.0)
                    .speed(0.05)
                    .suffix("s")
                    .custom_formatter(|v, _| format!("{:.1}s", v)),
            );
            ui.style_mut()
                .text_styles
                .get_mut(&egui::TextStyle::Body)
                .expect("egui always has Body text style")
                .size = prev;
            if r.changed() {
                commands::send(ui.ctx(), MorphCommand::HoldDuration(hold));
            }
            r.on_hover_text("Hold duration");
        });

        ui.add_space(4.0);
    }

    ui.add_space(6.0);

    // Editable params (communicated back via egui temp data)
    let mut emit_rate = info.emit_rate;
    let mut burst = info.burst_on_beat;
    let mut lifetime = info.lifetime;
    let mut speed = info.initial_speed;
    let mut size = info.initial_size;
    let mut drag = info.drag;
    let mut trail_len = info.trail_length;

    // Dynamic ranges: extend to include current value so out-of-range
    // values (e.g. Raster's emit_rate=100K, lifetime=999) aren't silently
    // clamped by the slider, which would corrupt ps.def every frame.
    let emit_max = emit_rate.max(info.max_count as f32 * 0.1).max(5000.0);
    let burst_max = burst.max(2000);
    let life_max = lifetime.max(30.0);
    let speed_min = speed.min(0.0);
    let speed_max = speed.max(2.0);
    let speed_log = speed > 0.0;
    let size_min = size.min(0.001);
    let size_max = size.max(0.1);
    let drag_min = drag.min(0.8);

    // Shared aligned rows; each edit is posted via temp data for main.rs to apply.
    let live = &info.live;
    if rows::ParamRow::new("Emit rate")
        .logarithmic(true)
        .formatter(|v| format!("{v:.0}/s"))
        .live(live.emit_rate.map(f64::from))
        .show_slider(ui, &mut emit_rate, 10.0..=emit_max)
        .changed
    {
        commands::send(ui.ctx(), ParticleSetting::EmitRate(emit_rate));
    }
    if rows::ParamRow::new("Burst")
        .live(live.burst_on_beat.map(f64::from))
        .show_slider(ui, &mut burst, 0..=burst_max)
        .changed
    {
        commands::send(ui.ctx(), ParticleSetting::BurstOnBeat(burst));
    }
    if rows::ParamRow::new("Lifetime")
        .formatter(|v| format!("{v:.1}s"))
        .live(live.lifetime.map(f64::from))
        .show_slider(ui, &mut lifetime, 0.5..=life_max)
        .changed
    {
        commands::send(ui.ctx(), ParticleSetting::Lifetime(lifetime));
    }
    if rows::ParamRow::new("Speed")
        .logarithmic(speed_log)
        .formatter(|v| format!("{v:.3}"))
        .live(live.initial_speed.map(f64::from))
        .show_slider(ui, &mut speed, speed_min..=speed_max)
        .changed
    {
        commands::send(ui.ctx(), ParticleSetting::Speed(speed));
    }
    if rows::ParamRow::new("Size")
        .logarithmic(true)
        .formatter(|v| format!("{v:.4}"))
        .live(live.initial_size.map(f64::from))
        .show_slider(ui, &mut size, size_min..=size_max)
        .changed
    {
        commands::send(ui.ctx(), ParticleSetting::Size(size));
    }
    if rows::ParamRow::new("Drag")
        .formatter(|v| format!("{v:.3}"))
        .live(live.drag.map(f64::from))
        .show_slider(ui, &mut drag, drag_min..=1.0)
        .changed
    {
        commands::send(ui.ctx(), ParticleSetting::Drag(drag));
    }
    // Trail length: 0/1 = off (drop to short/no trails to judge trajectories).
    // Always shown so the user can turn trails on for an effect that ships without.
    if rows::ParamRow::new("Trail length")
        .formatter(|v| {
            if v < 2.0 {
                "off".to_string()
            } else {
                format!("{v:.0}pt")
            }
        })
        .show_slider(ui, &mut trail_len, 0..=32)
        .changed
    {
        commands::send(ui.ctx(), ParticleSetting::TrailLength(trail_len));
    }
}

fn feature_badge_with_tooltip(ui: &mut Ui, text: &str, color: egui::Color32, tooltip: &str) {
    let tc = theme_colors(ui.ctx());
    let resp = egui::Frame::NONE
        .fill(tc.widget_bg)
        .corner_radius(3.0)
        .inner_margin(egui::Margin::symmetric(4, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(SMALL_SIZE - 1.0).color(color));
        })
        .response;
    resp.on_hover_text(tooltip);
}

fn feature_badge(ui: &mut Ui, text: &str, color: egui::Color32) {
    let tc = theme_colors(ui.ctx());
    egui::Frame::NONE
        .fill(tc.widget_bg)
        .corner_radius(3.0)
        .inner_margin(egui::Margin::symmetric(4, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(SMALL_SIZE - 1.0).color(color));
        });
}

fn format_count(n: u32) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f32 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f32 / 1_000.0)
    } else {
        format!("{}", n)
    }
}

/// The morph slot picked for replacing, which a new target then goes into.
/// The pick ends with the target that used it.
fn take_selected_slot(ctx: &egui::Context) -> Option<u32> {
    ctx.data_mut(|d| d.remove_temp(egui::Id::new("morph_selected_slot")))
}
