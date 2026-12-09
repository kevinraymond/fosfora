//! The per-hop analysis chain, lifted out of the audio thread so it can be driven by
//! something other than a live capture ring (#2027).
//!
//! [`HopAnalyzer`] owns every stateful detector and runs them in the one order that is
//! correct — the pre-normalization snapshot, the silence gate, and the fresh-CQT key read
//! all depend on it. `audio_thread` keeps the ring, the recording mirror, the shared-config
//! mutexes and the channel; everything between "here is a hop" and "here is a frame" lives
//! here.
//!
//! Nothing in this module touches wall-clock time or a shared lock: the caller supplies the
//! hop, its sample-clock timestamp and this frame's config snapshot. That is what lets an
//! offline file driver run the identical chain faster than realtime and get the same numbers
//! a live session would produce.

use super::analyzer::FftAnalyzer;
use super::beat::{BeatDetector, TempoCommand, TempoConfig};
use super::beat_sidecar::BeatSidecar;
use super::downbeat::DownbeatTracker;
use super::downbeat_sidecar::DownbeatSidecar;
use super::hop_sidecar::{HopEvidence, HopSidecar};
use super::hpss::HpssAnalyzer;
use super::key::KeyDetector;
use super::key_sidecar::KeySidecar;
use super::loudness::LoudnessMeter;
use super::normalizer::FeatureNormalizer;
use super::pitch::PitchAnalyzer;
use super::smoother::FeatureSmoother;
use super::stereo::StereoAnalyzer;
use super::structure::{StructureConfig, StructureTracker};
use super::structure_sidecar::StructureSidecar;
use super::timbre::DeltaMfccAnalyzer;
use super::{ANALYSIS_HOP, AudioFeatures, AudioFrame};
use crate::settings::BandScale;

/// Corner of the DC blocker in front of the analysis chain (#55). A DC offset from a cheap
/// interface or a loopback path otherwise leaks into sub_bass and the lowest onset bands
/// through the Hann window's main lobe, and flattens the zero-crossing rate. Any corner
/// removes a steady offset completely; 5 Hz settles one in ~30 ms and costs the lowest band
/// (20 Hz) only ~0.3 dB at its bottom edge. A 10 Hz corner shifted the phase of kick
/// fundamentals enough to move beat-grid lock by a beat on the bench fixture; 5 Hz scores
/// identically to no filter there.
const DC_CUTOFF_HZ: f32 = 5.0;

/// One-pole DC blocker: `y[n] = x[n] − x[n−1] + R·y[n−1]`.
#[derive(Clone, Copy)]
struct DcBlocker {
    r: f32,
    x1: f32,
    y1: f32,
}

impl DcBlocker {
    fn new(sample_rate: f32) -> Self {
        Self {
            r: (-std::f32::consts::TAU * DC_CUTOFF_HZ / sample_rate).exp(),
            x1: 0.0,
            y1: 0.0,
        }
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let y = x - self.x1 + self.r * self.y1;
        self.x1 = x;
        self.y1 = y;
        y
    }
}

/// One hop's worth of output: the frame to publish, plus the three 1-frame triggers pulled
/// from the *pre-smoothing* features so the caller can counter-latch them (#1976). Reading
/// them off the smoothed frame instead would couple the counters to smoothing policy.
pub struct HopOutput {
    pub frame: AudioFrame,
    pub beat_fired: bool,
    pub downbeat_fired: bool,
    pub drop_fired: bool,
    /// The feature set as snapshotted for the structure tracker: after every producer that
    /// runs before `normalize()`, and therefore *un*-normalized and *un*-smoothed. Offline
    /// analysis (#2027) re-normalizes over the whole song from this instead of inheriting the
    /// causal ~4 s percentile window, which is what makes the running-max saturation (#1973)
    /// and the drumless-material range inflation (#1854) go away.
    ///
    /// CAVEAT — it is snapshotted *before* the beat, downbeat and structure blocks fill their
    /// fields, so these 15 carry the previous hop's value, not this one's:
    /// `onset`, `beat`, `beat_phase`, `bpm`, `beat_strength` (15..=19),
    /// `downbeat`, `bar_phase`, `beat_in_bar` (52..=54),
    /// `section_novelty`, `buildup`, `drop` (58..=60),
    /// `bar_index`, `beat_index`, `tempo_confidence`, `beat_locked` (81..=84).
    /// Read those from `frame.features`, which is complete.
    ///
    /// Only `--analyze` consumes this; the live audio thread ignores it (it costs one 340-byte
    /// `Copy` per hop either way).
    #[cfg_attr(not(feature = "analyze"), allow(dead_code))]
    pub pre_norm: AudioFeatures,
    /// #4163: this hop's beat activation (`beat_model.rs`); read by the hop sidecar's
    /// round-trip test, ignored by the live thread.
    #[cfg_attr(not(test), allow(dead_code))]
    pub beat_activation: f32,
}

/// The part of the chain that goes on across a device switch or a reconnect at the same
/// analysis rate (GH #68): the tempo and its beat and bar grid, the key, and the
/// normalizer's ranges. Taking them back up costs nothing on a new source, since each
/// already follows a song change on a stream.
///
/// The structure tracker is left out on purpose. A new source must not inherit a build-up
/// or an armed drop from the old one (#4495), nor a section ring that would read the
/// switch as a boundary. The loudness meter, the FFT windows and the stereo, HPSS, pitch
/// and delta-MFCC analyzers also start new: they refill within their own short windows,
/// and the build-up reads the loudness meter.
pub struct CarriedDetectors {
    beat_detector: BeatDetector,
    /// The bar grid counts on the beat detector's grid index, so the two go together.
    downbeat_tracker: DownbeatTracker,
    prefired_downbeat: Option<bool>,
    key_detector: KeyDetector,
    normalizer: FeatureNormalizer,
    /// The output smoothing, so the published values go on from where they were. With a
    /// new one the tempo readout glides up from 0 over a second while the detector still
    /// holds the tempo. [`HopAnalyzer::resume`] clears the structure outputs in it.
    smoother: FeatureSmoother,
}

/// The smoothed outputs the structure tracker owns. They restart with it on a switch.
const STRUCTURE_OUTPUTS: [&str; 2] = ["section_novelty", "buildup"];

/// Every stateful detector in the analysis chain, plus the fixed per-hop delta the
/// time-constant smoothers run on.
pub struct HopAnalyzer {
    /// DC blockers for the mono feed and for L and R, applied before anything reads the
    /// hop (#55), plus the scratch they filter into.
    dc_mono: DcBlocker,
    dc_left: DcBlocker,
    dc_right: DcBlocker,
    mono: Vec<f32>,
    stereo: Vec<f32>,
    analyzer: FftAnalyzer,
    normalizer: FeatureNormalizer,
    beat_detector: BeatDetector,
    key_detector: KeyDetector,
    loudness_meter: LoudnessMeter,
    downbeat_tracker: DownbeatTracker,
    structure_tracker: StructureTracker,
    smoother: FeatureSmoother,
    stereo_analyzer: StereoAnalyzer,
    hpss_analyzer: HpssAnalyzer,
    pitch_analyzer: PitchAnalyzer,
    dmfcc_analyzer: DeltaMfccAnalyzer,
    /// Dev-only sweep instrumentation, active iff `FOSFORA_KEY_SIDECAR` is set (#2079).
    key_sidecar: Option<KeySidecar>,
    /// Dev-only sweep instrumentation, active iff `FOSFORA_STRUCTURE_SIDECAR` is set (#2080).
    structure_sidecar: Option<StructureSidecar>,
    /// Dev-only beat-path instrumentation, active iff `FOSFORA_BEAT_SIDECAR` is set (#4153).
    beat_sidecar: Option<BeatSidecar>,
    /// Dev-only per-hop evidence dump for the beat model, active iff `FOSFORA_HOP_SIDECAR`
    /// is set (#4163).
    hop_sidecar: Option<HopSidecar>,
    /// Dev-only downbeat-tracker dump, active iff `FOSFORA_DOWNBEAT_SIDECAR` is set (#4499).
    downbeat_sidecar: Option<DownbeatSidecar>,
    /// `ANALYSIS_HOP / sample_rate` — the attack/release EMAs and the onset decay are
    /// expressed as time constants, so they need the hop duration, not the hop length.
    dt: f32,
    /// #80: `Some(predicted)` while a beat emitted ahead of its instant (a positive sync
    /// offset) awaits its settle: the downbeat went out with the beat, so the settle must
    /// not fire it again. `None` when no prediction was made; the settle then decides.
    prefired_downbeat: Option<bool>,
}

impl HopAnalyzer {
    pub fn new(sample_rate: f32, band_scale: BandScale, tempo_cfg: TempoConfig) -> Self {
        let hop_rate = super::hop_rate(sample_rate);
        let downbeat_sidecar = DownbeatSidecar::from_env();
        let mut downbeat_tracker = DownbeatTracker::new();
        if downbeat_sidecar.is_some() {
            downbeat_tracker.enable_debug();
        }
        Self {
            dc_mono: DcBlocker::new(sample_rate),
            dc_left: DcBlocker::new(sample_rate),
            dc_right: DcBlocker::new(sample_rate),
            mono: Vec::with_capacity(ANALYSIS_HOP),
            stereo: Vec::with_capacity(ANALYSIS_HOP * 2),
            analyzer: FftAnalyzer::new(sample_rate, band_scale),
            normalizer: FeatureNormalizer::new(hop_rate),
            beat_detector: BeatDetector::new(sample_rate, tempo_cfg),
            key_detector: KeyDetector::new(sample_rate),
            loudness_meter: LoudnessMeter::new(sample_rate),
            downbeat_tracker,
            structure_tracker: StructureTracker::new(),
            smoother: FeatureSmoother::new(),
            stereo_analyzer: StereoAnalyzer::with_sample_rate(sample_rate),
            hpss_analyzer: HpssAnalyzer::new(sample_rate),
            pitch_analyzer: PitchAnalyzer::new(sample_rate),
            dmfcc_analyzer: DeltaMfccAnalyzer::new(hop_rate),
            key_sidecar: KeySidecar::from_env(),
            structure_sidecar: StructureSidecar::from_env(),
            beat_sidecar: BeatSidecar::from_env(),
            hop_sidecar: HopSidecar::from_env(sample_rate),
            downbeat_sidecar,
            dt: ANALYSIS_HOP as f32 / sample_rate,
            prefired_downbeat: None,
        }
    }

    /// GH #68: a chain for the next device that goes on from `carried`. Everything not in
    /// [`CarriedDetectors`] is new, as [`Self::new`] builds it.
    pub fn resume(
        sample_rate: f32,
        band_scale: BandScale,
        tempo_cfg: TempoConfig,
        carried: CarriedDetectors,
    ) -> Self {
        let mut fresh = Self::new(sample_rate, band_scale, tempo_cfg);
        let CarriedDetectors {
            beat_detector,
            mut downbeat_tracker,
            prefired_downbeat,
            key_detector,
            normalizer,
            mut smoother,
        } = carried;
        if fresh.downbeat_sidecar.is_some() {
            downbeat_tracker.enable_debug();
        }
        smoother.restart(&STRUCTURE_OUTPUTS);
        fresh.smoother = smoother;
        fresh.beat_detector = beat_detector;
        fresh.downbeat_tracker = downbeat_tracker;
        fresh.prefired_downbeat = prefired_downbeat;
        fresh.key_detector = key_detector;
        fresh.normalizer = normalizer;
        fresh
    }

    /// GH #68: what the next device's chain keeps. The rest is dropped here.
    pub fn into_carried(self) -> CarriedDetectors {
        CarriedDetectors {
            beat_detector: self.beat_detector,
            downbeat_tracker: self.downbeat_tracker,
            prefired_downbeat: self.prefired_downbeat,
            key_detector: self.key_detector,
            normalizer: self.normalizer,
            smoother: self.smoother,
        }
    }

    /// The drop machine's state, for tests that check it starts cold.
    #[cfg(test)]
    pub(crate) fn drop_trace(&self) -> super::structure::DropTrace {
        self.structure_tracker.drop_trace()
    }

    /// #80: fire beats, downbeats and the beat/bar phase this much early, seconds — the
    /// positive half of the user's A/V sync offset. Applies from the next hop.
    pub fn set_sync_lead(&mut self, secs: f64) {
        self.beat_detector.set_sync_lead(secs);
    }

    /// The tempo estimator's adapted prior centre. In auto mode the audio thread publishes
    /// this back into the shared [`super::TempoControl`] so the UI slider reads what the
    /// estimator settled on.
    pub fn prior_center_bpm(&self) -> f32 {
        self.beat_detector.prior_center_bpm()
    }

    /// Analyze exactly [`ANALYSIS_HOP`] mono samples (`hop`) with their interleaved L/R
    /// counterpart (`hop_stereo`, twice as long).
    ///
    /// `timestamp` is the sample-clock time of this hop, not wall-clock. `struct_cfg` and
    /// `tempo_cfg` are this frame's snapshots of the live-tunable config, and `tempo_cmds`
    /// is the mailbox drained for this hop — the caller owns the locks so this stays
    /// callable off-thread.
    pub fn process_hop(
        &mut self,
        hop: &[f32],
        hop_stereo: &[f32],
        timestamp: f64,
        struct_cfg: StructureConfig,
        tempo_cfg: TempoConfig,
        tempo_cmds: Vec<TempoCommand>,
    ) -> HopOutput {
        let dt = self.dt;

        // Strip DC before any stage sees the hop (#55).
        self.mono.clear();
        self.mono
            .extend(hop.iter().map(|&x| self.dc_mono.process(x)));
        self.stereo.clear();
        for f in hop_stereo.chunks_exact(2) {
            self.stereo.push(self.dc_left.process(f[0]));
            self.stereo.push(self.dc_right.process(f[1]));
        }
        let (hop, hop_stereo) = (&self.mono[..], &self.stereo[..]);

        // Multi-resolution FFT + feature extraction. The analyzer shifts this hop into
        // its 4096-sample window, so consecutive hops overlap 87.5%.
        let mut raw = self.analyzer.analyze(hop);

        // A10 (#1461): perceptual loudness on the fresh hop (each frame once), summed over
        // L and R per BS.1770 (#56). Fields are Passthrough, so — like the beat block — they
        // survive normalize/smooth unrescaled.
        let loud = self.loudness_meter.process(hop_stereo);
        raw.loudness_m = loud.m;
        raw.loudness_s = loud.s;
        raw.loudness_trend = loud.trend;
        // A6 (#1457): the onset detector gates on this perceptual silence flag.
        let loud_silent = self.loudness_meter.is_silent();

        // A13 (#1464): stereo field over the rolling window. Gated inside the analyzer on its own
        // total stereo energy rather than `loud_silent`, so the two gates stay independent. The
        // fields are Passthrough, so they survive normalize()/smooth() unrescaled, like the
        // loudness/key blocks below.
        let stereo_field = self.stereo_analyzer.process(hop_stereo);
        raw.pan = stereo_field.pan;
        raw.stereo_width = stereo_field.stereo_width;
        raw.stereo_corr = stereo_field.stereo_corr;
        // A13b (#1801): per-band pan, from the same analyzer and the same gate. Also
        // Passthrough — the producer already holds an empty band at 0.5.
        let [bp_sub, bp_bass, bp_lo, bp_mid, bp_up, bp_pres, bp_bril] = stereo_field.band_pan;
        raw.band_pan_sub_bass = bp_sub;
        raw.band_pan_bass = bp_bass;
        raw.band_pan_low_mid = bp_lo;
        raw.band_pan_mid = bp_mid;
        raw.band_pan_upper_mid = bp_up;
        raw.band_pan_presence = bp_pres;
        raw.band_pan_brilliance = bp_bril;

        // A14 (#1465): harmonic/percussive split from the medium (1024-pt) magnitude. The two
        // energies arrive dB-mapped 0..1 (volume-invariant spans — see hpss.rs) and are set
        // before normalize() so the adaptive normalizer ranges and silence-gates them like
        // the bands (Adaptive); `harmonic_ratio` is a level-invariant 0..1 balance
        // (Passthrough), neutral-gated inside the analyzer on `loud_silent`.
        let hpss = self
            .hpss_analyzer
            .process(self.analyzer.mid_magnitude(), loud_silent);
        raw.percussive_energy = hpss.percussive_energy;
        raw.harmonic_energy = hpss.harmonic_energy;
        raw.harmonic_ratio = hpss.harmonic_ratio;

        // A15 (#1466): monophonic f0 via YIN on the analyzer's raw time-domain window. Producer-
        // normalized to a 0..1 log-frequency (Passthrough); confidence = YIN periodicity
        // (1 − aperiodicity). Held through unvoiced gaps with confidence 0, so a pitch-keyed
        // visual doesn't snap to the lowest note on rests. Set before normalize() like the block
        // above (a Passthrough field survives normalize/smooth unrescaled).
        let pitch = self
            .pitch_analyzer
            .process(self.analyzer.time_domain(), loud_silent);
        raw.pitch = pitch.pitch;
        raw.pitch_confidence = pitch.pitch_confidence;

        // A16 (#1467): spectral contrast — per-octave peak-vs-valley tonality on the large
        // (4096-pt) magnitude, producer-mapped 0-60 dB -> 0..1 (Passthrough, silence-gated
        // inside the analyzer, so it survives normalize/smooth unrescaled).
        let contrast = self.analyzer.spectral_contrast(loud_silent);
        raw.contrast_0 = contrast[0];
        raw.contrast_1 = contrast[1];
        raw.contrast_2 = contrast[2];
        raw.contrast_3 = contrast[3];
        raw.contrast_4 = contrast[4];
        raw.contrast_5 = contrast[5];
        raw.contrast_mean = contrast[6];
        // A16 (#1467): delta-MFCC timbre dynamics from this hop's (pre-normalization) MFCCs.
        // `timbre_flux` (L2 of the delta over coeffs 1..12) is a raw level set before normalize()
        // so the adaptive normalizer ranges it like `flux` (Adaptive); the full slope vector
        // rides the frame for the bindings-only `audio.dmfcc.N` sources.
        let timbre = self.dmfcc_analyzer.process(&raw.mfcc, loud_silent);
        raw.timbre_flux = timbre.timbre_flux;

        // A3 (#1454): fill `kick` now that the silence flag is known — a single
        // detector-owned P95 normalizer, gated so noise-floor log-flux can't fire. Set
        // before the pre-norm snapshot, and it survives normalize() unchanged (kick is
        // Passthrough).
        raw.kick = self.analyzer.kick_envelope(loud_silent);

        // A11 (#1462), reworked #2079: key detection on the analyzer's pure-fold
        // *unnormalized* energy chroma, so loud frames outvote quiet ones in the
        // detector's rolling mean; the visual `raw.chroma` stays harmonic-templated
        // and L-∞ normalized for the feature bus. Key fields are Passthrough, so
        // they survive normalize/smooth.
        let key_result = self.key_detector.process(self.analyzer.key_chroma(), dt);
        raw.key_class = key_result.key_class;
        raw.key_is_minor = key_result.is_minor;
        raw.key_confidence = key_result.confidence;

        // Dev-only (#2079): dump the key path's raw inputs for offline sweeps.
        if let Some(sidecar) = &mut self.key_sidecar {
            sidecar.record(
                timestamp,
                self.analyzer.key_e61(),
                self.analyzer.key_bass(),
                raw.harmonic_ratio,
                loud_silent,
            );
        }

        // A12 (#1463): capture pre-normalization chroma + per-band flux for the downbeat
        // tracker. The adaptive normalizer rescales chroma per-bin, which would distort
        // the inter-beat chord-change magnitude, so snapshot both before normalize().
        let pre_norm_chroma = raw.chroma;
        let band_flux = self.analyzer.band_flux_3();
        // A18 (#1469): snapshot the whole feature set before normalize() for the structure
        // tracker — it keys on the true loudness / sub-bass / centroid dynamics the adaptive
        // normalizer would flatten. (`AudioFeatures` is Copy; loudness + spectral shape are
        // already filled at this point; onset/bpm come from `beat_result` below.)
        let pre_norm = raw;

        // A2 (#1453): per-feature normalization (gated percentile / fixed-range /
        // z-score / passthrough), silence-gated on the A10 perceptual flag.
        raw = self.normalizer.normalize(&raw, loud_silent);

        // A7 (#1458): apply this hop's tempo config snapshot and mailbox. The caller holds
        // the lock and drains; the ordering relative to normalize() is preserved.
        self.beat_detector.set_tempo_config(tempo_cfg);
        for cmd in tempo_cmds {
            self.beat_detector.apply_tempo_command(cmd);
        }

        // Beat detection (on raw magnitude spectra)
        self.beat_detector.set_kick(raw.kick);
        // #4163: the beat activation's raw evidence for this hop.
        self.beat_detector.set_hop_evidence(
            self.analyzer.kick_frame(),
            self.analyzer.kick_probability(),
            &pre_norm,
        );
        let beat_result = self.beat_detector.process(
            self.analyzer.bass_magnitude(),
            self.analyzer.mid_magnitude(),
            self.analyzer.high_magnitude(),
            timestamp,
            loud_silent,
        );
        // Dev-only (#4153): dump the beat path's internals for offline reading.
        if let Some(sidecar) = &mut self.beat_sidecar {
            sidecar.record(timestamp, self.beat_detector.debug_state());
        }
        // Dev-only (#4163): the raw evidence this hop's detectors read, for the beat
        // model's training dump. After the beat detector, so the onset flux and the fired
        // beat are this hop's.
        if let Some(sidecar) = &mut self.hop_sidecar {
            sidecar.record(&HopEvidence {
                timestamp,
                loud_silent,
                kick_probability: self.analyzer.kick_probability(),
                kick_frame: self.analyzer.kick_frame(),
                onset_flux: self.beat_detector.raw_onset_flux(),
                pre_norm: &pre_norm,
                beat_activation: beat_result.beat_activation,
                beat_time: (beat_result.beat > 0.5).then_some(beat_result.beat_time),
            });
        }
        raw.onset = beat_result.onset_strength;
        raw.beat = beat_result.beat;
        raw.beat_phase = beat_result.beat_phase;
        raw.bpm = beat_result.bpm / crate::audio::features::BPM_NORM; // normalize to 0-1
        raw.beat_strength = beat_result.beat_strength;
        raw.tempo_confidence = beat_result.tempo_confidence;
        raw.beat_locked = if beat_result.beat_locked { 1.0 } else { 0.0 };

        // A12 (#1463): bar/downbeat/meter tracking. Runs every frame (advances bar_phase
        // on the audio clock, integrates flux); heavy scoring gates on a fired beat. RMS is
        // the pre-normalization level (#60): the adaptive normalizer re-ranges `raw.rms`
        // per hop, which would distort the beat-to-beat loudness rise the tracker scores.
        // #4473: the per-beat trackers run on the beat's SETTLED instant, not its early
        // emission, so their evidence windows and bar clock are what they were.
        let settled_view = super::beat::BeatResult {
            beat: if beat_result.settled_beat_time.is_some() {
                1.0
            } else {
                0.0
            },
            ..beat_result
        };
        let db = self.downbeat_tracker.process(
            &settled_view,
            band_flux,
            pre_norm.rms,
            &pre_norm_chroma,
            timestamp,
            loud_silent,
        );
        if let Some(sidecar) = &mut self.downbeat_sidecar {
            if let Some(d) = self.downbeat_tracker.take_debug() {
                sidecar.record(
                    timestamp,
                    beat_result.settled_beat_time,
                    beat_result.beat_locked,
                    loud_silent,
                    beat_result.bpm,
                    &d,
                );
            }
        }
        raw.bar_phase = db.bar_phase;
        raw.beat_in_bar = db.beat_in_bar;
        raw.bar_index = db.bar_index;
        raw.beat_index = db.beat_index;

        // #80: a positive sync offset. The scheduler already emitted this grid's beats early;
        // the downbeat rides with its beat, predicted from the bar lock, and both phases move
        // forward by the same lead so they wrap with it. The trackers above ran on the settle
        // exactly as without a lead.
        let mut downbeat_fired = db.downbeat > 0.5;
        let mut downbeat_time = beat_result.settled_beat_time;
        let beat_fired = beat_result.beat > 0.5;
        if beat_result.settled_beat_time.is_some() {
            if beat_fired {
                // Emitted and settled on one hop: nothing went out ahead of it.
                self.prefired_downbeat = None;
            } else if self.prefired_downbeat.take().is_some() {
                downbeat_fired = false;
            }
        }
        let lead = self.beat_detector.sync_lead();
        if lead.is_some() && beat_fired && beat_result.settled_beat_time.is_none() {
            // Emitted ahead: this hop's `beat_index` is the coming instant's grid index.
            let predicted = self
                .downbeat_tracker
                .predicts_downbeat(beat_result.beat_index);
            self.prefired_downbeat = predicted;
            if predicted == Some(true) {
                downbeat_fired = true;
                downbeat_time = Some(beat_result.beat_time);
            }
        }
        if let (Some((lead, period)), false) = (lead, loud_silent) {
            let (phase, carry) = lead_phase(raw.beat_phase, lead / period);
            raw.beat_phase = phase;
            raw.beat_index += carry;
            if db.bar_duration > 0.0 {
                let (phase, carry) = lead_phase(raw.bar_phase, lead / db.bar_duration);
                raw.bar_phase = phase;
                raw.bar_index += carry;
            }
        }
        raw.downbeat = if downbeat_fired { 1.0 } else { 0.0 };

        // A18 (#1469): section novelty / build-up / drop. Reads the pre-normalization
        // snapshot + the beat result; heavy work is decimated to ~10 Hz internally.
        let structure =
            self.structure_tracker
                .process(struct_cfg, &pre_norm, &settled_view, timestamp);
        raw.section_novelty = structure.section_novelty;
        raw.buildup = structure.buildup;
        raw.drop = structure.drop;

        // The three counter-latched pulses, read before smoothing (see `HopOutput`).
        let drop_fired = structure.drop > 0.5;

        // Smoothing (per-feature asymmetric EMA; beat/beat_phase pass through)
        let smoothed = self.smoother.smooth(&raw, dt);

        // Dev-only (#2080): dump the structure path's raw inputs for offline sweeps. Takes
        // the fingerprint from `pre_norm` and the label-machine fields from the smoothed
        // features, matching where production reads each (see `structure_sidecar`).
        if let Some(sidecar) = &mut self.structure_sidecar {
            sidecar.record(
                timestamp,
                &pre_norm,
                &smoothed,
                &self.structure_tracker.drop_trace(),
                &struct_cfg,
            );
        }

        // A17 (#1468): sample the render-facing spectrum + mel column from the analyzer's
        // fresh magnitude, so all three ride the same frame across the channel.
        let frame = AudioFrame {
            features: smoothed,
            spectrum: self.analyzer.log_spectrum_512(),
            mel: self.analyzer.spectrogram_column(),
            // A16 (#1467): this hop's delta-MFCC slopes for the `audio.dmfcc.N` sources.
            dmfcc: timbre.dmfcc,
            timestamp,
            // Mirrors the silence gate in `BeatDetector::process` exactly: it pins
            // phase at 0 under perceptual silence, so A8's local oscillator must follow
            // rather than free-run. Same flag the detector gates on — `raw.rms` would
            // be wrong here, since it is post-normalization and hits 0 at the bottom of
            // the adaptive range on loud audio.
            phase_frozen: loud_silent,
            // A8b (#1554): the tracker's own bar-clock denominator, so the render side
            // advances `bar_phase` on the same rate that produced the phase above.
            bar_duration: db.bar_duration,
            beat_time: beat_fired.then_some(beat_result.beat_time),
            downbeat_time: downbeat_time.filter(|_| downbeat_fired),
            // Q4 (#2080): read off the pre-smoothing structure result, like the three pulses
            // above — smoothing a trigger would smear it across hops.
            section_boundary: (structure.boundary > 0.0).then_some(structure.boundary),
        };

        HopOutput {
            frame,
            beat_fired,
            downbeat_fired,
            drop_fired,
            pre_norm,
            beat_activation: beat_result.beat_activation,
        }
    }
}

/// #80: advance a 0..1 sawtooth by `frac` of a cycle. Returns the new phase and 1.0 when the
/// advance carried it past the wrap, so the paired index (`beat_index`, `bar_index`) steps with
/// the phase rather than at the settle, keeping `index + phase` continuous.
fn lead_phase(phase: f32, frac: f64) -> (f32, f32) {
    let p = f64::from(phase) + frac.max(0.0);
    let carry = p.floor();
    ((p - carry) as f32, carry as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lead_phase_carries_past_the_wrap() {
        assert_eq!(lead_phase(0.25, 0.5), (0.75, 0.0));
        let (p, c) = lead_phase(0.75, 0.5);
        assert!((p - 0.25).abs() < 1e-6 && c == 1.0, "{p} {c}");
        assert_eq!(lead_phase(0.4, 0.0), (0.4, 0.0));
    }

    /// Raw (pre-normalization) features after ~2.3 s of a 1 kHz tone riding on `offset`.
    fn settled_features(offset: f32) -> AudioFeatures {
        const SR: f32 = 44100.0;
        let mut a = HopAnalyzer::new(SR, BandScale::Db, TempoConfig::default());
        let mut last = AudioFeatures::default();
        for h in 0..200 {
            let mono: Vec<f32> = (0..ANALYSIS_HOP)
                .map(|i| {
                    let t = (h * ANALYSIS_HOP + i) as f32 / SR;
                    offset + 0.2 * (std::f32::consts::TAU * 1000.0 * t).sin()
                })
                .collect();
            let stereo: Vec<f32> = mono.iter().flat_map(|&x| [x, x]).collect();
            let ts = ((h + 1) * ANALYSIS_HOP) as f64 / f64::from(SR);
            let cfg = (StructureConfig::default(), TempoConfig::default());
            last = a
                .process_hop(&mono, &stereo, ts, cfg.0, cfg.1, Vec::new())
                .pre_norm;
        }
        last
    }

    /// The last frame's published features after `secs` of `signal(t)`.
    fn final_frame(secs: f32, mut signal: impl FnMut(f32) -> f32) -> AudioFeatures {
        const SR: f32 = 44100.0;
        let mut a = HopAnalyzer::new(SR, BandScale::Db, TempoConfig::default());
        let mut last = AudioFeatures::default();
        for h in 0..(secs * SR) as usize / ANALYSIS_HOP {
            let mono: Vec<f32> = (0..ANALYSIS_HOP)
                .map(|i| signal((h * ANALYSIS_HOP + i) as f32 / SR))
                .collect();
            let stereo: Vec<f32> = mono.iter().flat_map(|&x| [x, x]).collect();
            let ts = ((h + 1) * ANALYSIS_HOP) as f64 / f64::from(SR);
            let cfg = (StructureConfig::default(), TempoConfig::default());
            last = a
                .process_hop(&mono, &stereo, ts, cfg.0, cfg.1, Vec::new())
                .frame
                .features;
        }
        last
    }

    /// #81: a steady four-on-the-floor locks and reports high confidence; noise never does.
    #[test]
    fn tempo_trust_tracks_the_lock() {
        let tau = std::f32::consts::TAU;
        let kick = |t: f32| {
            let tb = t % 0.5; // 120 BPM
            (tau * (50.0 + 100.0 * (-tb * 40.0).exp()) * tb).sin() * (-tb * 10.0).exp() * 0.7
        };
        let steady = final_frame(25.0, kick);
        assert_eq!(steady.beat_locked, 1.0, "120 BPM kick never locked");
        assert!(
            steady.tempo_confidence > 0.6,
            "confidence {}",
            steady.tempo_confidence
        );

        let mut lcg = 0x1234_5678u32;
        let noise = final_frame(25.0, |_| {
            lcg = lcg.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((lcg >> 8) as f32 / 8_388_608.0 - 1.0) * 0.2
        });
        assert_eq!(noise.beat_locked, 0.0, "noise locked");
        assert!(
            noise.tempo_confidence < 0.6,
            "confidence {}",
            noise.tempo_confidence
        );
    }

    /// A DC offset larger than the tone it carries would leak into sub_bass through the Hann
    /// main lobe and stop every zero crossing (#55). Once the blocker settles, the tone reads
    /// exactly as it does with no offset.
    #[test]
    fn dc_offset_does_not_reach_the_features() {
        let clean = settled_features(0.0);
        let offset = settled_features(0.3);
        assert!(clean.zcr > 0.0);
        for (name, a, b) in [
            ("sub_bass", clean.sub_bass, offset.sub_bass),
            ("bass", clean.bass, offset.bass),
            ("zcr", clean.zcr, offset.zcr),
            ("rms", clean.rms, offset.rms),
        ] {
            assert!(
                (a - b).abs() < 1e-3,
                "{name}: {a} clean vs {b} with a DC offset"
            );
        }
    }

    /// #4163: every record the hop sidecar writes carries THIS hop's raw evidence, read
    /// back exactly: the kick model's frame and probability, the onset detector's flux,
    /// the silence flag, the pre-normalization snapshot and the beat the grid fired.
    #[test]
    fn hop_sidecar_carries_this_hops_evidence() {
        use crate::audio::hop_sidecar::HopSidecar;
        use crate::audio::kick_model::N_FRAME;

        #[derive(serde::Deserialize)]
        struct Rec {
            k: String,
            i: u64,
            ts: f64,
            sil: u8,
            kp: f32,
            kf: Vec<f32>,
            sf: Vec<f32>,
            pn: Vec<f32>,
            act: f32,
            bt: Option<f64>,
        }
        struct Expect {
            ts: f64,
            silent: bool,
            kp: f32,
            kf: [f32; N_FRAME],
            sf: [f64; 4],
            pn: [f32; crate::audio::features::NUM_FEATURES],
            act: f32,
            bt: Option<f64>,
        }

        const SR: f32 = 44100.0;
        let path = std::env::temp_dir().join(format!("hop_evidence_{}.jsonl", std::process::id()));
        let mut a = HopAnalyzer::new(SR, BandScale::Db, TempoConfig::default());
        a.hop_sidecar = Some(HopSidecar::new(
            std::fs::File::create(&path).unwrap(),
            path.display().to_string(),
            SR,
        ));
        let tau = std::f32::consts::TAU;
        // Half a second of silence, then a 120 BPM kick: the first hops exercise the gate.
        let kick = |t: f32| {
            if t < 0.5 {
                return 0.0;
            }
            let tb = t % 0.5;
            (tau * (50.0 + 100.0 * (-tb * 40.0).exp()) * tb).sin() * (-tb * 10.0).exp() * 0.7
        };
        let mut expect = Vec::new();
        for h in 0..(12.0 * SR) as usize / ANALYSIS_HOP {
            let mono: Vec<f32> = (0..ANALYSIS_HOP)
                .map(|i| kick((h * ANALYSIS_HOP + i) as f32 / SR))
                .collect();
            let stereo: Vec<f32> = mono.iter().flat_map(|&x| [x, x]).collect();
            let ts = ((h + 1) * ANALYSIS_HOP) as f64 / f64::from(SR);
            let cfg = (StructureConfig::default(), TempoConfig::default());
            let out = a.process_hop(&mono, &stereo, ts, cfg.0, cfg.1, Vec::new());
            expect.push(Expect {
                ts,
                silent: out.frame.phase_frozen,
                kp: a.analyzer.kick_probability(),
                kf: *a.analyzer.kick_frame(),
                sf: a.beat_detector.raw_onset_flux(),
                pn: *out.pre_norm.as_slice(),
                act: out.beat_activation,
                bt: out.frame.beat_time,
            });
        }
        drop(a);
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let mut lines = text.lines();
        let header = lines.next().unwrap();
        assert!(
            header.starts_with("{\"k\":\"h\",\"v\":2,\"sr\":44100,\"hop\":512,\"kf\":["),
            "{header}"
        );
        let recs: Vec<Rec> = lines
            .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
            .collect();
        assert_eq!(recs.len(), expect.len(), "one record per hop");
        let (mut silent_hops, mut beats, mut flux_hops) = (0, 0, 0);
        for (n, (r, e)) in recs.iter().zip(&expect).enumerate() {
            assert_eq!(r.k, "r");
            assert_eq!(r.i as usize, n);
            assert!(
                (r.ts - e.ts).abs() < 1e-6,
                "hop {n}: ts {} vs {}",
                r.ts,
                e.ts
            );
            assert_eq!(r.sil, u8::from(e.silent), "hop {n}: silence flag");
            assert_eq!(r.kp, e.kp, "hop {n}: kick probability");
            assert_eq!(r.kf, e.kf.to_vec(), "hop {n}: kick frame");
            assert_eq!(
                r.sf,
                e.sf.iter().map(|&v| v as f32).collect::<Vec<_>>(),
                "hop {n}: onset flux"
            );
            assert_eq!(r.pn, e.pn.to_vec(), "hop {n}: pre_norm");
            assert_eq!(r.act, e.act, "hop {n}: activation");
            match (r.bt, e.bt) {
                (None, None) => {}
                (Some(x), Some(y)) => assert!((x - y).abs() < 1e-6, "hop {n}: beat time"),
                (x, y) => panic!("hop {n}: bt {x:?} vs fired {y:?}"),
            }
            silent_hops += usize::from(e.silent);
            beats += usize::from(r.bt.is_some());
            flux_hops += usize::from(r.sf[0] > 0.0);
        }
        assert!(silent_hops > 0, "the silent lead-in never read as silent");
        assert!(flux_hops > 0, "the onset detector never saw the kick");
        assert!(beats > 0, "no beat fired in 12 s of a 120 BPM kick");
    }

    /// #75: once warm, a hop allocates nothing on the analysis thread — in the detectors or
    /// for the frame it hands the render thread. (Rings and windows reach their high-water
    /// marks in the first few seconds.)
    #[test]
    fn a_warm_hop_allocates_nothing() {
        const SR: f32 = 44100.0;
        let mut a = HopAnalyzer::new(SR, BandScale::Db, TempoConfig::default());
        let tau = std::f32::consts::TAU;
        // A 120 BPM kick under an A–C♯ dyad, so pitch, chroma and key all have work to do.
        let sig = |t: f32| {
            let tb = t % 0.5;
            (tau * (50.0 + 100.0 * (-tb * 40.0).exp()) * tb).sin() * (-tb * 10.0).exp() * 0.6
                + 0.1 * (tau * 220.0 * t).sin()
                + 0.08 * (tau * 277.2 * t).sin()
        };
        let mut mono = vec![0.0f32; ANALYSIS_HOP];
        let mut stereo = vec![0.0f32; ANALYSIS_HOP * 2];
        let (mut warm_hops, mut allocs) = (0, 0);
        for h in 0..(30.0 * SR) as usize / ANALYSIS_HOP {
            for (i, m) in mono.iter_mut().enumerate() {
                *m = sig((h * ANALYSIS_HOP + i) as f32 / SR);
                stereo[2 * i] = *m;
                stereo[2 * i + 1] = *m;
            }
            let ts = ((h + 1) * ANALYSIS_HOP) as f64 / f64::from(SR);
            let cfg = (StructureConfig::default(), TempoConfig::default());
            let (n, out) = crate::test_alloc::count_allocs(|| {
                a.process_hop(&mono, &stereo, ts, cfg.0, cfg.1, Vec::new())
            });
            if ts > 15.0 {
                warm_hops += 1;
                allocs += n;
                assert!(out.frame.features.beat_locked > 0.5, "lost lock at {ts:.2}");
            }
        }
        assert!(warm_hops > 1000);
        assert_eq!(allocs, 0, "{allocs} allocations over {warm_hops} warm hops");
    }

    /// One hop of [`run_sync`]: when it ran, what fired, and the clocks it published.
    struct SyncHop {
        ts: f64,
        beat: Option<f64>,
        downbeat: Option<f64>,
        beat_clock: f32,
        bar_clock: f32,
    }

    /// The real chain over 24 s of a 120 BPM kick, accented on every fourth hit so the bar
    /// has a "one", with a sync lead of `lead` seconds.
    fn run_sync(lead: f64) -> Vec<SyncHop> {
        const SR: f32 = 44100.0;
        let mut a = HopAnalyzer::new(SR, BandScale::Db, TempoConfig::default());
        a.set_sync_lead(lead);
        let tau = std::f32::consts::TAU;
        let kick = |t: f32| {
            let tb = t % 0.5;
            let gain = if ((t / 0.5) as u32).is_multiple_of(4) {
                0.9
            } else {
                0.45
            };
            (tau * (50.0 + 100.0 * (-tb * 40.0).exp()) * tb).sin() * (-tb * 10.0).exp() * gain
        };
        let mut hops = Vec::new();
        for h in 0..(24.0 * SR) as usize / ANALYSIS_HOP {
            let mono: Vec<f32> = (0..ANALYSIS_HOP)
                .map(|i| kick((h * ANALYSIS_HOP + i) as f32 / SR))
                .collect();
            let stereo: Vec<f32> = mono.iter().flat_map(|&x| [x, x]).collect();
            let ts = ((h + 1) * ANALYSIS_HOP) as f64 / f64::from(SR);
            let cfg = (StructureConfig::default(), TempoConfig::default());
            let out = a.process_hop(&mono, &stereo, ts, cfg.0, cfg.1, Vec::new());
            let f = &out.frame.features;
            assert_eq!(out.beat_fired, out.frame.beat_time.is_some());
            assert_eq!(out.downbeat_fired, out.frame.downbeat_time.is_some());
            hops.push(SyncHop {
                ts,
                beat: out.frame.beat_time,
                downbeat: out.frame.downbeat_time,
                beat_clock: f.beat_index + f.beat_phase,
                bar_clock: f.bar_index + f.bar_phase,
            });
        }
        hops
    }

    /// #80: with a sync lead, the same beats and downbeats come out `lead` earlier, on hops
    /// that much earlier (a downbeat up to a further hop and `BEAT_LEAD_SECS` sooner: it used
    /// to wait for its beat's settle, and now goes out with the beat); `index + phase` stays continuous
    /// for both clocks, so the phases wrap with the early beat rather than at the settle.
    #[test]
    fn sync_lead_fires_beats_downbeats_and_phases_early() {
        const LEAD: f64 = 0.08;
        // From well after the tempo and bar locks to a beat short of the end.
        let window = |hops: &[SyncHop], pick: fn(&SyncHop) -> Option<f64>, shift: f64| {
            hops.iter()
                .filter_map(|h| pick(h).map(|t| (t + shift, h.ts + shift)))
                .filter(|&(t, _)| (10.0..23.0).contains(&t))
                .collect::<Vec<_>>()
        };
        let plain = run_sync(0.0);
        let led = run_sync(LEAD);
        for (name, pick) in [
            (
                "beat",
                (|h: &SyncHop| h.beat) as fn(&SyncHop) -> Option<f64>,
            ),
            ("downbeat", |h: &SyncHop| h.downbeat),
        ] {
            let base = window(&plain, pick, 0.0);
            let early = window(&led, pick, LEAD);
            assert!(
                base.len() >= if name == "beat" { 20 } else { 5 },
                "{name}: {base:?}"
            );
            assert_eq!(base.len(), early.len(), "{name}: {base:?} vs {early:?}");
            let hop = ANALYSIS_HOP as f64 / 44100.0;
            let slack = if name == "beat" {
                hop
            } else {
                2.0 * hop + 0.010
            };
            for ((t0, h0), (t1, h1)) in base.iter().zip(&early) {
                assert!((t0 - t1).abs() < 1e-6, "{name} {t0:.4}: led stamp {t1:.4}");
                assert!(
                    (-hop - 1e-9..=slack).contains(&(h0 - h1)),
                    "{name} {t0:.4}: hop {h0:.4} vs {h1:.4}"
                );
            }
        }
        // Every pre-fired downbeat rides its beat's hop.
        for h in led.iter().filter(|h| h.ts > 10.0 && h.downbeat.is_some()) {
            assert_eq!(
                h.beat, h.downbeat,
                "downbeat at {:.3} without its beat",
                h.ts
            );
        }
        // #293: once locked, `index + phase` never steps back and never skips, with or
        // without a lead — the phases wrap on the hop their index steps, not a hop before.
        // (The slack is f32 rounding of `index + phase` while a phase holds below 1.)
        for (name, clock) in [
            ("beat", (|h: &SyncHop| h.beat_clock) as fn(&SyncHop) -> f32),
            ("bar", |h: &SyncHop| h.bar_clock),
        ] {
            for (run, hops) in [("unled", &plain), ("led", &led)] {
                for w in hops.windows(2).filter(|w| w[0].ts > 6.5) {
                    let step = clock(&w[1]) - clock(&w[0]);
                    assert!(
                        (-1e-5..0.3).contains(&step),
                        "{run} {name} clock stepped {step} at {:.3}",
                        w[1].ts
                    );
                }
            }
        }
    }
}
