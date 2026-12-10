//! Saving a user effect's parameters back to its `.pfx`, debounced.

use super::*;

/// Note a change to the selected layer's parameters, and write the pending
/// save once the parameters have been still for 500 ms.
pub(super) fn run(app: &mut App, pending: &mut Option<(usize, std::time::Instant)>) {
    // Check if active layer params changed (marks preset dirty + schedules .pfx save)
    if let Some(layer) = app.layer_stack.active_mut() {
        if layer.param_store.changed {
            layer.param_store.changed = false;
            app.preset_store.mark_dirty();

            // Schedule debounced save for user effects (avoid writing on every slider frame)
            if let Some(eidx) = layer.effect_index() {
                if let Some(effect) = app.effect_loader.effects.get(eidx) {
                    if !EffectLoader::is_builtin(effect) {
                        *pending = Some((eidx, std::time::Instant::now()));
                    }
                }
            }
        }
    }

    // Flush debounced param save after 500ms of no changes
    if let Some((eidx, last_change)) = *pending {
        if last_change.elapsed() >= std::time::Duration::from_millis(500) {
            *pending = None;
            // Gather current values from the layer using this effect
            let values: Option<
                std::collections::HashMap<String, crate::params::types::ParamValue>,
            > = app.layer_stack.layers.iter().find_map(|l| {
                if l.effect_index() == Some(eidx) {
                    Some(l.param_store.values.clone())
                } else {
                    None
                }
            });
            // Capture failures locally; can't touch app.status_error
            // while effect_loader is mutably borrowed.
            let mut save_err: Option<String> = None;
            if let (Some(values), Some(effect)) = (values, app.effect_loader.effects.get_mut(eidx))
            {
                for input in &mut effect.inputs {
                    if let Some(val) = values.get(input.name()) {
                        input.set_default(val);
                    }
                }
                if let Some(ref path) = effect.source_path {
                    if let Ok(json) = serde_json::to_string_pretty(effect) {
                        if let Err(e) = std::fs::write(path, &json) {
                            save_err = Some(e.to_string());
                        }
                        // Update editor paired content if showing this .pfx
                        if app.shader_editor.open {
                            let pfx_canonical =
                                path.canonicalize().unwrap_or_else(|_| path.clone());
                            if let Some(ref paired) = app.shader_editor.paired_path {
                                let paired_canonical =
                                    paired.canonicalize().unwrap_or_else(|_| paired.clone());
                                if paired_canonical == pfx_canonical {
                                    app.shader_editor.paired_content = json.clone();
                                    // Only mirror disk content on a successful
                                    // write, so the editor keeps showing unsaved
                                    // state (and Ctrl+S retries) after a failure.
                                    if save_err.is_none() {
                                        app.shader_editor.paired_disk_content = json;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if let Some(e) = save_err {
                log::error!("Effect save failed: {e}");
                app.status_error = Some((
                    format!("Effect save failed: {e}"),
                    std::time::Instant::now(),
                ));
            }
        }
    }
}
