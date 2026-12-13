//! The lattice and helix simulations of the selected layer's effect.

use super::UiCommand;
use crate::app::App;
use crate::gpu::GpuContext;
use crate::gpu::helix::HelixParams;
use crate::gpu::lattice::LatticeParams;
use crate::gpu::particle::system::ParticleSystem;

#[derive(Debug, Clone, PartialEq)]
pub enum SimCommand {
    /// Rebuild the lattice with these settings, and seed the grid again
    /// when asked.
    Lattice { params: LatticeParams, reseed: bool },
    /// Rebuild the helix with these settings.
    Helix(HelixParams),
}

impl From<SimCommand> for UiCommand {
    fn from(c: SimCommand) -> Self {
        UiCommand::Sim(c)
    }
}

pub(super) fn apply(app: &mut App, command: SimCommand) {
    app.preset_store.mark_dirty();
    let hdr = GpuContext::hdr_format();
    let device = &app.gpu.device;
    let Some(ps) = system(&mut app.layer_stack) else {
        return;
    };
    match command {
        SimCommand::Lattice { params, reseed } => {
            ps.lattice_params = params;
            ps.init_lattice(device, hdr);
            if reseed {
                ps.request_lattice_seed();
            }
        }
        SimCommand::Helix(params) => {
            ps.helix_params = params;
            ps.init_helix(device, hdr);
        }
    }
}

/// The particle system of the selected layer's effect. It takes the stack,
/// not the app, so the caller can still reach the GPU.
pub(super) fn system(stack: &mut crate::gpu::layer::LayerStack) -> Option<&mut ParticleSystem> {
    stack
        .active_mut()?
        .as_effect_mut()?
        .pass_executor
        .particle_system
        .as_mut()
}
