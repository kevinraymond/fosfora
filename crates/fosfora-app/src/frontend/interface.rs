//! One frame of the interface: gather what the panels show, then draw them.

use super::*;
use crate::gpu::layer::{ChainBadge, LayerInfo};
use crate::ui::panels::helix_panel::HelixInfo;
use crate::ui::panels::lattice_panel::LatticeInfo;
use crate::ui::panels::media_panel::MediaInfo;
use crate::ui::panels::obstacle_panel::ObstacleInfo;
use crate::ui::panels::particle_panel::ParticleInfo;
use crate::ui::panels::scene_panel::SceneInfo;
use crate::ui::panels::webcam_panel::WebcamInfo;

/// What the shell shows, read from the app before the shell borrows it.
struct Shown {
    layer_infos: Vec<LayerInfo>,
    /// Which layers' effects suggest exactly the post-processing Master has
    /// now: the Master inspector's provenance line.
    postfx_matches: Vec<bool>,
    master_chain: Option<ChainBadge>,
    active_layer: usize,
    particle_info: Option<ParticleInfo>,
    particle_count: Option<u32>,
    lattice_info: Option<LatticeInfo>,
    helix_info: Option<HelixInfo>,
    obstacle_info: Option<ObstacleInfo>,
    shader_error: Option<String>,
    media_info: Option<MediaInfo>,
    webcam_info: Option<WebcamInfo>,
    scene_info: SceneInfo,
}

fn gather(app: &App) -> Shown {
    let particle_info = snapshots::particle(app);
    Shown {
        layer_infos: app.layer_infos(),
        postfx_matches: app
            .layer_stack
            .layers
            .iter()
            .map(|l| l.postprocess == app.master_postprocess)
            .collect(),
        master_chain: app.master_chain_badge(),
        active_layer: app.layer_stack.active_layer,
        particle_count: particle_info.as_ref().map(|p| p.max_count),
        particle_info,
        lattice_info: snapshots::lattice(app),
        helix_info: snapshots::helix(app),
        obstacle_info: snapshots::obstacle(app),
        shader_error: snapshots::shader_error(app),
        media_info: snapshots::media(app),
        webcam_info: snapshots::webcam(app),
        scene_info: app.scene_info(),
    }
}

pub(super) fn draw(app: &mut App) {
    let shown = gather(app);
    let (active_layer, layer_count) = (shown.active_layer, shown.layer_infos.len());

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
    let ctx = &app.egui_overlay.context();
    snapshots::publish_recording_and_network(app, ctx);
    snapshots::publish_outputs_and_presets(app, ctx);

    // Sync compile errors into shader editor
    if app.shader_editor.open {
        app.shader_editor.compile_error = app
            .layer_stack
            .active()
            .and_then(|l| l.shader_error().map(|s| s.to_string()));
    }

    keep_modals_in_build(app, ctx);
    shell(app, ctx, shown);
    editors(app, ctx);
    binding_matrix(app, ctx, active_layer, layer_count);

    // Over everything it points at, the modals included.
    if !app.shader_editor.open && app.egui_overlay.visible {
        crate::ui::tour::draw(ctx);
    }

    // GPU profiler panel
    #[cfg(feature = "profiling")]
    if app.egui_overlay.visible {
        egui::Window::new("GPU Profiler")
            .default_pos([10.0, 10.0])
            .default_size([250.0, 300.0])
            .resizable(true)
            .collapsible(true)
            .show(ctx, |ui| {
                app.gpu_profiler.ui(ui);
            });
    }

    full_output_hint(app, ctx);
    crate::ui::panels::obstacle_panel::draw_depth_download_modal(ctx);
    quit_dialog(app, ctx);
    app.egui_overlay.end_frame(&app.window);
}

fn keep_modals_in_build(app: &mut App, ctx: &egui::Context) {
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
            Workspace::Build.write(ctx);
        } else if Workspace::read(ctx) != Workspace::Build {
            app.trama.canvas_open = false;
            app.binding_matrix.open = false;
        }
        let now = (app.trama.canvas_open, app.binding_matrix.open);
        ctx.data_mut(|d| d.insert_temp(was_id, now));
    }
}

/// The workspace shell, over the selected layer's parameters.
fn shell(app: &mut App, ctx: &egui::Context, shown: Shown) {
    let Shown {
        layer_infos,
        postfx_matches,
        master_chain,
        active_layer,
        particle_info,
        particle_count,
        lattice_info,
        helix_info,
        obstacle_info,
        shader_error,
        media_info,
        webcam_info,
        scene_info,
    } = shown;
    // Snapshot global volumetric state so a slider drag in the
    // panel below (which mutates it by &mut) marks the preset
    // dirty, like the other panels do.
    let vol_before = (app.volumetric_enabled, app.volumetric_params);
    // Same for Master's post-processing, which no panel marks.
    let pp_before = app.master_postprocess.clone();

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
                crate::ui::tour::start(ctx, crate::ui::tour::Tour::FirstRun);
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
            crate::ui::shell::draw_shell(ctx, app.egui_overlay.visible, &mut shell);
            // Before the modals read their requests; the
            // tour itself draws after them (#3127).
            crate::ui::tour::gate(ctx);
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
}

/// The shader editor and the trama canvas.
fn editors(app: &mut App, ctx: &egui::Context) {
    // Draw shader editor overlay (on top of everything)
    crate::ui::panels::shader_editor::draw_shader_editor(ctx, &mut app.shader_editor);
    crate::ui::panels::shader_editor::draw_new_effect_prompt(ctx, &mut app.shader_editor);

    // Trama graph canvas (C toggles; hosted here like the
    // shader editor). Preview
    // textures created during last frame's execute register
    // with egui here, right before the canvas needs their
    // TextureIds; dead ones are freed on the same call.
    app.trama
        .register_previews(&app.gpu.device, &mut app.egui_overlay.renderer);
    app.layer_thumbs
        .register(&app.gpu.device, &mut app.egui_overlay.renderer);
    crate::trama::ui::canvas::follow_tour(ctx, &mut app.trama);
    if app.shader_editor.open {
        crate::trama::ui::canvas::draw_trama_window(ctx, &mut app.trama, &mut app.layer_stack);
    } else if app.egui_overlay.visible {
        match crate::ui::modal::bounds(ctx) {
            Some(bounds) => crate::trama::ui::canvas::draw_trama_modal(
                ctx,
                &mut app.trama,
                &mut app.layer_stack,
                bounds,
            ),
            // No output column this frame: the floating window.
            None => crate::trama::ui::canvas::draw_trama_window(
                ctx,
                &mut app.trama,
                &mut app.layer_stack,
            ),
        }
    }
}

fn binding_matrix(app: &mut App, ctx: &egui::Context, active_layer: usize, layer_count: usize) {
    // The binding matrix: its requests, then the matrix.
    crate::ui::panels::binding_matrix::frame(
        ctx,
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
                layer_count,
                preset_name: app
                    .preset_store
                    .current_name()
                    .unwrap_or("(unsaved)")
                    .to_string(),
            }
        },
    );
}

fn full_output_hint(app: &App, ctx: &egui::Context) {
    // Way back from full output. Drawn while the panels are
    // hidden, so the window is never a dead end.
    {
        let a = app.egui_overlay.hide_hint_alpha();
        if a > 0.01 {
            let tc = crate::ui::theme::colors::theme_colors(ctx);
            egui::Area::new(egui::Id::new("full_output_hint"))
                .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -28.0))
                .interactable(false)
                .show(ctx, |ui| {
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
}

fn quit_dialog(app: &mut App, ctx: &egui::Context) {
    // Draw quit confirmation dialog
    if app.quit_requested {
        // Track whether dialog was already showing last frame.
        // On the first frame, the Esc that opened it is still in input state,
        // so skip Esc-to-cancel until the next frame.
        let dialog_id = egui::Id::new("quit_dialog_shown");
        let was_shown: bool = ctx.data(|d| d.get_temp(dialog_id).unwrap_or(false));
        ctx.data_mut(|d| d.insert_temp(dialog_id, true));

        let tc = crate::ui::theme::colors::theme_colors(ctx);

        egui::Window::new("Quit Fosfora?")
            .collapsible(false)
            .resizable(false)
            .fixed_size(egui::Vec2::new(280.0, 0.0))
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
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
