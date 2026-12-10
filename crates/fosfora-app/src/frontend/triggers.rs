//! MIDI, OSC and web remote triggers.

use super::*;

pub(super) fn apply(app: &mut App) {
    // Handle MIDI + OSC triggers
    let mut triggers: Vec<_> = app.pending_midi_triggers.drain(..).collect();
    triggers.append(&mut app.pending_osc_triggers);
    triggers.append(&mut app.pending_web_triggers);
    for trigger in triggers {
        use crate::midi::types::TriggerAction;
        // Build visible (non-hidden) effect indices for cycling
        let visible: Vec<usize> = app
            .effect_loader
            .effects
            .iter()
            .enumerate()
            .filter(|(_, e)| !e.hidden)
            .map(|(i, _)| i)
            .collect();
        match trigger {
            TriggerAction::NextEffect if !visible.is_empty() => {
                let current = app
                    .layer_stack
                    .active()
                    .and_then(|l| l.effect_index())
                    .unwrap_or(0);
                let pos = visible.iter().position(|&i| i == current).unwrap_or(0);
                app.load_effect(visible[(pos + 1) % visible.len()]);
            }
            TriggerAction::PrevEffect if !visible.is_empty() => {
                let current = app
                    .layer_stack
                    .active()
                    .and_then(|l| l.effect_index())
                    .unwrap_or(0);
                let pos = visible.iter().position(|&i| i == current).unwrap_or(0);
                app.load_effect(visible[if pos == 0 { visible.len() - 1 } else { pos - 1 }]);
            }
            TriggerAction::TogglePostProcess => {
                app.post_process.enabled = !app.post_process.enabled;
                app.master_postprocess.enabled = app.post_process.enabled;
            }
            TriggerAction::ToggleOverlay => {
                app.egui_overlay.toggle_visible();
            }
            TriggerAction::NextPreset if !app.preset_store.presets.is_empty() => {
                let num = app.preset_store.presets.len();
                let current = app.target_preset().unwrap_or(0);
                app.switch_preset((current + 1) % num);
            }
            TriggerAction::PrevPreset if !app.preset_store.presets.is_empty() => {
                let num = app.preset_store.presets.len();
                let current = app.target_preset().unwrap_or(0);
                app.switch_preset(if current == 0 { num - 1 } else { current - 1 });
            }
            TriggerAction::NextLayer if app.layer_stack.layers.len() > 1 => {
                let num = app.layer_stack.layers.len();
                let current = app.layer_stack.active_layer;
                app.layer_stack.active_layer = (current + 1) % num;
                app.sync_active_layer();
            }
            TriggerAction::PrevLayer if app.layer_stack.layers.len() > 1 => {
                let num = app.layer_stack.layers.len();
                let current = app.layer_stack.active_layer;
                app.layer_stack.active_layer = if current == 0 { num - 1 } else { current - 1 };
                app.sync_active_layer();
            }
            TriggerAction::SceneGoNext => {
                let event = app.timeline.go_next();
                app.process_timeline_event(event);
            }
            TriggerAction::SceneGoPrev => {
                let event = app.timeline.go_prev();
                app.process_timeline_event(event);
            }
            TriggerAction::TempoHalf => {
                app.audio
                    .send_tempo_command(crate::audio::TempoCommand::ShiftOctave(-1));
            }
            TriggerAction::TempoDouble => {
                app.audio
                    .send_tempo_command(crate::audio::TempoCommand::ShiftOctave(1));
            }
            TriggerAction::TempoTap => {
                app.audio.tap_tempo();
            }
            TriggerAction::ToggleTimeline => {
                if app.timeline.active {
                    app.timeline.stop();
                } else if !app.timeline.cues.is_empty() {
                    let event = app.timeline.start(0);
                    app.process_timeline_event(event);
                }
            }
            _ => {}
        }
    }
}
