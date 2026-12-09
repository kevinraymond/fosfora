//! Morphing the selected layer's particles between target shapes: the
//! transition, its settings, and what each of the four slots holds.

use super::UiCommand;
use crate::app::App;
use crate::gpu::particle::SourceRequest;
use crate::gpu::particle::morph::{AutoCycle, generate_geometry};
use crate::gpu::particle::system::ParticleSystem;
use crate::gpu::particle::text_source::render_text_to_particles;
use crate::gpu::particle::types::MorphTargetDef;

/// The last of the four target slots.
const LAST_SLOT: u32 = 3;

/// A command that fills a slot names it with `slot`: the slot the user picked
/// to replace, or `None` for the first empty one.
#[derive(Debug, Clone, PartialEq)]
pub enum MorphCommand {
    /// Start a morph to a target.
    Trigger(u32),
    /// The target the blend starts from.
    SetSource(u32),
    /// Set the blend by hand, 0 at the source and 1 at the target.
    Blend(f32),
    AutoCycle(AutoCycle),
    /// Seconds a shape holds before the cycle moves on.
    HoldDuration(f32),
    /// The transition's style, by its number in the shader.
    Style(u32),
    /// Empty a slot. The slots after it move down.
    ClearSlot(u32),
    /// Fill a slot with a built-in shape, by name.
    AddGeometry {
        slot: Option<u32>,
        shape: String,
    },
    /// Fill a slot with text.
    AddText {
        slot: Option<u32>,
        text: String,
    },
    /// Fill a slot with the particles as they are now.
    Snapshot {
        slot: Option<u32>,
    },
    /// Ask for a picture file and fill a slot with it.
    LoadImage {
        slot: Option<u32>,
    },
    /// Ask for a video file. A build without video does nothing.
    LoadVideo {
        slot: Option<u32>,
    },
    /// Ask for a 3D model file.
    LoadModel {
        slot: Option<u32>,
    },
}

impl From<MorphCommand> for UiCommand {
    fn from(c: MorphCommand) -> Self {
        UiCommand::Morph(c)
    }
}

/// The slot a new target goes into: the picked one, or the one after the
/// targets the definition lists, and the last slot at most.
fn slot_for(picked: Option<u32>, def: Option<&Vec<MorphTargetDef>>) -> u32 {
    picked
        .unwrap_or_else(|| def.map_or(0, |t| t.len() as u32))
        .min(LAST_SLOT)
}

/// Record what a slot holds in the definition, which a save and a preset
/// capture read. Slots before it that the list lacks are added empty.
fn set_target_def(targets: &mut Vec<MorphTargetDef>, slot: u32, source: String) {
    let slot = slot as usize;
    while targets.len() <= slot {
        targets.push(MorphTargetDef {
            source: String::new(),
            color: None,
        });
    }
    targets[slot] = MorphTargetDef {
        source,
        color: None,
    };
}

pub(super) fn apply(app: &mut App, command: MorphCommand) {
    let (device, queue) = (app.gpu.device.clone(), app.gpu.queue.clone());
    let layer_idx = app.layer_stack.active_layer;
    let request = |slot| SourceRequest {
        layer_idx,
        as_morph_target: true,
        morph_slot: slot,
        ..Default::default()
    };
    match command {
        // The layer and the slot ride with the request, so a change of either
        // while the dialog is open cannot redirect the result (#2012).
        MorphCommand::LoadImage { slot } => {
            if has_particles(app) {
                let opened = app.particle_source_loader.open_image_dialog(request(slot));
                dialog_opened(opened);
            }
        }
        MorphCommand::LoadVideo { slot } => {
            if has_particles(app) {
                load_video(app, request(slot));
            }
        }
        MorphCommand::LoadModel { slot } => {
            if has_particles(app) {
                let opened = app.particle_source_loader.open_model_dialog(request(slot));
                dialog_opened(opened);
            }
        }
        MorphCommand::Snapshot { slot } => {
            let Some(ps) = particles(app) else { return };
            let slot = slot_for(slot, ps.def.morph_targets.as_ref());
            let data = ps.snapshot_particles(&device, &queue);
            if data.is_empty() {
                return;
            }
            if let Some(morph) = ps.morph_state.as_mut() {
                morph.load_target(slot, data);
            }
            if let Some(targets) = ps.def.morph_targets.as_mut() {
                set_target_def(targets, slot, "snapshot".to_string());
            }
            ps.upload_morph_targets(&device, &queue);
            log::info!("Loaded morph snapshot into slot {slot}");
        }
        other => {
            let Some(ps) = particles(app) else { return };
            if edit(ps, other) {
                ps.upload_morph_targets(&device, &queue);
            }
        }
    }
}

/// Carry out a command that needs only the particle system. True when the
/// targets changed and have to be uploaded.
fn edit(ps: &mut ParticleSystem, command: MorphCommand) -> bool {
    let Some(morph) = ps.morph_state.as_mut() else {
        return false;
    };
    match command {
        MorphCommand::Trigger(target) => morph.trigger_morph(target),
        MorphCommand::SetSource(source) => {
            morph.source_index = source.min(morph.target_count.saturating_sub(1));
        }
        MorphCommand::Blend(progress) => {
            // The shader interpolates while a transition runs.
            morph.progress = progress;
            morph.transitioning = progress < 1.0;
            // Start the hold over, so the cycle does not fire at once.
            morph.hold_timer = 0.0;
        }
        MorphCommand::AutoCycle(mode) => morph.auto_cycle = mode,
        MorphCommand::HoldDuration(seconds) => morph.hold_duration = seconds,
        MorphCommand::Style(style) => morph.transition_style = style,
        MorphCommand::ClearSlot(slot) => {
            let slot = slot.min(LAST_SLOT);
            morph.remove_target(slot);
            if let Some(targets) = ps.def.morph_targets.as_mut() {
                if (slot as usize) < targets.len() {
                    targets.remove(slot as usize);
                }
            }
            return true;
        }
        MorphCommand::AddGeometry { slot, shape } => {
            let slot = slot_for(slot, ps.def.morph_targets.as_ref());
            let data = generate_geometry(&shape, ps.max_particles, ps.def.initial_size);
            morph.load_target(slot, data);
            if let Some(targets) = ps.def.morph_targets.as_mut() {
                set_target_def(targets, slot, format!("geometry:{shape}"));
            }
            return true;
        }
        MorphCommand::AddText { slot, text } => {
            let slot = slot_for(slot, ps.def.morph_targets.as_ref());
            let data = render_text_to_particles(&text, ps.max_particles, ps.def.initial_size);
            if data.is_empty() {
                return false;
            }
            morph.load_target(slot, data);
            if let Some(targets) = ps.def.morph_targets.as_mut() {
                set_target_def(targets, slot, format!("text:{text}"));
            }
            log::info!("Loaded morph text target into slot {slot}: \"{text}\"");
            return true;
        }
        MorphCommand::Snapshot { .. }
        | MorphCommand::LoadImage { .. }
        | MorphCommand::LoadVideo { .. }
        | MorphCommand::LoadModel { .. } => {}
    }
    false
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

fn has_particles(app: &mut App) -> bool {
    particles(app).is_some()
}

fn dialog_opened(opened: std::io::Result<()>) {
    if let Err(e) = opened {
        log::error!("Failed to spawn particle source dialog thread: {e}");
    }
}

#[cfg(feature = "video")]
fn load_video(app: &mut App, request: SourceRequest) {
    dialog_opened(app.particle_source_loader.open_video_dialog(request));
}

#[cfg(not(feature = "video"))]
fn load_video(_: &mut App, _: SourceRequest) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(source: &str) -> MorphTargetDef {
        MorphTargetDef {
            source: source.to_string(),
            color: None,
        }
    }

    #[test]
    fn a_new_target_goes_to_the_picked_slot_or_the_first_empty_one() {
        let two = vec![target("a"), target("b")];
        assert_eq!(slot_for(Some(1), Some(&two)), 1);
        assert_eq!(slot_for(None, Some(&two)), 2);
        assert_eq!(slot_for(None, None), 0);
        // Four slots: a full list and a slot past the end both land on the last.
        let four = vec![target("a"), target("b"), target("c"), target("d")];
        assert_eq!(slot_for(None, Some(&four)), 3);
        assert_eq!(slot_for(Some(9), Some(&two)), 3);
    }

    #[test]
    fn a_slot_past_the_list_adds_the_empty_ones_before_it() {
        let mut targets = vec![target("a")];
        set_target_def(&mut targets, 3, "geometry:ring".to_string());
        assert_eq!(
            targets,
            vec![target("a"), target(""), target(""), target("geometry:ring")]
        );
    }

    #[test]
    fn a_slot_in_the_list_is_replaced() {
        let mut targets = vec![target("a"), target("b")];
        set_target_def(&mut targets, 0, "snapshot".to_string());
        assert_eq!(targets, vec![target("snapshot"), target("b")]);
    }
}
