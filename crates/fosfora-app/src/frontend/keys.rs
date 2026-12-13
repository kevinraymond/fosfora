//! Keyboard shortcuts on the main window.

use super::*;

/// A key went down and the interface did not take it.
pub(super) fn pressed(app: &mut App, key: KeyCode) {
    // A tour takes every shortcut but Esc: each of them changes
    // the view a step describes (#3126).
    if key != KeyCode::Escape && crate::ui::tour::is_running(&app.egui_overlay.context()) {
        return;
    }
    match key {
        KeyCode::Escape => {
            // Cancel a half-finished click-to-bind, then close the
            // binding matrix, then bring the interface back, then
            // the shader editor, then quit.
            //
            // "Bring the interface back" is why Escape is not the
            // first step to quitting any more: the shell's Full
            // output button hides every panel, and the way back was
            // D — which nothing on screen says once the panels are
            // gone. Escape is the key people press to get out of a
            // full-screen view, and pressing it offered to quit.
            //
            // The second output window is on that ladder for the
            // same reason. Escape closes it from the window itself,
            // but the pointer is usually over the main window when
            // someone wants it gone, and there it offered to quit
            // instead.
            //
            // The workspace's chain editor modal comes before it,
            // as the binding matrix's does.
            if app.binding_matrix.open && app.binding_matrix.armed.is_some() {
                app.binding_matrix.armed = None;
            } else if app.binding_matrix.open {
                app.binding_matrix.open = false;
            } else if !app.egui_overlay.visible {
                app.egui_overlay.toggle_visible();
            } else if crate::ui::tour::current(&app.egui_overlay.context()).is_some()
            {
                // The tour sees the same Escape in its own frame
                // and ends itself; here it only must not quit.
            } else if app.trama.canvas_open {
                app.trama.canvas_open = false;
            } else if app.output_window.is_some() {
                app.close_output_window();
            } else if !app.shader_editor.open {
                app.quit_requested = true;
            }
        }
        KeyCode::KeyF => {
            let window = &app.window;
            if window.fullscreen().is_some() {
                window.set_fullscreen(None);
            } else {
                window.set_fullscreen(Some(Fullscreen::Borderless(None)));
            }
        }
        KeyCode::KeyD => {
            app.egui_overlay.toggle_visible();
        }
        KeyCode::Space
            // Scene: go to next cue (when timeline has cues)
            if !app.timeline.cues.is_empty() => {
                commands::send(
                    &app.egui_overlay.context(),
                    commands::SceneCommand::GoNext,
                );
            }
        KeyCode::KeyT
            // Toggle timeline active (when cues loaded)
            if !app.timeline.cues.is_empty() => {
                commands::send(
                    &app.egui_overlay.context(),
                    commands::SceneCommand::TogglePlay,
                );
            }
        KeyCode::KeyB
            if !app.shader_editor.open => {
                app.binding_matrix.open = !app.binding_matrix.open;
                // One modal at a time.
                if app.binding_matrix.open {
                    app.trama.canvas_open = false;
                }
            }
        // The chain editor: C for chain, the word the interface
        // uses (it was G before v2).
        KeyCode::KeyC
            if !app.shader_editor.open => {
                app.trama.canvas_open = !app.trama.canvas_open;
                if app.trama.canvas_open {
                    app.binding_matrix.open = false;
                }
            }
        KeyCode::BracketLeft => {
            // Previous layer
            let num = app.layer_stack.layers.len();
            if num > 1 {
                let current = app.layer_stack.active_layer;
                app.layer_stack.active_layer =
                    if current == 0 { num - 1 } else { current - 1 };
                app.sync_active_layer();
            }
        }
        KeyCode::BracketRight => {
            // Next layer
            let num = app.layer_stack.layers.len();
            if num > 1 {
                let current = app.layer_stack.active_layer;
                app.layer_stack.active_layer = (current + 1) % num;
                app.sync_active_layer();
            }
        }
        _ => {}
    }
}
