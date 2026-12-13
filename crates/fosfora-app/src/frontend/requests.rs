//! What the interface asked for this frame, in the order the app acts on it.

use super::*;

pub(super) fn apply(app: &mut App, event_loop: &ActiveEventLoop) {
    // Effect and shader editor requests. A load waits for its
    // place after the recording requests.
    apply_where(
        app,
        |c| matches!(c, UiCommand::Effect(e) if !matches!(e, commands::EffectCommand::Load(_))),
    );

    // Theme and interface scale requests. With no scale asked
    // for, the saved scale follows egui's zoom (Ctrl +/−).
    let appearance = commands::take_where(&app.egui_overlay.context(), |c| {
        matches!(c, UiCommand::Appearance(_))
    });
    let scaled = appearance.iter().any(|c| {
        matches!(
            c,
            UiCommand::Appearance(commands::AppearanceCommand::Scale(_))
        )
    });
    for command in appearance {
        app.apply(command);
    }
    if !scaled {
        app.sync_interface_scale(None);
    }

    // Settings requests from the interface.
    apply_where(app, |c| matches!(c, UiCommand::Settings(_)));

    // What needs the event loop or the windows: quitting, hiding
    // the interface ("Full output", the same thing F does) and
    // the second output window (#3122).
    for command in commands::take_where(&app.egui_overlay.context(), |c| {
        matches!(c, UiCommand::Window(_))
    }) {
        if let UiCommand::Window(command) = command {
            apply_window_command(app, event_loop, command);
        }
    }

    // The display list behind that picker. Refreshed on a slow
    // cadence rather than once at startup: a projector plugged in
    // mid-session has to appear, and winit has no event that says
    // the displays changed.
    if app.displays.is_empty() || app.frame_count.is_multiple_of(120) {
        app.displays = crate::output_window::displays(event_loop);
    }

    #[cfg(feature = "webcam")]
    {
        // Where each stream stands, for the settings page. After
        // the settings requests, so the list lines up with the
        // settings the page draws next.
        let status: crate::ui::setup::StreamStatuses = app.stream_lights();
        app.egui_overlay.context().data_mut(|d| {
            d.insert_temp(egui::Id::new("rtmp_stream_status"), status);
        });
    }

    // Ableton Link requests from the interface.
    #[cfg(feature = "link")]
    apply_where(app, |c| matches!(c, UiCommand::Link(_)));

    // Output stream requests from the interface.
    apply_where(app, |c| matches!(c, UiCommand::Output(_)));

    // Recording requests from the interface.
    apply_where(app, |c| matches!(c, UiCommand::Recording(_)));

    // An effect loads onto the selected layer.
    apply_where(app, |c| matches!(c, UiCommand::Effect(_)));

    // Preset requests from the interface.
    apply_where(app, |c| matches!(c, UiCommand::Preset(_)));

    // Scene requests from the interface. The stored scenes and
    // the transport come before the binding bus's triggers, the
    // cue edits after, as they did when each had its own key.
    let scene_commands = commands::take_where(&app.egui_overlay.context(), |c| {
        matches!(c, UiCommand::Scene(_))
    });
    let (cue_edits, transport): (Vec<_>, Vec<_>) = scene_commands.into_iter().partition(|c| {
        use commands::SceneCommand as S;
        matches!(
            c,
            UiCommand::Scene(S::AddCue(_) | S::InsertCue { .. } | S::JumpToCue(_) | S::Edit(_))
        )
    });
    for command in transport {
        app.apply(command);
    }

    // Drain scene transport triggers from binding bus
    let pending = std::mem::take(&mut app.binding_bus.pending_triggers);
    for action in pending {
        use fosfora_app::bindings::types::TransportAction;
        match action {
            TransportAction::Go => {
                let event = app.timeline.go_next();
                app.process_timeline_event(event);
            }
            TransportAction::Prev => {
                let event = app.timeline.go_prev();
                app.process_timeline_event(event);
            }
            TransportAction::Stop => {
                app.timeline.stop();
            }
        }
    }

    for command in cue_edits {
        app.apply(command);
    }

    // Lattice, helix and obstacle requests from the interface,
    // then the file the obstacle dialog returned.
    apply_where(app, |c| {
        matches!(c, UiCommand::Sim(_) | UiCommand::Obstacle(_))
    });
    app.poll_obstacle_dialog();

    // Media and camera layer requests from the interface.
    apply_where(app, |c| matches!(c, UiCommand::Media(_)));

    // Media decoding for new layers: add the finished ones, and
    // tell the panels how far the rest have got.
    if app.poll_media_loads() > 0 {
        app.preset_store.mark_dirty();
    }
    let loading: Vec<crate::ui::panels::media_panel::MediaLoading> = app
        .media_loads
        .iter()
        .map(crate::ui::panels::media_panel::MediaLoading::of)
        .collect();
    app.egui_overlay.context().data_mut(|d| {
        d.insert_temp(egui::Id::new("media_loading"), std::sync::Arc::new(loading));
    });

    // The media file dialog's answer, when it has one.
    app.poll_media_dialog();

    // Particle and morph requests from the interface.
    apply_where(app, |c| {
        matches!(c, UiCommand::Particle(_) | UiCommand::Morph(_))
    });
}

pub(super) fn apply_layers(app: &mut App) {
    apply_where(app, |c| matches!(c, UiCommand::Layer(_)));
}

/// Take the commands `pick` accepts and carry each out.
fn apply_where(app: &mut App, pick: impl FnMut(&UiCommand) -> bool) {
    for command in commands::take_where(&app.egui_overlay.context(), pick) {
        app.apply(command);
    }
}
