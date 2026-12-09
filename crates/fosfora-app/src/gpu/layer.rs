use serde::{Deserialize, Serialize};

use crate::bindings::catalog::MAX_LAYERS;
use crate::effect::format::PostProcessDef;
use crate::gpu::ShaderUniforms;
use crate::gpu::audio_textures::AudioTextures;
use crate::gpu::pass_executor::PassExecutor;
use crate::gpu::placeholder::PlaceholderTexture;
use crate::gpu::render_target::RenderTarget;
use crate::gpu::uniforms::UniformBuffer;
use crate::media::MediaLayer;
use crate::params::ParamStore;

/// Default warp strength for the displacement blend modes (#1478).
/// Normalized 0..1, like opacity — the shader scales it to a bounded UV offset.
pub const DEFAULT_DISPLACE_AMOUNT: f32 = 0.35;

/// Blend mode for compositing layers.
///
/// Two families. The *color* blends are arithmetic on the foreground and
/// background colors at the same pixel. The *displacement* blends (#1478) read
/// the foreground as a warp field rather than as an image: its luminance
/// offsets the UV used to sample everything beneath, and a displacing layer
/// draws none of its own color.
///
/// The numbering ([`as_u32`](Self::as_u32)) is the wire format for OSC, the
/// web remote and the shader, so it only ever grows: the ten original color
/// blends are 0–9, the displacement family 10–12, and the color blends added
/// later 13 and up. Menus list modes by family instead, in [`MENU`](Self::MENU).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum BlendMode {
    #[default]
    Normal,
    Add,
    Screen,
    ColorDodge,
    Multiply,
    Overlay,
    HardLight,
    Difference,
    Exclusion,
    Subtract,
    Displace,
    Refract,
    Lens,
    Lighten,
    Darken,
    /// Until this mode existed, `"SoftLight"` in a preset was read as Overlay.
    SoftLight,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

impl BlendMode {
    /// Every mode, in wire order: `ALL[i].as_u32() == i`.
    pub const ALL: &[BlendMode] = &[
        BlendMode::Normal,
        BlendMode::Add,
        BlendMode::Screen,
        BlendMode::ColorDodge,
        BlendMode::Multiply,
        BlendMode::Overlay,
        BlendMode::HardLight,
        BlendMode::Difference,
        BlendMode::Exclusion,
        BlendMode::Subtract,
        BlendMode::Displace,
        BlendMode::Refract,
        BlendMode::Lens,
        BlendMode::Lighten,
        BlendMode::Darken,
        BlendMode::SoftLight,
        BlendMode::Hue,
        BlendMode::Saturation,
        BlendMode::Color,
        BlendMode::Luminosity,
    ];

    /// The color-blend family, in menu order: lighten, darken, contrast,
    /// inversion, then the hue/saturation/color/luminosity group.
    pub const COLOR: &[BlendMode] = &[
        BlendMode::Normal,
        BlendMode::Add,
        BlendMode::Screen,
        BlendMode::Lighten,
        BlendMode::ColorDodge,
        BlendMode::Multiply,
        BlendMode::Darken,
        BlendMode::Subtract,
        BlendMode::Overlay,
        BlendMode::SoftLight,
        BlendMode::HardLight,
        BlendMode::Difference,
        BlendMode::Exclusion,
        BlendMode::Hue,
        BlendMode::Saturation,
        BlendMode::Color,
        BlendMode::Luminosity,
    ];

    /// The displacement family (#1478): fg luminance warps what is beneath.
    pub const DISPLACEMENT: &[BlendMode] =
        &[BlendMode::Displace, BlendMode::Refract, BlendMode::Lens];

    /// The order a blend menu lists the modes in: [`COLOR`](Self::COLOR), then
    /// [`DISPLACEMENT`](Self::DISPLACEMENT) set apart after it. The web remote
    /// keeps the same order (a test reads it out of `control.html`).
    pub const MENU: &[BlendMode] = &[
        BlendMode::Normal,
        BlendMode::Add,
        BlendMode::Screen,
        BlendMode::Lighten,
        BlendMode::ColorDodge,
        BlendMode::Multiply,
        BlendMode::Darken,
        BlendMode::Subtract,
        BlendMode::Overlay,
        BlendMode::SoftLight,
        BlendMode::HardLight,
        BlendMode::Difference,
        BlendMode::Exclusion,
        BlendMode::Hue,
        BlendMode::Saturation,
        BlendMode::Color,
        BlendMode::Luminosity,
        BlendMode::Displace,
        BlendMode::Refract,
        BlendMode::Lens,
    ];

    /// What a binding-bus value sweeps through: the ten original color blends,
    /// in their original order. Frozen — see [`from_normalized`](Self::from_normalized).
    pub const BUS_SWEEP: &[BlendMode] = &[
        BlendMode::Normal,
        BlendMode::Add,
        BlendMode::Screen,
        BlendMode::ColorDodge,
        BlendMode::Multiply,
        BlendMode::Overlay,
        BlendMode::HardLight,
        BlendMode::Difference,
        BlendMode::Exclusion,
        BlendMode::Subtract,
    ];

    pub fn as_u32(&self) -> u32 {
        match self {
            BlendMode::Normal => 0,
            BlendMode::Add => 1,
            BlendMode::Screen => 2,
            BlendMode::ColorDodge => 3,
            BlendMode::Multiply => 4,
            BlendMode::Overlay => 5,
            BlendMode::HardLight => 6,
            BlendMode::Difference => 7,
            BlendMode::Exclusion => 8,
            BlendMode::Subtract => 9,
            BlendMode::Displace => 10,
            BlendMode::Refract => 11,
            BlendMode::Lens => 12,
            BlendMode::Lighten => 13,
            BlendMode::Darken => 14,
            BlendMode::SoftLight => 15,
            BlendMode::Hue => 16,
            BlendMode::Saturation => 17,
            BlendMode::Color => 18,
            BlendMode::Luminosity => 19,
        }
    }

    pub fn from_u32(value: u32) -> Self {
        Self::ALL
            .get(value as usize)
            .copied()
            .unwrap_or(BlendMode::Normal)
    }

    /// Does this mode read the foreground as a warp field instead of an image?
    pub fn is_displacement(&self) -> bool {
        matches!(
            self,
            BlendMode::Displace | BlendMode::Refract | BlendMode::Lens
        )
    }

    /// Map a normalized 0..1 control value (e.g. a binding-bus output) onto
    /// [`BUS_SWEEP`](Self::BUS_SWEEP): 0.0 → Normal, 1.0 → Subtract, evenly
    /// spaced in between (#1792). Out-of-range input clamps; NaN falls back to
    /// Normal.
    ///
    /// The sweep is frozen at the ten modes it had when bus-driven blend
    /// shipped. Adding a mode to it would move every step, so every saved
    /// preset that drives blend from the bus would silently land on a
    /// different mode. That is why the displacement family is outside it
    /// (#1478) — those modes ignore fg color entirely, so passing through them
    /// mid-set reads as a dropout — and why the color blends added since are
    /// too. Reach those from the UI, OSC or a preset.
    pub fn from_normalized(v: f32) -> Self {
        let max_index = (Self::BUS_SWEEP.len() - 1) as f32;
        let i = (v.clamp(0.0, 1.0) * max_index).round() as usize;
        Self::BUS_SWEEP.get(i).copied().unwrap_or(BlendMode::Normal)
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            BlendMode::Normal => "Normal",
            BlendMode::Add => "Add",
            BlendMode::Screen => "Screen",
            BlendMode::ColorDodge => "Color Dodge",
            BlendMode::Multiply => "Multiply",
            BlendMode::Overlay => "Overlay",
            BlendMode::HardLight => "Hard Light",
            BlendMode::Difference => "Difference",
            BlendMode::Exclusion => "Exclusion",
            BlendMode::Subtract => "Subtract",
            BlendMode::Displace => "Displace",
            BlendMode::Refract => "Refract",
            BlendMode::Lens => "Lens",
            BlendMode::Lighten => "Lighten",
            BlendMode::Darken => "Darken",
            BlendMode::SoftLight => "Soft Light",
            BlendMode::Hue => "Hue",
            BlendMode::Saturation => "Saturation",
            BlendMode::Color => "Color",
            BlendMode::Luminosity => "Luminosity",
        }
    }

    pub fn description(&self) -> &'static str {
        match self {
            BlendMode::Normal => "Replaces background with foreground",
            BlendMode::Add => "Brightens — adds colors together (glow, fire)",
            BlendMode::Screen => "Lightens — like projecting two slides together",
            BlendMode::ColorDodge => "Intense brighten — burns through to white",
            BlendMode::Multiply => "Darkens — like stacking two transparencies",
            BlendMode::Overlay => "Contrast boost — darks darker, lights lighter",
            BlendMode::HardLight => "Strong contrast — like Overlay from the other side",
            BlendMode::Difference => "Inverts where bright — psychedelic color shifts",
            BlendMode::Exclusion => "Softer Difference — grays out similar colors",
            BlendMode::Subtract => "Darkens — removes foreground color from background",
            BlendMode::Displace => "Edges shove what's beneath — shockwaves, heat haze",
            BlendMode::Refract => "Bright areas bend like thick glass, splitting color",
            BlendMode::Lens => "Bright areas magnify what's beneath — a breathing zoom",
            BlendMode::Lighten => "Keeps whichever is brighter, channel by channel",
            BlendMode::Darken => "Keeps whichever is darker, channel by channel",
            BlendMode::SoftLight => "Gentle contrast — a softer Overlay, like diffuse light",
            BlendMode::Hue => "Recolors what's beneath with this layer's hue",
            BlendMode::Saturation => "Gives what's beneath this layer's saturation",
            BlendMode::Color => "Tints what's beneath, keeping its brightness",
            BlendMode::Luminosity => "This layer's brightness, the colors beneath",
        }
    }
}

/// Effect-specific layer data: shader pipeline, uniforms, hot-reload state.
pub struct EffectLayer {
    pub pass_executor: PassExecutor,
    pub uniform_buffer: UniformBuffer,
    pub uniforms: ShaderUniforms,
    pub effect_index: Option<usize>,
    pub shader_sources: Vec<String>,
    pub shader_error: Option<String>,
    /// Set when a load failed and left `effect_index` pointing at an effect this
    /// layer's GPU state is not actually running (#1855). While it is set, shader
    /// hot-reload must do a full atomic rebuild rather than swapping a pipeline
    /// into the previous effect's executor — the bind-group layouts do not match,
    /// so every attempt fails and the failure repeats on every file change.
    pub pending_rebuild: bool,
    /// Running integrals of the effect's `"rates"` params (#2984). Reset on
    /// every effect load; advanced once a frame in `frame_prep`.
    pub rates: crate::effect::rates::RateState,
}

/// Content type for a layer.
pub enum LayerContent {
    Effect(Box<EffectLayer>),
    Media(Box<MediaLayer>),
}

/// A trama chain attached to one layer: the graph the user authored, plus the
/// slot that names it to the executor.
///
/// The chain lives *on* the layer rather than in a `Vec` beside the layer
/// stack, so it travels with its layer through add, remove, reorder and preset
/// load with nothing to keep in sync — six sites push/remove/clear
/// `layer_stack.layers` directly, bypassing the wrappers that remap binding
/// targets, and a parallel array would silently desync at every one of them.
///
/// `id` is an *allocated* slot, not the layer's stack position. Executor state
/// that survives a replan — feedback ping-pong pairs, preview thumbnails, the
/// uniform arena region — is keyed by it, so tying it to position would hand
/// layer 5's echo buffer to whatever layer got dragged into slot 5.
pub struct LayerChain {
    pub id: crate::trama::node::ChainId,
    pub graph: crate::trama::graph::NodeGraph,
}

impl LayerChain {
    fn new(id: crate::trama::node::ChainId) -> Self {
        Self {
            id,
            graph: crate::trama::graph::NodeGraph::new_with_output(),
        }
    }
}

/// What the layer panel says about a layer's chain: how much is in it, and
/// whether it is doing anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChainBadge {
    /// Nodes the user placed (the Output node a chain is born with excluded).
    pub nodes: usize,
    /// Does the chain reach its Output? If not, the layer renders as if the
    /// chain were not there.
    pub active: bool,
}

impl ChainBadge {
    /// `None` for a chain holding only its Output node. Opening the canvas on
    /// a layer is what creates its chain, so every layer you have so much as
    /// looked at has one — a badge on all of them would say nothing.
    pub fn of(graph: &crate::trama::graph::NodeGraph) -> Option<Self> {
        let nodes = graph.placed_nodes();
        (nodes > 0).then(|| Self {
            nodes,
            active: graph.contributes(),
        })
    }

    /// The same badge on the MASTER chain, which runs on the whole composited
    /// frame — so "inactive" means the frame, not a layer, is left alone.
    pub fn master_tooltip(self) -> String {
        let nodes = match self.nodes {
            1 => "1 node".to_string(),
            n => format!("{n} nodes"),
        };
        if self.active {
            format!(
                "Master trama chain: {nodes}, active — it is post-processing the \
                 whole output. Click to edit"
            )
        } else {
            format!(
                "Master trama chain: {nodes}, INACTIVE — nothing reaches Output, so \
                 the output is unchanged. Click to edit"
            )
        }
    }

    pub fn tooltip(self) -> String {
        let nodes = match self.nodes {
            1 => "1 node".to_string(),
            n => format!("{n} nodes"),
        };
        if self.active {
            format!("trama chain: {nodes}, active — click to edit")
        } else {
            format!(
                "trama chain: {nodes}, INACTIVE — nothing reaches Output, so this \
                 layer renders as usual. Click to edit"
            )
        }
    }
}

/// This frame's binding output for a layer's own fields, laid over the saved
/// values the way `ParamStore`'s overlay is laid over its params (#4055). The
/// compositor reads the effective value; the stack panel, presets and morphs
/// read the field itself, so a bound opacity saves and shows as the user set
/// it. Emptied by [`Layer::clear_modulation`] before the binding bus applies.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LayerModulation {
    pub opacity: Option<f32>,
    pub blend_mode: Option<BlendMode>,
    pub displace_amount: Option<f32>,
    pub enabled: Option<bool>,
}

impl LayerModulation {
    pub fn opacity_over(&self, base: f32) -> f32 {
        self.opacity.unwrap_or(base)
    }
    pub fn blend_mode_over(&self, base: BlendMode) -> BlendMode {
        self.blend_mode.unwrap_or(base)
    }
    pub fn displace_amount_over(&self, base: f32) -> f32 {
        self.displace_amount.unwrap_or(base)
    }
    pub fn enabled_over(&self, base: bool) -> bool {
        self.enabled.unwrap_or(base)
    }
}

/// A single compositing layer. Owns its own rendering pipeline and parameters.
pub struct Layer {
    pub name: String,
    pub custom_name: Option<String>,
    pub param_store: ParamStore,
    pub content: LayerContent,
    /// The saved blend, opacity, displacement and switch: what the user set
    /// and the preset keeps. A binding writes `modulation` instead.
    pub blend_mode: BlendMode,
    pub opacity: f32,
    /// Warp strength for the displacement blend modes (#1478). Ignored by the
    /// color blends, so it survives a round-trip through them unchanged.
    pub displace_amount: f32,
    pub enabled: bool,
    pub locked: bool,
    pub pinned: bool,
    pub postprocess: PostProcessDef,
    /// This layer's trama chain, if it has one. `None` until the user opens
    /// the canvas on this layer; a chain that exists but reaches nothing is
    /// inactive and the layer's own picture passes through
    /// (`NodeGraph::contributes`).
    pub chain: Option<Box<LayerChain>>,
    /// This frame's binding output for the fields above (#4055).
    pub modulation: LayerModulation,
}

impl Layer {
    /// Create a new Effect layer.
    pub fn new_effect(name: String, effect: EffectLayer, param_store: ParamStore) -> Self {
        Self {
            name,
            custom_name: None,
            param_store,
            content: LayerContent::Effect(Box::new(effect)),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
            displace_amount: DEFAULT_DISPLACE_AMOUNT,
            enabled: true,
            locked: false,
            pinned: false,
            postprocess: PostProcessDef::default(),
            chain: None,
            modulation: LayerModulation::default(),
        }
    }

    /// Opacity as composited this frame: a binding's when one drives it, else
    /// the layer's own.
    pub fn effective_opacity(&self) -> f32 {
        self.modulation.opacity_over(self.opacity)
    }

    pub fn effective_blend_mode(&self) -> BlendMode {
        self.modulation.blend_mode_over(self.blend_mode)
    }

    pub fn effective_displace_amount(&self) -> f32 {
        self.modulation.displace_amount_over(self.displace_amount)
    }

    /// Whether the layer renders this frame: a binding's say when one drives
    /// the switch, else the switch itself.
    pub fn is_shown(&self) -> bool {
        self.modulation.enabled_over(self.enabled)
    }

    /// Drop this frame's binding output on the layer, its params and its
    /// particle system. The binding bus calls it before it applies.
    pub fn clear_modulation(&mut self) {
        self.modulation = LayerModulation::default();
        self.param_store.clear_modulation();
        if let Some(ps) = self
            .as_effect_mut()
            .and_then(|e| e.pass_executor.particle_system.as_mut())
        {
            ps.modulation = Default::default();
        }
    }

    /// Create a new Media layer.
    pub fn new_media(name: String, media: MediaLayer) -> Self {
        Self {
            name,
            custom_name: None,
            param_store: ParamStore::new(),
            content: LayerContent::Media(Box::new(media)),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
            displace_amount: DEFAULT_DISPLACE_AMOUNT,
            enabled: true,
            locked: false,
            pinned: false,
            postprocess: PostProcessDef::default(),
            chain: None,
            modulation: LayerModulation::default(),
        }
    }

    /// Get the effect content, if this is an Effect layer.
    pub fn as_effect(&self) -> Option<&EffectLayer> {
        match &self.content {
            LayerContent::Effect(e) => Some(e),
            _ => None,
        }
    }

    /// Get mutable effect content, if this is an Effect layer.
    pub fn as_effect_mut(&mut self) -> Option<&mut EffectLayer> {
        match &mut self.content {
            LayerContent::Effect(e) => Some(e),
            _ => None,
        }
    }

    /// Does this layer's effect sample `@backdrop` (#2061)? Media layers never do.
    pub fn wants_backdrop(&self) -> bool {
        self.as_effect()
            .is_some_and(|e| e.pass_executor.wants_backdrop())
    }

    /// Get the media content, if this is a Media layer.
    pub fn as_media(&self) -> Option<&MediaLayer> {
        match &self.content {
            LayerContent::Media(m) => Some(m),
            _ => None,
        }
    }

    /// Get mutable media content, if this is a Media layer.
    pub fn as_media_mut(&mut self) -> Option<&mut MediaLayer> {
        match &mut self.content {
            LayerContent::Media(m) => Some(m),
            _ => None,
        }
    }

    /// Check if this is a media layer.
    pub fn is_media(&self) -> bool {
        matches!(&self.content, LayerContent::Media(_))
    }

    /// Get effect_index (None for non-effect layers).
    pub fn effect_index(&self) -> Option<usize> {
        self.as_effect().and_then(|e| e.effect_index)
    }

    /// Get shader error string, if any.
    pub fn shader_error(&self) -> Option<&str> {
        self.as_effect().and_then(|e| e.shader_error.as_deref())
    }

    /// Check if this layer has an active particle system.
    pub fn has_particles(&self) -> bool {
        self.as_effect()
            .map_or(false, |e| e.pass_executor.particle_system.is_some())
    }

    /// Execute this layer's render passes. Returns the final HDR target.
    ///
    /// Under a profiler the layer's own scope (its name) encloses its per-pass
    /// scopes, so the log reads `… Sumi | pressure | velocity | dye`: the
    /// layer total, then the passes it is made of.
    pub fn execute(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        queue: &wgpu::Queue,
        profiler: super::profiler::ProfilerHandle<'_>,
    ) -> &RenderTarget {
        let mut scope = profiler.scope(&self.name, encoder);
        let (profiler, encoder) = scope.split();
        match &self.content {
            LayerContent::Effect(e) => e.pass_executor.execute_profiled(
                encoder,
                &e.uniform_buffer,
                queue,
                &e.uniforms,
                profiler,
            ),
            LayerContent::Media(m) => m.execute(encoder),
        }
    }

    /// The two targets this layer's output alternates between, as
    /// `(written this frame, the other one)` — see
    /// [`PassExecutor::final_targets`]. A media layer blits into one fixed
    /// target, so both are the same.
    pub fn final_targets(&self) -> (&RenderTarget, &RenderTarget) {
        match &self.content {
            LayerContent::Effect(e) => e.pass_executor.final_targets(),
            LayerContent::Media(m) => (&m.output_target, &m.output_target),
        }
    }

    /// This layer's picture, as a trama chain's `ChainInput`.
    ///
    /// `parity` is the executor's parity for the frame the pairing is observed
    /// on. `per_parity[parity]` is therefore the target the layer is writing
    /// right now, and the other slot gets its partner; both counters advance
    /// once per frame in lockstep, so the pairing holds for the life of the
    /// plan.
    ///
    /// The generation comes from the targets themselves, so an effect swap, a
    /// shader rebuild, a resize or media loaded onto this layer all replan the
    /// chain without anyone having to remember to say so.
    pub fn chain_input_source(
        &self,
        parity: usize,
    ) -> crate::trama::exec::executor::ChainInputSource<'_> {
        let (current, other) = self.final_targets();
        crate::trama::exec::executor::ChainInputSource::paired(current, other, parity)
    }

    /// Flip ping-pong targets for next frame.
    pub fn flip(&mut self) {
        match &mut self.content {
            LayerContent::Effect(e) => e.pass_executor.flip(),
            LayerContent::Media(_) => {} // no ping-pong for media
        }
    }

    /// Resize all render targets.
    pub fn resize(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        width: u32,
        height: u32,
        placeholder: &PlaceholderTexture,
        audio: &AudioTextures,
    ) {
        match &mut self.content {
            LayerContent::Effect(e) => {
                e.pass_executor.resize(
                    device,
                    queue,
                    width,
                    height,
                    &e.uniform_buffer,
                    placeholder,
                    audio,
                );
            }
            LayerContent::Media(_) => {
                // Media resize handled separately (needs queue for uniform upload)
            }
        }
    }

    /// Resize media layer (needs queue for uniform upload).
    pub fn resize_media(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        width: u32,
        height: u32,
    ) {
        if let LayerContent::Media(ref mut m) = self.content {
            m.resize(device, queue, width, height);
        }
    }
}

/// Lightweight snapshot of layer state for UI rendering (avoids borrow conflicts).
#[derive(Debug, Clone)]
pub struct LayerInfo {
    pub name: String,
    pub custom_name: Option<String>,
    pub effect_index: Option<usize>,
    pub effect_name: Option<String>,
    pub blend_mode: BlendMode,
    pub opacity: f32,
    pub displace_amount: f32,
    pub enabled: bool,
    /// A binding's opacity this frame, for the slider's live marker (#4055).
    pub live_opacity: Option<f32>,
    /// A binding's say on the switch this frame.
    pub live_enabled: Option<bool>,
    pub locked: bool,
    pub pinned: bool,
    #[allow(dead_code)]
    pub has_particles: bool,
    #[allow(dead_code)]
    pub shader_error: Option<String>,
    pub is_media: bool,
    pub media_file_name: Option<String>,
    #[allow(dead_code)]
    pub media_is_animated: bool,
    #[allow(dead_code)]
    pub media_is_video: bool,
    pub media_is_live: bool,
    /// The layer's trama chain, when it has one worth mentioning.
    pub chain: Option<ChainBadge>,
    /// An enabled layer whose effect reads the layers beneath it (`@backdrop`)
    /// with no enabled layer beneath it: it has nothing to see, and renders
    /// accordingly, which is otherwise indistinguishable from broken.
    pub needs_layer_below: bool,
}

/// Manages an ordered stack of layers.
pub struct LayerStack {
    pub layers: Vec<Layer>,
    pub active_layer: usize,
}

impl LayerStack {
    pub fn new() -> Self {
        Self {
            layers: Vec::new(),
            active_layer: 0,
        }
    }

    /// Drop every layer's binding output for this frame; the bus then lays
    /// down only the bindings that fire now (#4053, #4055).
    pub fn clear_modulation(&mut self) {
        for layer in &mut self.layers {
            layer.clear_modulation();
        }
    }

    /// Remove a layer by index. Adjusts active_layer if needed.
    pub fn remove_layer(&mut self, index: usize) {
        if self.layers.len() <= 1 || index >= self.layers.len() {
            return; // never remove the last layer
        }
        self.layers.remove(index);
        self.active_layer =
            adjusted_active_after_remove(self.active_layer, index, self.layers.len());
    }

    /// Move a layer from `from` to `to` position.
    pub fn move_layer(&mut self, from: usize, to: usize) {
        if from >= self.layers.len() || to >= self.layers.len() || from == to {
            return;
        }
        let layer = self.layers.remove(from);
        self.layers.insert(to, layer);
        self.active_layer = adjusted_active_after_move(self.active_layer, from, to);
    }

    pub fn active(&self) -> Option<&Layer> {
        self.layers.get(self.active_layer)
    }

    pub fn active_mut(&mut self) -> Option<&mut Layer> {
        self.layers.get_mut(self.active_layer)
    }

    /// Collect lightweight snapshots for UI.
    pub fn layer_infos(&self, effects: &[crate::effect::format::PfxEffect]) -> Vec<LayerInfo> {
        self.layers
            .iter()
            .enumerate()
            .map(|(i, l)| {
                let (is_media, media_file_name, media_is_animated, media_is_video, media_is_live) =
                    match &l.content {
                        LayerContent::Media(m) => (
                            true,
                            Some(m.file_name.clone()),
                            m.is_animated(),
                            m.is_video(),
                            m.is_live(),
                        ),
                        _ => (false, None, false, false, false),
                    };
                LayerInfo {
                    name: l.name.clone(),
                    custom_name: l.custom_name.clone(),
                    effect_index: l.effect_index(),
                    effect_name: l
                        .effect_index()
                        .and_then(|i| effects.get(i))
                        .map(|e| e.name.clone()),
                    blend_mode: l.blend_mode,
                    opacity: l.opacity,
                    displace_amount: l.displace_amount,
                    enabled: l.enabled,
                    live_opacity: l.modulation.opacity,
                    live_enabled: l.modulation.enabled,
                    locked: l.locked,
                    pinned: l.pinned,
                    has_particles: l.has_particles(),
                    shader_error: l.shader_error().map(|s| s.to_string()),
                    is_media,
                    media_file_name,
                    media_is_animated,
                    media_is_video,
                    media_is_live,
                    chain: l.chain.as_deref().and_then(|c| ChainBadge::of(&c.graph)),
                    // Later in the list = beneath (the list's top renders on top).
                    needs_layer_below: l.enabled
                        && l.wants_backdrop()
                        && !self.layers[i + 1..].iter().any(|b| b.enabled),
                }
            })
            .collect()
    }

    /// The lowest chain slot no layer is holding.
    ///
    /// Derived from the stack every time rather than kept as allocator state,
    /// so it cannot drift out of sync with reality — the same reason chains
    /// live on their layers. `None` when every slot is taken, which cannot
    /// happen below the 8-layer cap.
    pub fn alloc_chain_slot(&self) -> Option<u8> {
        lowest_free_chain_slot(|n| {
            let slot = crate::trama::node::ChainId::Layer(n);
            self.layers
                .iter()
                .any(|l| l.chain.as_ref().is_some_and(|c| c.id == slot))
        })
    }

    /// Give layer `index` a chain if it has none, and return its slot.
    ///
    /// Called when the canvas opens on a layer. A fresh chain holds only its
    /// Output node, so it reaches nothing, contributes nothing, and the
    /// layer's own picture keeps passing through untouched.
    pub fn ensure_chain(&mut self, index: usize) -> Option<crate::trama::node::ChainId> {
        if let Some(existing) = self.layers.get(index).and_then(|l| l.chain.as_ref()) {
            return Some(existing.id);
        }
        let slot = crate::trama::node::ChainId::Layer(self.alloc_chain_slot()?);
        self.layers.get_mut(index)?.chain = Some(Box::new(LayerChain::new(slot)));
        Some(slot)
    }

    /// Number of enabled layers.
    #[allow(dead_code)]
    pub fn enabled_count(&self) -> usize {
        self.layers.iter().filter(|l| l.enabled).count()
    }
}

/// Lowest chain slot for which `taken` is false — factored pure so the
/// allocation rule tests without a GPU, the way `select_free` and
/// `adjusted_active_after_*` already do.
pub(crate) fn lowest_free_chain_slot(taken: impl Fn(u8) -> bool) -> Option<u8> {
    (0..MAX_LAYERS as u8).find(|&n| !taken(n))
}

/// Compute adjusted active layer index after removing a layer.
pub(crate) fn adjusted_active_after_remove(
    active: usize,
    _removed: usize,
    new_len: usize,
) -> usize {
    if active >= new_len {
        new_len.saturating_sub(1)
    } else {
        active
    }
}

/// Compute adjusted active layer index after moving a layer from `from` to `to`.
pub fn adjusted_active_after_move(active: usize, from: usize, to: usize) -> usize {
    if active == from {
        to
    } else if from < to && active > from && active <= to {
        active - 1
    } else if from > to && active >= to && active < from {
        active + 1
    } else {
        active
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- base vs modulated layer fields (#4055) ----

    #[test]
    fn layer_modulation_plays_over_the_saved_fields_only_where_set() {
        let m = LayerModulation::default();
        assert_eq!(m.opacity_over(0.4), 0.4);
        assert_eq!(m.blend_mode_over(BlendMode::Add), BlendMode::Add);
        assert_eq!(m.displace_amount_over(0.3), 0.3);
        assert!(m.enabled_over(true));
        assert!(!m.enabled_over(false));

        let m = LayerModulation {
            opacity: Some(0.9),
            enabled: Some(false),
            ..LayerModulation::default()
        };
        // A bound opacity composites at the binding's value; the saved one is
        // what the slider and the preset keep.
        assert_eq!(m.opacity_over(0.4), 0.9);
        assert!(!m.enabled_over(true));
        // Unbound fields fall through untouched.
        assert_eq!(m.blend_mode_over(BlendMode::Add), BlendMode::Add);
        assert_eq!(m.displace_amount_over(0.3), 0.3);
    }

    #[test]
    fn the_master_badge_speaks_about_the_output_not_a_layer() {
        let active = ChainBadge {
            nodes: 3,
            active: true,
        };
        let idle = ChainBadge {
            nodes: 1,
            active: false,
        };
        // Words carry the state, never hue: the inactive case says so in caps,
        // and neither mentions a layer — the master chain belongs to none.
        assert!(active.master_tooltip().contains("3 nodes, active"));
        assert!(active.master_tooltip().contains("whole output"));
        assert!(idle.master_tooltip().contains("1 node, INACTIVE"));
        assert!(!idle.master_tooltip().contains("layer"));
        assert!(!active.master_tooltip().contains("layer"));
    }

    #[test]
    fn a_chain_badge_reports_what_was_placed_and_whether_it_runs() {
        use crate::trama::graph::NodeGraph;
        use crate::trama::node::NodeKind;

        // Opening the canvas on a layer creates its chain, so a chain holding
        // only its Output is the normal state of any layer you have looked
        // at. It gets no badge, or every row would wear one.
        let mut g = NodeGraph::new_with_output();
        assert_eq!(ChainBadge::of(&g), None);

        // Placed but not wired: there, and visibly not doing anything.
        let input = g.add_node(NodeKind::ChainInput, 0, &[]);
        let badge = ChainBadge::of(&g).expect("a placed node earns a badge");
        assert_eq!((badge.nodes, badge.active), (1, false));
        assert!(badge.tooltip().contains("INACTIVE"), "says so in words");

        g.connect(input, g.output_node(), 0).unwrap();
        let badge = ChainBadge::of(&g).unwrap();
        assert_eq!((badge.nodes, badge.active), (1, true));
        assert!(!badge.tooltip().contains("INACTIVE"));
    }

    #[test]
    fn chain_slots_fill_the_lowest_gap_and_are_reused() {
        // The allocator is derived from the stack every call rather than kept
        // as state, so the only rule to pin down is which slot it picks.
        assert_eq!(lowest_free_chain_slot(|_| false), Some(0), "empty stack");
        assert_eq!(lowest_free_chain_slot(|n| n < 3), Some(3), "first free");

        // A freed slot in the middle is reused before a fresh one is taken —
        // slots are a bounded resource (MAX_LAYERS of them) and the arena
        // reserves a uniform region per slot, so leaking them is not free.
        assert_eq!(
            lowest_free_chain_slot(|n| n != 2 && n < 6),
            Some(2),
            "a hole is filled before extending"
        );

        // Every slot taken: refuse rather than alias onto another layer's
        // feedback buffers. Unreachable below the 8-layer cap, but it must not
        // wrap around to 0.
        assert_eq!(lowest_free_chain_slot(|_| true), None);
    }

    #[test]
    fn chain_slots_stay_inside_the_arena() {
        // ChainId::Master indexes at MAX_LAYERS, so a layer slot that reached
        // it would collide with the master chain's arena region and its
        // feedback pairs.
        let last = lowest_free_chain_slot(|n| n < MAX_LAYERS as u8 - 1).unwrap();
        assert_eq!(usize::from(last), MAX_LAYERS - 1);
        assert!(
            u32::from(last) < crate::trama::node::ChainId::Master.index(),
            "layer slots must stay below the master chain's slot"
        );
    }

    #[test]
    fn blend_mode_all_count() {
        assert_eq!(BlendMode::ALL.len(), 20);
    }

    #[test]
    fn blend_mode_menu_is_the_families_in_order() {
        let joined: Vec<BlendMode> = BlendMode::COLOR
            .iter()
            .chain(BlendMode::DISPLACEMENT)
            .copied()
            .collect();
        assert_eq!(joined, BlendMode::MENU);
        assert_eq!(BlendMode::COLOR.len(), 17);
        assert_eq!(BlendMode::DISPLACEMENT.len(), 3);
    }

    #[test]
    fn blend_mode_menu_lists_every_mode_once() {
        let mut menu: Vec<u32> = BlendMode::MENU.iter().map(BlendMode::as_u32).collect();
        menu.sort_unstable();
        let all: Vec<u32> = BlendMode::ALL.iter().map(BlendMode::as_u32).collect();
        assert_eq!(menu, all);
    }

    /// `as_u32` is the wire format for OSC, the web remote and the shader, so
    /// a released number never changes meaning.
    #[test]
    fn blend_mode_wire_numbers_are_stable() {
        let released = [
            "Normal",
            "Add",
            "Screen",
            "ColorDodge",
            "Multiply",
            "Overlay",
            "HardLight",
            "Difference",
            "Exclusion",
            "Subtract",
            "Displace",
            "Refract",
            "Lens",
        ];
        for (i, name) in released.iter().enumerate() {
            let mode: BlendMode = serde_json::from_str(&format!("\"{name}\"")).unwrap();
            assert_eq!(mode.as_u32(), i as u32, "{name}");
        }
    }

    /// The web remote's menu must send the same numbers and show the same
    /// order as the desktop one.
    #[test]
    fn web_remote_blend_menu_matches() {
        let html = include_str!("../../../../assets/web/control.html");
        let line = html
            .lines()
            .find(|l| l.contains("const blendMenu"))
            .expect("control.html declares blendMenu");
        let mut entries = Vec::new();
        let mut rest = line;
        while let Some(open) = rest.find('[') {
            rest = &rest[open + 1..];
            let Some((num, tail)) = rest.split_once(",'") else {
                continue;
            };
            let Ok(value) = num.trim().parse::<u32>() else {
                continue;
            };
            let (name, tail) = tail.split_once('\'').unwrap();
            entries.push((value, name.to_string()));
            rest = tail;
        }
        let want: Vec<(u32, String)> = BlendMode::MENU
            .iter()
            .map(|m| (m.as_u32(), m.display_name().to_string()))
            .collect();
        assert_eq!(entries, want);
    }

    #[test]
    fn blend_mode_is_displacement_matches_the_family_list() {
        for mode in BlendMode::COLOR {
            assert!(!mode.is_displacement(), "{mode:?} is a color blend");
        }
        for mode in BlendMode::DISPLACEMENT {
            assert!(mode.is_displacement(), "{mode:?} is a warp");
        }
    }

    #[test]
    fn blend_mode_as_u32() {
        for (i, mode) in BlendMode::ALL.iter().enumerate() {
            assert_eq!(mode.as_u32(), i as u32);
        }
    }

    #[test]
    fn blend_mode_display_names_non_empty() {
        for mode in BlendMode::ALL {
            assert!(!mode.display_name().is_empty());
        }
    }

    #[test]
    fn blend_mode_default_is_normal() {
        assert_eq!(BlendMode::default(), BlendMode::Normal);
    }

    #[test]
    fn blend_mode_serde_roundtrip() {
        for mode in BlendMode::ALL {
            let json = serde_json::to_string(mode).unwrap();
            let m2: BlendMode = serde_json::from_str(&json).unwrap();
            assert_eq!(*mode, m2);
        }
    }

    // --- adjusted_active_after_remove tests ---

    #[test]
    fn remove_before_active_keeps_active() {
        // 4 layers [0,1,2,3], active=2, remove index 0 -> new_len=3, active=2 (still valid)
        assert_eq!(adjusted_active_after_remove(2, 0, 3), 2);
    }

    #[test]
    fn remove_active_layer_at_end_clamps() {
        // 3 layers [0,1,2], active=2, remove index 2 -> new_len=2, active was 2 >= 2 -> 1
        assert_eq!(adjusted_active_after_remove(2, 2, 2), 1);
    }

    #[test]
    fn remove_after_active_unchanged() {
        // 4 layers, active=1, remove index 3 -> new_len=3, active=1 (still valid)
        assert_eq!(adjusted_active_after_remove(1, 3, 3), 1);
    }

    #[test]
    fn remove_only_remaining_saturates_to_zero() {
        // Edge case: new_len=0 (shouldn't happen in practice, but saturating_sub handles it)
        assert_eq!(adjusted_active_after_remove(0, 0, 0), 0);
    }

    // --- adjusted_active_after_move tests ---

    #[test]
    fn move_active_layer_follows() {
        // active=1, move from=1 to=3 -> active becomes 3
        assert_eq!(adjusted_active_after_move(1, 1, 3), 3);
    }

    #[test]
    fn move_forward_shifts_middle_down() {
        // active=2, move from=1 to=3 -> active was between from+1..=to -> 2-1=1
        assert_eq!(adjusted_active_after_move(2, 1, 3), 1);
    }

    #[test]
    fn move_backward_shifts_middle_up() {
        // active=1, move from=3 to=0 -> active in [to..from) = [0..3) -> 1+1=2
        assert_eq!(adjusted_active_after_move(1, 3, 0), 2);
    }

    #[test]
    fn move_unrelated_unchanged() {
        // active=0, move from=2 to=3 -> active not affected
        assert_eq!(adjusted_active_after_move(0, 2, 3), 0);
    }

    #[test]
    fn move_same_position_unchanged() {
        // from==to edge (would be caught by caller, but function handles it)
        assert_eq!(adjusted_active_after_move(2, 1, 1), 2);
    }

    // ---- Additional tests ----

    #[test]
    fn blend_mode_exact_display_names() {
        assert_eq!(BlendMode::Normal.display_name(), "Normal");
        assert_eq!(BlendMode::Add.display_name(), "Add");
        assert_eq!(BlendMode::Screen.display_name(), "Screen");
        assert_eq!(BlendMode::ColorDodge.display_name(), "Color Dodge");
        assert_eq!(BlendMode::Multiply.display_name(), "Multiply");
        assert_eq!(BlendMode::Overlay.display_name(), "Overlay");
        assert_eq!(BlendMode::HardLight.display_name(), "Hard Light");
        assert_eq!(BlendMode::Difference.display_name(), "Difference");
        assert_eq!(BlendMode::Exclusion.display_name(), "Exclusion");
        assert_eq!(BlendMode::Subtract.display_name(), "Subtract");
        assert_eq!(BlendMode::Displace.display_name(), "Displace");
        assert_eq!(BlendMode::Refract.display_name(), "Refract");
        assert_eq!(BlendMode::Lens.display_name(), "Lens");
        assert_eq!(BlendMode::Lighten.display_name(), "Lighten");
        assert_eq!(BlendMode::Darken.display_name(), "Darken");
        assert_eq!(BlendMode::SoftLight.display_name(), "Soft Light");
        assert_eq!(BlendMode::Hue.display_name(), "Hue");
        assert_eq!(BlendMode::Saturation.display_name(), "Saturation");
        assert_eq!(BlendMode::Color.display_name(), "Color");
        assert_eq!(BlendMode::Luminosity.display_name(), "Luminosity");
    }

    #[test]
    fn blend_mode_from_u32_roundtrip() {
        for mode in BlendMode::ALL {
            assert_eq!(BlendMode::from_u32(mode.as_u32()), *mode);
        }
        // Out of range falls back to Normal
        assert_eq!(BlendMode::from_u32(99), BlendMode::Normal);
    }

    #[test]
    fn blend_mode_soft_light_is_its_own_mode() {
        // It used to be a read alias for Overlay.
        let m: BlendMode = serde_json::from_str("\"SoftLight\"").unwrap();
        assert_eq!(m, BlendMode::SoftLight);
    }

    #[test]
    fn adjusted_active_after_remove_active_equals_removed() {
        // active=1, removed=1, new_len=2 -> active=1 (still valid)
        assert_eq!(adjusted_active_after_remove(1, 1, 2), 1);
    }

    #[test]
    fn adjusted_active_after_remove_active_equals_removed_at_end() {
        // active=2, removed=2, new_len=2 -> active=2 >= 2 -> clamp to 1
        assert_eq!(adjusted_active_after_remove(2, 2, 2), 1);
    }

    #[test]
    fn adjusted_active_after_move_boundary_from_zero() {
        // active=0, move from=0 to=3 -> active follows = 3
        assert_eq!(adjusted_active_after_move(0, 0, 3), 3);
    }

    #[test]
    fn adjusted_active_after_move_boundary_to_zero() {
        // active=0, move from=2 to=0 -> active in [to..from) = [0..2) -> 0+1=1
        assert_eq!(adjusted_active_after_move(0, 2, 0), 1);
    }

    // --- BlendMode::from_normalized (#1792) ---

    #[test]
    fn blend_mode_from_normalized_endpoints() {
        assert_eq!(BlendMode::from_normalized(0.0), BlendMode::Normal);
        assert_eq!(BlendMode::from_normalized(1.0), BlendMode::Subtract);
    }

    #[test]
    fn blend_mode_from_normalized_reaches_every_sweep_step() {
        for (i, mode) in BlendMode::BUS_SWEEP.iter().enumerate() {
            let v = i as f32 / (BlendMode::BUS_SWEEP.len() - 1) as f32;
            assert_eq!(BlendMode::from_normalized(v), *mode, "step {i} (v={v})");
        }
    }

    /// The displacement family (#1478) is deliberately outside the bus sweep.
    /// Two things break if this stops holding: every shipped preset with a
    /// bus-bound blend silently lands on a different mode, and a sweep passes
    /// through modes that draw no color at all, which reads as a dropout.
    #[test]
    fn blend_mode_from_normalized_never_returns_a_displacement_mode() {
        for step in 0..=1000 {
            let v = step as f32 / 1000.0;
            let mode = BlendMode::from_normalized(v);
            assert!(
                !mode.is_displacement(),
                "from_normalized({v}) returned {mode:?}"
            );
        }
    }

    /// Saved presets that drive blend from the bus depend on every step of
    /// the sweep landing where it did when they were made: the ten original
    /// color blends, in wire order. New modes must not join it.
    #[test]
    fn blend_mode_bus_sweep_is_frozen() {
        assert_eq!(BlendMode::BUS_SWEEP.len(), 10);
        for (i, mode) in BlendMode::BUS_SWEEP.iter().enumerate() {
            assert_eq!(mode.as_u32(), i as u32, "{mode:?}");
        }
    }

    #[test]
    fn blend_mode_from_normalized_clamps_out_of_range() {
        assert_eq!(BlendMode::from_normalized(-0.5), BlendMode::Normal);
        assert_eq!(BlendMode::from_normalized(2.0), BlendMode::Subtract);
    }

    #[test]
    fn blend_mode_from_normalized_interior_rounding() {
        // 0.5 * 9 = 4.5 rounds half-away-from-zero to 5 = Overlay.
        assert_eq!(BlendMode::from_normalized(0.5), BlendMode::Overlay);
        // Boundary between step 0 and 1 sits at 0.5/9 ≈ 0.0556.
        assert_eq!(BlendMode::from_normalized(0.049), BlendMode::Normal);
        assert_eq!(BlendMode::from_normalized(0.056), BlendMode::Add);
    }
}
