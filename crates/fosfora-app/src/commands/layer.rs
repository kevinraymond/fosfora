//! The layer stack: add, remove, reorder and select layers, a layer's blend
//! and switches, and Master's post-processing resets.

use super::UiCommand;
use crate::app::App;
use crate::gpu::layer::BlendMode;
use crate::trama::CanvasTarget;

#[derive(Debug, Clone, PartialEq)]
pub enum LayerCommand {
    /// Add an empty effect layer.
    Add,
    Remove(usize),
    ClearAll,
    /// A layer's own name. `None` goes back to its effect's name.
    Rename {
        layer: usize,
        name: Option<String>,
    },
    Select(usize),
    Move {
        from: usize,
        to: usize,
    },
    SetEnabled {
        layer: usize,
        enabled: bool,
    },
    SetLocked {
        layer: usize,
        locked: bool,
    },
    SetPinned {
        layer: usize,
        pinned: bool,
    },
    /// The selected layer's blend mode.
    SetBlend(BlendMode),
    /// The selected layer's opacity.
    SetOpacity(f32),
    /// The selected layer's warp strength, for the displacement blends.
    SetDisplace(f32),
    /// Open the chain canvas on Master's chain.
    OpenTramaOnMaster,
    /// Select a layer and open the chain canvas on its chain.
    OpenTramaOnLayer(usize),
    /// Make this layer's effect's post-processing Master's.
    AdoptPostprocess(usize),
    /// Master's post-processing as it was before the last reset.
    RestorePreviousPostprocess,
    /// Master's post-processing at the built-in settings.
    ResetPostprocess,
}

impl From<LayerCommand> for UiCommand {
    fn from(c: LayerCommand) -> Self {
        UiCommand::Layer(c)
    }
}

pub(super) fn apply(app: &mut App, command: LayerCommand) {
    // A locked layer ignores edits to what it shows. Its lock, pin and name
    // can still change.
    let mut changed = true;
    match command {
        LayerCommand::Add => {
            app.add_layer();
        }
        LayerCommand::Remove(layer) => {
            // App::remove_layer, not the stack's: it carries the bindings
            // with the renumbering (#2026).
            app.remove_layer(layer);
            #[cfg(feature = "webcam")]
            app.cleanup_webcam_if_unused();
        }
        LayerCommand::ClearAll => {
            app.clear_all_layers();
            #[cfg(feature = "webcam")]
            app.cleanup_webcam_if_unused();
        }
        LayerCommand::Rename { layer, name } => {
            changed = edit_layer(app, layer, false, |l| l.custom_name = name);
        }
        LayerCommand::Select(layer) => {
            select(app, layer);
            changed = false;
        }
        LayerCommand::Move { from, to } => {
            app.move_layer(from, to);
        }
        LayerCommand::SetEnabled { layer, enabled } => {
            changed = edit_layer(app, layer, true, |l| l.enabled = enabled);
        }
        LayerCommand::SetLocked { layer, locked } => {
            changed = edit_layer(app, layer, false, |l| l.locked = locked);
        }
        LayerCommand::SetPinned { layer, pinned } => {
            changed = edit_layer(app, layer, false, |l| l.pinned = pinned);
        }
        LayerCommand::SetBlend(mode) => {
            let layer = app.layer_stack.active_layer;
            changed = edit_layer(app, layer, true, |l| l.blend_mode = mode);
        }
        LayerCommand::SetOpacity(opacity) => {
            let layer = app.layer_stack.active_layer;
            changed = edit_layer(app, layer, true, |l| l.opacity = opacity);
        }
        LayerCommand::SetDisplace(amount) => {
            let layer = app.layer_stack.active_layer;
            changed = edit_layer(app, layer, true, |l| l.displace_amount = amount);
        }
        LayerCommand::OpenTramaOnMaster => {
            app.trama.canvas_target = CanvasTarget::Master;
            app.trama.canvas_open = true;
            changed = false;
        }
        LayerCommand::OpenTramaOnLayer(layer) => {
            if select(app, layer) {
                app.trama.canvas_target = CanvasTarget::SelectedLayer;
                app.trama.canvas_open = true;
            }
            changed = false;
        }
        LayerCommand::AdoptPostprocess(layer) => {
            app.adopt_layer_postprocess(layer);
        }
        LayerCommand::RestorePreviousPostprocess => {
            app.restore_previous_postprocess();
        }
        LayerCommand::ResetPostprocess => {
            app.replace_master_postprocess(Default::default());
        }
    }
    if changed {
        app.preset_store.mark_dirty();
    }
}

/// Select a layer. `false` when there is no such layer.
fn select(app: &mut App, layer: usize) -> bool {
    if layer >= app.layer_stack.layers.len() {
        return false;
    }
    app.layer_stack.active_layer = layer;
    app.sync_active_layer();
    true
}

/// Edit a layer. `false` when there is no such layer, or when it is locked
/// and `respects_lock` is set.
fn edit_layer(
    app: &mut App,
    layer: usize,
    respects_lock: bool,
    edit: impl FnOnce(&mut crate::gpu::layer::Layer),
) -> bool {
    match app.layer_stack.layers.get_mut(layer) {
        Some(l) if !(respects_lock && l.locked) => {
            edit(l);
            true
        }
        _ => false,
    }
}
