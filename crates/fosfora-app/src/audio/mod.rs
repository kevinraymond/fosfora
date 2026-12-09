pub mod analyzer;
pub mod beat;
pub mod beat_model;
pub mod beat_sidecar;
pub mod capture;
pub mod chroma;
pub mod decimate;
pub mod downbeat;
pub mod downbeat_sidecar;
pub mod downmix;
pub mod features;
pub mod hop;
pub mod hop_sidecar;
pub mod hpss;
pub mod input_level;
pub mod interp;
pub mod key;
pub mod key_sidecar;
pub mod kick_model;
pub mod loudness;
pub mod normalizer;
#[cfg(any(target_os = "windows", test))]
pub mod pcm;
pub mod pitch;
#[cfg(target_os = "linux")]
pub mod pulse_capture;
pub mod ranging;
pub mod reconnect;
pub mod resample;
pub mod schema;
pub mod sidecar_file;
pub mod smoother;
pub mod stereo;
pub mod structure;
pub mod structure_sidecar;
mod sync_delay;
pub mod timbre;
#[cfg(target_os = "windows")]
pub mod wasapi_capture;

pub use features::AudioFeatures;
pub use input_level::InputLevel;

/// Why an [`AudioSystem`] could not be built. A capture device that will not open is
/// not one of these: that yields an inactive system with `last_error` set, so the app
/// runs on without audio.
#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    /// The OS refused the analysis thread (a thread or memory limit was reached).
    #[error("failed to spawn audio thread: {0}")]
    ThreadSpawn(#[source] std::io::Error),
}

/// A single analyzed audio frame handed from the audio thread to the render thread.
/// Carries the scalar [`AudioFeatures`] plus the two array streams the A17 audio textures
/// need (#1468): a log-frequency magnitude spectrum and one mel-spectrogram column.
/// Bundling them in one message keeps all three consistent for the same frame and reuses
/// the existing bounded crossbeam channel — no extra handoff.
pub struct AudioFrame {
    pub features: AudioFeatures,
    /// Log-frequency magnitude spectrum, bins in 0..1 (fills the `audio_spectrum` texture).
    /// Inline rather than boxed, so producing a frame allocates nothing (#75).
    pub spectrum: [f32; analyzer::SPECTRUM_BINS],
    /// One mel-spectrogram column, bands in 0..1 (scrolls into the `audio_spectrogram`
    /// texture).
    pub mel: [f32; analyzer::SPECTROGRAM_MELS],
    /// A16 (#1467): the 13 delta-MFCC slopes for this hop, feeding the bindings-only
    /// `audio.dmfcc.N` sources. Carried alongside `mel` (not in [`AudioFeatures`] — bindings-only,
    /// to save the uniform budget).
    pub dmfcc: [f32; 13],
    /// A5 sample-clock time this hop was analyzed at (`samples_consumed / sample_rate`),
    /// seconds. Frames are exactly [`ANALYSIS_HOP`] apart; the A8 render playhead (#1459)
    /// interpolates between frames on this clock.
    pub timestamp: f64,
    /// The audio side froze `beat_phase` at 0 for this frame — the A10 perceptual silence
    /// flag (`loudness_m < −55 LUFS`), see [`beat`]`::BeatDetector::process`. Carried
    /// explicitly because the render thread only sees the *smoothed* rms, which lags the
    /// freeze by ~1s — long enough for A8's local phase to free-run over the start of a
    /// silence. (It cannot be re-derived from `rms` at all: the normalizer floors that at 0
    /// in the trough between every hit on perfectly loud audio — finding #1551.)
    pub phase_frozen: bool,
    /// Seconds per bar, the denominator the audio thread's `bar_phase` is running on, or 0.0
    /// when there is no bar clock yet. Carried so the A8b render playhead (#1554) can advance
    /// its own `bar_phase` at exactly this rate; see [`downbeat`]`::DownbeatTracker::bar_clock`.
    ///
    /// Refreshed *only on a downbeat*, in the same branch that zeroes `bar_phase` — which is
    /// the property the render side leans on. It is deliberately not `meter`: that changes on
    /// any beat, mid-bar, and re-deriving the rate from it would fight the phase it chases.
    pub bar_duration: f64,
    /// Q1: the fired beat's event time on the sample clock, seconds — `Some` only on the
    /// hop where `features.beat` pulses. Carried separately from `timestamp` because the
    /// scheduler's beat may belong to an instant earlier than the hop that emitted it;
    /// the Signal emitter stamps `/beat` and `/downbeat` with this, not the hop time.
    pub beat_time: Option<f64>,
    /// #4473: the downbeat's event time, `Some` only on the hop `features.downbeat` pulses:
    /// the settled beat's emitted time, so `/downbeat` carries the same clock as `/beat`
    /// while the bar tracker itself decides on the instant.
    pub downbeat_time: Option<f64>,
    /// Q4 (#2080): confidence 0..1 on the hop a section boundary is confirmed, `None`
    /// otherwise. Carried here rather than in [`AudioFeatures`] because it is a trigger no
    /// shader wants and the uniform ABI is the expensive place to spend a slot; the bindable
    /// continuous form of the same information is `section_novelty`.
    ///
    /// The boundary it reports sits [`structure::BOUNDARY_LAG_SECONDS`] in the past — the
    /// detector's kernel centring plus its peak-confirmation delay. Consumers that place
    /// boundaries in musical time must subtract it; consumers that just want a cue do not
    /// care. The Signal emitter publishes both the confidence and the age.
    pub section_boundary: Option<f32>,
}

/// Running totals for the three counter-latched 1-frame pulses — `beat` (A7), `downbeat`
/// (A12 #1463) and `drop` (A18 #1469). Snapshot of the atomics the audio thread increments,
/// taken by [`AudioEngine::pulse_counts`].
///
/// Exists for *external* consumers (#1976). Internally the pulses are fine: bindings and the
/// timeline poll `latest_features()` every render frame, so the counter-latch there delivers
/// every event. Over OSC they are not — the sender is rate-limited well below the render rate,
/// so a pulse reaches the wire only if its single frame happens to land on a send tick. A
/// total survives that, because it is still there on the next tick.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PulseCounts {
    pub beat: u32,
    pub downbeat: u32,
    pub drop: u32,
}

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;

pub use self::beat::{
    SYNC_OFFSET_MAX_MS, SYNC_OFFSET_MIN_MS, TempoCommand, TempoConfig, TempoControl, TempoPreset,
};
use self::capture::{AudioCapture, RingBuffer};
use self::hop::HopAnalyzer;
use self::interp::FeatureInterpolator;
pub use self::structure::StructureConfig;
use crate::inbound::DropOldestSender;
use crate::settings::BandScale;

/// Holds the capture backend, keeping it alive while the audio processing thread runs.
/// On Linux, this may be either PulseAudio (preferred) or cpal/ALSA (fallback).
/// On Windows, this may be WASAPI loopback (preferred) or cpal (fallback).
#[allow(dead_code)]
enum CaptureBackend {
    Cpal(AudioCapture),
    /// Samples come from a caller-owned producer (`AudioSystem::from_ring`);
    /// nothing to hold open.
    External,
    #[cfg(target_os = "linux")]
    Pulse(pulse_capture::PulseCapture),
    #[cfg(target_os = "windows")]
    Wasapi(wasapi_capture::WasapiCapture),
}

/// Result of successfully opening an audio backend.
struct OpenedBackend {
    ring: Arc<RingBuffer>,
    sample_rate: f32,
    device_name: String,
    callback_count: Arc<AtomicU64>,
    backend: CaptureBackend,
    using_native_backend: bool,
    /// A9 (#1460): set by the capture thread when it dies of its own accord. The watchdog's
    /// only unambiguous death signal — see [`reconnect::Health`].
    capture_failed: Arc<AtomicBool>,
    /// A9 (#1460): whether this backend keeps delivering data (zeros) while nothing is
    /// playing. Only then does a frozen `callback_count` mean the device is gone rather than
    /// merely idle. This is where the per-backend policy lives, so nothing downstream of
    /// `open_backend` has to know which platform it is on.
    silence_delivers_data: bool,
}

/// What an analysis thread hands back when it stops, so the thread for the next device can
/// go on from it (GH #68): tempo, key and normalizer ranges stay across a device switch.
/// [`hop::CarriedDetectors`] says what is kept and what starts new.
///
/// Only good for the analysis rate and band scale the detectors were built for. They size
/// their windows from the rate, so a device at another rate still starts cold.
struct CarriedAnalysis {
    analysis_rate: u32,
    band_scale: BandScale,
    detectors: hop::CarriedDetectors,
    /// The sample clock. Carried with the detectors because the beat scheduler holds
    /// timestamps on it, and a clock restarted at 0 would put them all in the future.
    samples_consumed: u64,
}

/// What the input meter shows (#84): the raw input, before the trim.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InputMeter {
    /// Peak level with a falling hold, dBFS, floored at [`METER_FLOOR_DB`].
    pub peak_dbfs: f32,
    /// A sample clipped within the last [`CLIP_HOLD`].
    pub clipping: bool,
    /// Clipped samples since audio started.
    pub clips: u64,
}

/// Bottom of the meter scale, dBFS.
pub const METER_FLOOR_DB: f32 = -60.0;
/// How fast the held peak falls, dB per second.
const METER_FALL_DB_PER_SEC: f32 = 20.0;
/// How long the clip light stays on after the last clipped sample.
pub const CLIP_HOLD: Duration = Duration::from_secs(2);
/// A meter not read for longer than this restarts instead of showing what built up.
const METER_STALE: Duration = Duration::from_millis(500);

/// UI-side meter ballistics, owned by the render thread.
#[derive(Debug, Default)]
struct MeterState {
    peak_db: Option<f32>,
    at: Option<Instant>,
    clips_seen: u64,
    clip_at: Option<Instant>,
}

/// How long `callback_count` may stay frozen before the watchdog calls it a stall.
const STALL_TIMEOUT: Duration = Duration::from_secs(10);

/// #73: the longest the analysis thread parks waiting for a capture push before it re-checks
/// for shutdown. Samples wake it sooner; this only matters when none arrive.
const SAMPLE_WAIT: Duration = Duration::from_millis(20);

/// A9b (#1617): how often to ask `pactl` which sink is default. Each poll forks a subprocess,
/// so this is a cadence rather than a per-frame check; it matches `list_devices`' rescan gap.
#[cfg(target_os = "linux")]
const SINK_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// A9 (#1460): what the status bar's AUD dot shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioIndicator {
    Live,
    /// Stalled, but not being acted on — an idle loopback backend, or auto-reconnect off.
    Quiet,
    Reconnecting {
        attempt: u32,
    },
    /// Attempts exhausted, or no backend open at all.
    Failed,
}

/// A9 (#1460): how [`AudioSystem::adopt`] disposes of the outgoing capture backend.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Teardown {
    /// Join on the calling thread. Releases the device *before* the reopen, which an
    /// exclusive ALSA `hw:` device needs in order to open again. Correct for a user-initiated
    /// switch: the backend is healthy, so its capture thread exits within one read period.
    Blocking,
    /// Hand the backend to a detached reaper and return at once. A stalled backend's capture
    /// thread may be blocked in a timeout-less `pa_simple_read`; joining it here would freeze
    /// the render thread for as long as the stall lasts.
    Reap,
}

/// Try native loopback first (PulseAudio on Linux, WASAPI on Windows), then cpal.
/// When a specific device is requested, skip native loopback and go straight to cpal.
fn open_backend(device_name: Option<&str>) -> Result<OpenedBackend, String> {
    if device_name.is_none() {
        #[cfg(target_os = "linux")]
        {
            match pulse_capture::PulseCapture::new() {
                Ok(pulse) => {
                    return Ok(OpenedBackend {
                        ring: pulse.ring.clone(),
                        sample_rate: pulse.sample_rate as f32,
                        device_name: pulse.device_name.clone(),
                        callback_count: pulse.callback_count.clone(),
                        capture_failed: pulse.capture_failed.clone(),
                        backend: CaptureBackend::Pulse(pulse),
                        using_native_backend: true,
                        // A monitor source of a suspended sink stops delivering, which is
                        // indistinguishable from death by callback count alone. Read errors
                        // are this backend's real death signal.
                        silence_delivers_data: false,
                    });
                }
                Err(e) => {
                    log::info!("PulseAudio unavailable ({e}), falling back to ALSA");
                }
            }
        }

        #[cfg(target_os = "windows")]
        {
            match wasapi_capture::WasapiCapture::new() {
                Ok(wasapi) => {
                    return Ok(OpenedBackend {
                        ring: wasapi.ring.clone(),
                        sample_rate: wasapi.sample_rate as f32,
                        device_name: wasapi.device_name.clone(),
                        callback_count: wasapi.callback_count.clone(),
                        capture_failed: wasapi.capture_failed.clone(),
                        backend: CaptureBackend::Wasapi(wasapi),
                        using_native_backend: true,
                        // Loopback delivers no packets at all while nothing is playing, so a
                        // frozen callback count is just as likely to be a quiet passage as a
                        // dead endpoint. COM errors are this backend's real death signal.
                        silence_delivers_data: false,
                    });
                }
                Err(e) => {
                    log::info!("WASAPI loopback unavailable ({e}), falling back to cpal");
                }
            }
        }
    }

    match AudioCapture::new_with_device(device_name) {
        Ok(capture) => Ok(OpenedBackend {
            ring: capture.ring.clone(),
            sample_rate: capture.sample_rate as f32,
            device_name: capture.device_name.clone(),
            callback_count: capture.callback_count.clone(),
            capture_failed: capture.capture_failed.clone(),
            backend: CaptureBackend::Cpal(capture),
            using_native_backend: false,
            // An input stream's callbacks run on the device clock and deliver zeros through
            // silence, so here — and only here — a frozen callback count does mean death.
            silence_delivers_data: true,
        }),
        Err(e) => Err(format!("{e}")),
    }
}

/// Manages the audio pipeline: capture -> FFT -> normalize -> beat detect -> smooth -> send to main thread.
pub struct AudioSystem {
    receiver: Receiver<AudioFrame>,
    latest: Option<AudioFeatures>,
    /// A8 (#1459): blends the audio thread's 86.1 Hz frames up to render rate and locally
    /// advances `beat_phase`, so neither stair-steps on a 120-144 Hz display.
    interp: FeatureInterpolator,
    /// Newest log-frequency spectrum column received (A17 `audio_spectrum`, #1468).
    /// Held between polls so the render thread always has a value to upload.
    latest_spectrum: Vec<f32>,
    /// Mel-spectrogram columns received since the last `latest_features` poll, oldest
    /// first (A17 `audio_spectrogram`, #1468). Drained by the render thread each frame.
    pending_mel: Vec<[f32; analyzer::SPECTROGRAM_MELS]>,
    /// Newest mel-spectrogram column received (A1b, #1512). Held between polls (like
    /// `latest_spectrum`) so the binding bus can expose `audio.mel.N` sources without
    /// stealing columns from the draining spectrogram-texture path (`pending_mel`).
    latest_mel: Vec<f32>,
    /// Newest delta-MFCC slopes received (A16 `audio.dmfcc.N`, #1467). Held between polls like
    /// `latest_mel` so the binding bus can expose the sources; bindings-only (not in the ABI).
    latest_dmfcc: [f32; 13],
    pub device_name: String,
    pub active: bool,
    pub last_error: Option<String>,
    shutdown: Arc<AtomicBool>,
    thread_handle: Option<thread::JoinHandle<CarriedAnalysis>>,
    /// GH #68: the last analysis thread's detectors, held while no device is open (a failed
    /// open, or the gap in a reconnect) for the next thread to take up.
    parked_analysis: Option<CarriedAnalysis>,
    callback_count: Arc<AtomicU64>,
    started_at: Instant,
    _capture: Option<CaptureBackend>,
    /// True when using a native backend (PulseAudio/WASAPI) for the current capture.
    using_native_backend: bool,
    /// Cached device list, refreshed in background to avoid blocking the UI thread.
    cached_devices: Arc<Mutex<Vec<String>>>,
    /// Whether a background scan is already in flight.
    scan_in_flight: Arc<AtomicBool>,
    /// When the last device scan completed.
    last_scan: Instant,
    /// Ring buffer mirroring audio samples for recording (written by audio thread).
    pub recording_ring: Arc<RingBuffer>,
    /// Sample rate of what `recording_ring` carries, which is what a recording must encode at.
    /// Follows the device, except across a switch made while a recording drains the ring: then
    /// it holds and the new analysis thread resamples into it (#79).
    pub recording_rate: u32,
    /// Audio sample rate in Hz.
    pub sample_rate: u32,
    /// How the analyzer scales the 7 bands (A1 #1452). Held so a device switch preserves it
    /// and `set_band_scale` can rebuild the pipeline with a new value.
    band_scale: BandScale,
    /// Live-tunable A18 structure-detection thresholds (#1510). Shared with the audio thread,
    /// which snapshots it once per hop; the audio panel writes it directly (no pipeline
    /// rebuild). Threaded through `switch_device` so user tuning survives a device change.
    tuning: Arc<Mutex<StructureConfig>>,
    /// Live tempo prior + one-shot octave/tap commands (A7 #1458). Same shape as `tuning`:
    /// shared with the audio thread, snapshotted once per hop, threaded through
    /// `switch_device`. The mailbox half carries UI/MIDI/OSC overrides to the detector.
    tempo: Arc<Mutex<TempoControl>>,
    /// Input trim and the raw-input meter (#84). Shared with the audio thread and threaded
    /// through `switch_device`, so the trim survives a device change.
    input: Arc<InputLevel>,
    /// UI-side ballistics for [`input_meter`](Self::input_meter).
    meter: MeterState,
    /// Beat taps for tap tempo (A7 #1458). Held as `Instant`s rather than offsets from
    /// `started_at`, which `switch_device` resets — a reset clock mid-sequence would turn
    /// the stored taps into garbage intervals.
    tap_times: Vec<Instant>,
    /// Total beats detected, incremented by the audio thread. The consumer compares
    /// this against `beats_seen` so a 1-frame beat pulse survives channel overflow
    /// and the drain-to-newest loop in `latest_features()`.
    beat_counter: Arc<AtomicU32>,
    /// Value of `beat_counter` at the end of the previous `latest_features()` poll.
    beats_seen: u32,
    /// Total downbeats detected (A12 #1463), counted by the audio thread. Same pattern as
    /// `beat_counter`: the consumer compares against `downbeats_seen` so a 1-frame downbeat
    /// pulse survives channel overflow and the drain-to-newest loop in `latest_features()`.
    downbeat_counter: Arc<AtomicU32>,
    /// Value of `downbeat_counter` at the end of the previous `latest_features()` poll.
    downbeats_seen: u32,
    /// Total drops detected (A18 #1469), counted by the audio thread. Same counter-latch as
    /// `beat`/`downbeat` so the 1-frame drop pulse survives channel overflow and the
    /// drain-to-newest loop in `latest_features()`.
    drop_counter: Arc<AtomicU32>,
    /// Value of `drop_counter` at the end of the previous `latest_features()` poll.
    drops_seen: u32,
    /// When the last frame arrived over the channel (for stale-feature decay).
    last_frame_at: Instant,
    /// When `latest_features()` was last polled (for frame-rate-independent decay).
    last_poll_at: Instant,
    /// `callback_count` value at the last `poll_health()` call.
    last_cb_count: u64,
    /// When `callback_count` last advanced.
    cb_changed_at: Instant,
    /// Whether the current stall episode has already been reported.
    stall_reported: bool,
    /// A9 (#1460): set by the capture thread when it dies of its own accord — the watchdog's
    /// unambiguous death signal. Belongs to the backend, so `adopt` swaps it.
    capture_failed: Arc<AtomicBool>,
    /// A9 (#1460): whether a frozen `callback_count` means death on this backend. See
    /// [`OpenedBackend::silence_delivers_data`]. Belongs to the backend, so `adopt` swaps it.
    silence_delivers_data: bool,
    /// A9 (#1460): backoff and attempt bookkeeping for the current stall episode. Deliberately
    /// *not* swapped by `adopt` — like `band_scale`, it belongs to the system rather than to
    /// any one backend, and an episode outlives the backends it cycles through.
    reconnect: reconnect::ReconnectState,
    /// A9 (#1460): an `open_backend` call in flight on a worker thread. `None` when no reopen
    /// is pending. Sole owner of the receiver, so dropping it orphans the worker — which is
    /// how a manual switch cancels a reconnect.
    pending_open: Option<Receiver<Result<OpenedBackend, String>>>,
    /// A9 (#1460): what `pending_open` is trying to reopen, so the landing `adopt` can name it
    /// (a cpal open silently falls back to the default device, so the result cannot say).
    reopen_target: Option<String>,
    /// A9b (#1617): newest `<sink>.monitor` the background sink poll has seen, `None` until
    /// `pactl` first answers. Linux/Pulse only — `find_monitor_source` is Pulse-specific, and
    /// WASAPI's equivalent is a follow-up (finding #1616).
    #[cfg(target_os = "linux")]
    default_sink: Arc<Mutex<Option<String>>>,
    /// A9b (#1617): whether a background sink poll is already in flight.
    #[cfg(target_os = "linux")]
    sink_poll_in_flight: Arc<AtomicBool>,
    /// A9b (#1617): when the last sink poll was spawned.
    #[cfg(target_os = "linux")]
    last_sink_poll: Instant,
}

impl AudioSystem {
    #[allow(dead_code)]
    pub fn new() -> Result<Self, AudioError> {
        Self::new_with_device(
            None,
            BandScale::default(),
            Arc::new(Mutex::new(StructureConfig::default())),
            Arc::new(Mutex::new(TempoControl::default())),
        )
    }

    /// For tests: no device opened and none scanned for, as on a machine
    /// with no audio.
    #[cfg(test)]
    pub(crate) fn offline() -> Self {
        let mut sys = Self::unavailable(
            "offline".to_string(),
            None,
            BandScale::default(),
            Arc::new(Mutex::new(StructureConfig::default())),
            Arc::new(Mutex::new(TempoControl::default())),
            Arc::new(InputLevel::default()),
            Arc::new(RingBuffer::new()),
            None,
            None,
        );
        // Scanned just now, so drawing the picker starts no scan.
        sys.last_scan = Instant::now();
        sys
    }

    /// Open `device_name` (the default input when `None`) and start the analysis thread.
    ///
    /// Fails only when that thread cannot be spawned. A device that will not open is not
    /// an error: the system comes back inactive with `last_error` set.
    pub fn new_with_device(
        device_name: Option<&str>,
        band_scale: BandScale,
        tuning: Arc<Mutex<StructureConfig>>,
        tempo: Arc<Mutex<TempoControl>>,
    ) -> Result<Self, AudioError> {
        Self::from_opened(
            open_backend(device_name),
            device_name,
            band_scale,
            tuning,
            tempo,
            Arc::new(InputLevel::default()),
            Arc::new(RingBuffer::new()),
            None,
            None,
        )
    }

    /// The analysis pipeline over samples the caller produces instead of a
    /// capture device: `ring` must receive interleaved stereo f32 at
    /// `sample_rate` from a single producer, which also bumps
    /// `callback_count` per delivery so the watchdog can tell a stalled
    /// producer from silence. Auto-reconnect is off: there is no device to
    /// reopen. Added for the XR build's file playback tap (S6), where the
    /// visuals must follow what the speakers play, not what the microphones
    /// hear.
    pub fn from_ring(
        ring: Arc<RingBuffer>,
        sample_rate: u32,
        callback_count: Arc<AtomicU64>,
        band_scale: BandScale,
        tuning: Arc<Mutex<StructureConfig>>,
        tempo: Arc<Mutex<TempoControl>>,
    ) -> Result<Self, AudioError> {
        let opened = OpenedBackend {
            ring,
            sample_rate: sample_rate as f32,
            device_name: "external".to_owned(),
            callback_count,
            backend: CaptureBackend::External,
            using_native_backend: false,
            capture_failed: Arc::new(AtomicBool::new(false)),
            silence_delivers_data: true,
        };
        let mut system = Self::from_opened(
            Ok(opened),
            None,
            band_scale,
            tuning,
            tempo,
            Arc::new(InputLevel::default()),
            Arc::new(RingBuffer::new()),
            None,
            None,
        )?;
        system.set_auto_reconnect(false);
        Ok(system)
    }

    /// Build the analysis pipeline and all render-facing state around an already-opened
    /// backend.
    ///
    /// Split out of `new_with_device` at the `open_backend` seam (A9 #1460) so the reconnect
    /// path can run that call — which forks a `pactl` subprocess and blocks on the PulseAudio
    /// server — on a worker thread and hand the result in here. See `start_reopen`.
    ///
    /// `requested` is what the caller asked for, needed only to name the device on the error
    /// path (where nothing opened, so `opened` cannot say). `recording_ring` is threaded in
    /// rather than created here so a reopen can keep the *same* ring: an in-progress recording
    /// holds a clone of it, and handing it a fresh one would silently strand its writer.
    fn from_opened(
        opened: Result<OpenedBackend, String>,
        requested: Option<&str>,
        band_scale: BandScale,
        tuning: Arc<Mutex<StructureConfig>>,
        tempo: Arc<Mutex<TempoControl>>,
        input: Arc<InputLevel>,
        recording_ring: Arc<RingBuffer>,
        recording_rate: Option<u32>,
        carried: Option<CarriedAnalysis>,
    ) -> Result<Self, AudioError> {
        // A full queue evicts its oldest frame (#59): when the render side stalls, the
        // newest analysis is what it should see on catching up, not frames from before the
        // stall.
        let (tx, rx) = crate::inbound::bounded::<AudioFrame>(4);

        let shutdown = Arc::new(AtomicBool::new(false));
        let beat_counter = Arc::new(AtomicU32::new(0));
        let downbeat_counter = Arc::new(AtomicU32::new(0));
        let drop_counter = Arc::new(AtomicU32::new(0));

        match opened {
            Ok(opened) => {
                let shutdown_flag = shutdown.clone();
                let ring = opened.ring.clone();
                let sample_rate = opened.sample_rate;
                let rec_ring = recording_ring.clone();
                let recording_rate = recording_rate.unwrap_or(sample_rate as u32);
                let beats = beat_counter.clone();
                let downbeats = downbeat_counter.clone();
                let drops = drop_counter.clone();
                let tuning_thread = tuning.clone();
                let tempo_thread = tempo.clone();
                let input_thread = input.clone();

                let thread_handle = thread::Builder::new()
                    .name("fosfora-audio".into())
                    .spawn(move || {
                        audio_thread(
                            ring,
                            sample_rate,
                            tx,
                            shutdown_flag,
                            rec_ring,
                            recording_rate,
                            beats,
                            downbeats,
                            drops,
                            band_scale,
                            tuning_thread,
                            tempo_thread,
                            input_thread,
                            carried,
                        )
                    })
                    .map_err(AudioError::ThreadSpawn)?;

                Ok(Self {
                    receiver: rx,
                    latest: None,
                    interp: FeatureInterpolator::new(decimate::analysis_rate(sample_rate as u32)),
                    latest_spectrum: vec![0.0; analyzer::SPECTRUM_BINS],
                    pending_mel: Vec::new(),
                    latest_mel: Vec::new(),
                    latest_dmfcc: [0.0; 13],
                    device_name: opened.device_name,
                    active: true,
                    last_error: None,
                    shutdown,
                    thread_handle: Some(thread_handle),
                    parked_analysis: None,
                    callback_count: opened.callback_count,
                    started_at: Instant::now(),
                    capture_failed: opened.capture_failed,
                    silence_delivers_data: opened.silence_delivers_data,
                    _capture: Some(opened.backend),
                    using_native_backend: opened.using_native_backend,
                    cached_devices: Arc::new(Mutex::new(Vec::new())),
                    scan_in_flight: Arc::new(AtomicBool::new(false)),
                    last_scan: Instant::now()
                        .checked_sub(Duration::from_mins(1))
                        .expect("60s subtraction from now cannot underflow"),
                    recording_ring,
                    recording_rate,
                    sample_rate: sample_rate as u32,
                    band_scale,
                    tuning,
                    tempo,
                    input,
                    meter: MeterState::default(),
                    tap_times: Vec::new(),
                    beat_counter,
                    beats_seen: 0,
                    downbeat_counter,
                    downbeats_seen: 0,
                    drop_counter,
                    drops_seen: 0,
                    last_frame_at: Instant::now(),
                    last_poll_at: Instant::now(),
                    last_cb_count: 0,
                    cb_changed_at: Instant::now(),
                    stall_reported: false,
                    reconnect: reconnect::ReconnectState::new(true),
                    pending_open: None,
                    reopen_target: None,
                    #[cfg(target_os = "linux")]
                    default_sink: Arc::new(Mutex::new(None)),
                    #[cfg(target_os = "linux")]
                    sink_poll_in_flight: Arc::new(AtomicBool::new(false)),
                    // Backdated like `last_scan`, so the first `poll_health` seeds the cache
                    // rather than waiting out an interval first.
                    #[cfg(target_os = "linux")]
                    last_sink_poll: Instant::now()
                        .checked_sub(Duration::from_mins(1))
                        .expect("60s subtraction from now cannot underflow"),
                })
            }
            Err(e) => Ok(Self::unavailable(
                e,
                requested,
                band_scale,
                tuning,
                tempo,
                input,
                recording_ring,
                recording_rate,
                carried,
            )),
        }
    }

    /// The inactive system a failed open leaves behind: no device and no analysis thread,
    /// with `error` as the reason. Shared by `from_opened`'s error path and by `adopt` when
    /// the new analysis thread cannot be spawned.
    fn unavailable(
        error: String,
        requested: Option<&str>,
        band_scale: BandScale,
        tuning: Arc<Mutex<StructureConfig>>,
        tempo: Arc<Mutex<TempoControl>>,
        input: Arc<InputLevel>,
        recording_ring: Arc<RingBuffer>,
        recording_rate: Option<u32>,
        parked_analysis: Option<CarriedAnalysis>,
    ) -> Self {
        log::warn!("Audio capture unavailable: {error}");
        // No thread will ever send, so the sender is dropped unused.
        let (_, rx) = crate::inbound::bounded::<AudioFrame>(4);
        Self {
            receiver: rx,
            latest: None,
            // No device: no frames will arrive, so this only ever serves the
            // fallback path. Matches the `sample_rate` default below.
            interp: FeatureInterpolator::new(44100),
            latest_spectrum: vec![0.0; analyzer::SPECTRUM_BINS],
            pending_mel: Vec::new(),
            latest_mel: Vec::new(),
            latest_dmfcc: [0.0; 13],
            device_name: requested.unwrap_or("Default").to_string(),
            active: false,
            last_error: Some(error),
            shutdown: Arc::new(AtomicBool::new(false)),
            thread_handle: None,
            parked_analysis,
            callback_count: Arc::new(AtomicU64::new(0)),
            started_at: Instant::now(),
            capture_failed: Arc::new(AtomicBool::new(false)),
            // Nothing is open, so nothing can freeze; `poll_health` gates the whole
            // watchdog on `active` anyway.
            silence_delivers_data: false,
            _capture: None,
            using_native_backend: false,
            cached_devices: Arc::new(Mutex::new(Vec::new())),
            scan_in_flight: Arc::new(AtomicBool::new(false)),
            last_scan: Instant::now()
                .checked_sub(Duration::from_mins(1))
                .expect("60s subtraction from now cannot underflow"),
            recording_ring,
            recording_rate: recording_rate.unwrap_or(44100),
            sample_rate: 44100,
            band_scale,
            tuning,
            tempo,
            input,
            meter: MeterState::default(),
            tap_times: Vec::new(),
            beat_counter: Arc::new(AtomicU32::new(0)),
            beats_seen: 0,
            downbeat_counter: Arc::new(AtomicU32::new(0)),
            downbeats_seen: 0,
            drop_counter: Arc::new(AtomicU32::new(0)),
            drops_seen: 0,
            last_frame_at: Instant::now(),
            last_poll_at: Instant::now(),
            last_cb_count: 0,
            cb_changed_at: Instant::now(),
            stall_reported: false,
            reconnect: reconnect::ReconnectState::new(true),
            pending_open: None,
            reopen_target: None,
            #[cfg(target_os = "linux")]
            default_sink: Arc::new(Mutex::new(None)),
            #[cfg(target_os = "linux")]
            sink_poll_in_flight: Arc::new(AtomicBool::new(false)),
            #[cfg(target_os = "linux")]
            last_sink_poll: Instant::now()
                .checked_sub(Duration::from_mins(1))
                .expect("60s subtraction from now cannot underflow"),
        }
    }

    /// Switch to a different audio device at runtime (user-initiated).
    pub fn switch_device(&mut self, device_name: Option<&str>) {
        // A9 (#1460): a manual pick supersedes any reconnect episode — drop the receiver to
        // orphan an in-flight worker (its send then fails harmlessly, and it drops the
        // backend it opened on its own thread), and forget the backoff.
        self.pending_open = None;
        self.reopen_target = None;
        self.adopt(device_name, open_backend(device_name), Teardown::Blocking);
        self.reconnect.reset();
    }

    /// Replace the live capture pipeline with `opened`, disposing of the old one per
    /// `teardown` (A9 #1460). Everything below the teardown block is the pre-A9
    /// `switch_device` body.
    fn adopt(
        &mut self,
        requested: Option<&str>,
        opened: Result<OpenedBackend, String>,
        teardown: Teardown,
    ) {
        // Signal the old audio thread to stop
        self.shutdown.store(true, Ordering::Release);

        // The analysis thread only ever polls this flag and sleeps 10ms — it never blocks on
        // the device — so joining it is bounded even mid-stall, and only `_capture` can hang.
        // Joining it *here* is load-bearing for `recording_ring` below: `RingBuffer::push` is
        // single-producer, so the old thread must be gone before the new one can share it.
        // GH #68: the thread hands its carried detectors back for the next one. With no thread
        // (the "no device" state) the ones parked by the last thread are still waiting.
        let carried = match self.thread_handle.take() {
            Some(handle) => handle.join().ok(),
            None => self.parked_analysis.take(),
        };

        // Drop old capture backend before creating new one
        let old_capture = self._capture.take();
        match teardown {
            Teardown::Blocking => drop(old_capture),
            Teardown::Reap => reconnect::reap("fosfora-audio-reaper", old_capture),
        }

        // Create new system and swap all fields (mem::replace avoids move-out-of-Drop).
        // Preserve the current band scale (A1 #1452), the A18 tuning Arc (#1510) and the A7
        // tempo control (#1458) across the switch — passing the same Arcs keeps user tuning
        // live (the fresh audio thread receives a clone of each), so `self.tuning` and
        // `self.tempo` are deliberately left unswapped below. Same for `recording_ring`
        // (A9 #1460): an in-progress recording holds a clone, so handing the fresh thread a
        // new ring would leave that recording's writer draining one nobody writes to.
        // A recording in progress holds the only other clone of `recording_ring` (its writer
        // thread's; the old analysis thread's went with the join above). Its encoder was told
        // the rate at start, so keep the ring at that rate and have the new thread resample
        // into it. With no other holder, the ring follows the new device (#79).
        let recording_rate =
            (Arc::strong_count(&self.recording_ring) > 1).then_some(self.recording_rate);
        let mut new = match Self::from_opened(
            opened,
            requested,
            self.band_scale,
            self.tuning.clone(),
            self.tempo.clone(),
            self.input.clone(),
            self.recording_ring.clone(),
            recording_rate,
            carried,
        ) {
            Ok(new) => new,
            // The old pipeline is already gone, so there is nothing to fall back to: park in
            // the same "no device" state a failed open leaves, with the reason shown. The
            // carried detectors went into the thread that never started.
            Err(e) => Self::unavailable(
                e.to_string(),
                requested,
                self.band_scale,
                self.tuning.clone(),
                self.tempo.clone(),
                self.input.clone(),
                self.recording_ring.clone(),
                recording_rate,
                None,
            ),
        };
        self.receiver = std::mem::replace(&mut new.receiver, crossbeam_channel::bounded(1).1);
        self.latest = None;
        self.parked_analysis = new.parked_analysis.take();
        // A8 (#1459): a device at another rate restarts `samples_consumed` at 0, so the next
        // frame's timestamp jumps *backwards* by the whole session length, and at the same
        // rate (GH #68) the clock goes on but the audio has a hole in it. Drop the
        // interpolation state so the playhead re-seeds from the new frames instead of
        // slewing across that gap. (`push` also guards this, but the device may also have
        // changed sample rate — so rebuild rather than just reset.)
        self.interp = FeatureInterpolator::new(decimate::analysis_rate(new.sample_rate));
        self.latest_spectrum = std::mem::take(&mut new.latest_spectrum);
        self.pending_mel.clear();
        self.latest_mel.clear();
        self.latest_dmfcc = [0.0; 13];
        self.device_name = std::mem::take(&mut new.device_name);
        self.active = new.active;
        self.last_error = new.last_error.take();
        self.shutdown = std::mem::replace(&mut new.shutdown, Arc::new(AtomicBool::new(true)));
        self.thread_handle = new.thread_handle.take();
        self.callback_count =
            std::mem::replace(&mut new.callback_count, Arc::new(AtomicU64::new(0)));
        self.started_at = new.started_at;
        self._capture = new._capture.take();
        self.using_native_backend = new.using_native_backend;
        self.capture_failed =
            std::mem::replace(&mut new.capture_failed, Arc::new(AtomicBool::new(false)));
        self.silence_delivers_data = new.silence_delivers_data;
        // `recording_ring` is deliberately NOT swapped (A9 #1460) — `from_opened` was handed
        // ours, so the new audio thread already writes to the same ring an in-progress
        // recording is draining.
        self.sample_rate = new.sample_rate;
        self.recording_rate = new.recording_rate;
        self.beat_counter = std::mem::replace(&mut new.beat_counter, Arc::new(AtomicU32::new(0)));
        self.beats_seen = self.beat_counter.load(Ordering::Relaxed);
        self.downbeat_counter =
            std::mem::replace(&mut new.downbeat_counter, Arc::new(AtomicU32::new(0)));
        self.downbeats_seen = self.downbeat_counter.load(Ordering::Relaxed);
        self.drop_counter = std::mem::replace(&mut new.drop_counter, Arc::new(AtomicU32::new(0)));
        self.drops_seen = self.drop_counter.load(Ordering::Relaxed);
        // Reset stale-feature decay and watchdog state for the fresh backend.
        self.last_frame_at = Instant::now();
        self.last_poll_at = Instant::now();
        self.last_cb_count = 0;
        self.cb_changed_at = Instant::now();
        self.stall_reported = false;
        // Keep existing cached_devices/scan_in_flight/last_scan — no need to re-scan on switch
        // A9b's default_sink/sink_poll_in_flight/last_sink_poll (#1617) are unswapped for the
        // same reason, and one more: the cached sink is what *triggered* this adopt, so keeping
        // it is what stops the fresh `device_name` re-firing against a stale `None`.
        // `self.reconnect` is likewise deliberately unswapped (A9 #1460): an episode spans the
        // backends it cycles through, so `new`'s fresh state must not clobber the live one.
        // `new` is dropped here — its Drop is a no-op since thread_handle is None and shutdown is true
    }

    /// Set the input trim in dB (#84), clamped to
    /// [`TRIM_MIN_DB`](input_level::TRIM_MIN_DB)..[`TRIM_MAX_DB`](input_level::TRIM_MAX_DB).
    /// Takes effect on the next capture read; survives a device switch.
    pub fn set_input_trim_db(&self, db: f32) {
        self.input.set_trim_db(db);
    }

    pub fn input_trim_db(&self) -> f32 {
        self.input.trim_db()
    }

    /// The input meter (#84). Call once per UI frame: it drains the peak the audio thread
    /// has collected since the previous call.
    pub fn input_meter(&mut self) -> InputMeter {
        let now = Instant::now();
        let raw = self.input.take_peak();
        let clips = self.input.clips();
        // Not drawn for a while (the page was closed): what accumulated meanwhile is old news,
        // so start fresh rather than flash a peak or a clip from minutes ago.
        if self
            .meter
            .at
            .is_none_or(|at| now.duration_since(at) > METER_STALE)
        {
            self.meter = MeterState {
                clips_seen: clips,
                at: Some(now),
                ..MeterState::default()
            };
            return InputMeter {
                peak_dbfs: METER_FLOOR_DB,
                clipping: false,
                clips,
            };
        }
        let raw_db = if raw > 0.0 {
            (20.0 * raw.log10()).max(METER_FLOOR_DB)
        } else {
            METER_FLOOR_DB
        };
        let dt = self
            .meter
            .at
            .map_or(0.0, |at| now.duration_since(at).as_secs_f32());
        let held = self
            .meter
            .peak_db
            .map_or(METER_FLOOR_DB, |p| p - METER_FALL_DB_PER_SEC * dt);
        let peak_db = raw_db.max(held).max(METER_FLOOR_DB);
        self.meter.peak_db = Some(peak_db);
        self.meter.at = Some(now);

        if clips > self.meter.clips_seen {
            self.meter.clips_seen = clips;
            self.meter.clip_at = Some(now);
        }
        InputMeter {
            peak_dbfs: peak_db,
            clipping: self
                .meter
                .clip_at
                .is_some_and(|at| now.duration_since(at) < CLIP_HOLD),
            clips,
        }
    }

    /// The rate the analysis chain runs at: the device rate, halved while above 88.2 kHz
    /// (#53). Hops, and so frame timestamps, run on this clock.
    pub fn analysis_rate(&self) -> u32 {
        decimate::analysis_rate(self.sample_rate)
    }

    /// Shared, live-tunable A18 structure-detection thresholds (#1510). The audio panel locks
    /// and writes this directly; the audio thread snapshots it once per hop. No pipeline
    /// rebuild, and it survives a device switch (the same Arc is threaded through).
    pub fn tuning(&self) -> &Arc<Mutex<StructureConfig>> {
        &self.tuning
    }

    /// Shared tempo prior + command mailbox (A7 #1458). The audio panel locks and writes the
    /// config directly; the audio thread snapshots it once per hop. Survives a device switch.
    pub fn tempo(&self) -> &Arc<Mutex<TempoControl>> {
        &self.tempo
    }

    /// Queue a one-shot tempo override (A7 #1458) for the audio thread — the half/double and
    /// tap-tempo controls, reachable from the UI and from MIDI/OSC triggers.
    pub fn send_tempo_command(&self, cmd: TempoCommand) {
        self.tempo
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(cmd);
    }

    /// Register one beat tap (A7 #1458), sending the averaged tempo to the detector once
    /// enough taps have landed. Owned here so the panel's Tap button and the MIDI/OSC tap
    /// trigger feed a single sequence — tapping across both still averages correctly.
    /// Averaging on this side keeps wall-clock tap times out of the audio thread's sample
    /// clock; only the resulting BPM crosses over.
    pub fn tap_tempo(&mut self) {
        let now = Instant::now();
        if self
            .tap_times
            .last()
            .is_some_and(|&t| now.duration_since(t).as_secs_f64() > TAP_RESET_SECS)
        {
            self.tap_times.clear();
        }
        self.tap_times.push(now);
        if self.tap_times.len() > TAP_WINDOW {
            let excess = self.tap_times.len() - TAP_WINDOW;
            self.tap_times.drain(..excess);
        }
        if self.tap_times.len() >= TAP_MIN_TAPS {
            let span = now.duration_since(self.tap_times[0]).as_secs_f64();
            let mean_interval = span / (self.tap_times.len() - 1) as f64;
            if mean_interval > 0.0 {
                self.send_tempo_command(TempoCommand::Tap(60.0 / mean_interval));
            }
        }
    }

    /// Change the band scaling (A1 #1452) at runtime. Rebuilds the capture pipeline (a brief
    /// re-open, like a device switch) so the audio-thread analyzer picks up the new scale.
    pub fn set_band_scale(&mut self, band_scale: BandScale) {
        if self.band_scale == band_scale {
            return;
        }
        self.band_scale = band_scale;
        // `switch_device` carries `self.band_scale` into the new pipeline.
        let device = self.current_target();
        self.switch_device(device.as_deref());
    }

    /// How to reopen whatever we are listening to now: `None` for the native loopback backend
    /// (which `open_backend` only tries when no device is named), else the cpal device name.
    fn current_target(&self) -> Option<String> {
        if self.using_native_backend {
            None
        } else {
            Some(self.device_name.clone())
        }
    }

    /// Return cached input device list. Triggers a background rescan every 5 seconds
    /// so device enumeration never blocks the UI thread.
    pub fn list_devices(&mut self) -> Vec<String> {
        if self.last_scan.elapsed() > Duration::from_secs(5)
            && !self.scan_in_flight.swap(true, Ordering::AcqRel)
        {
            let cache = self.cached_devices.clone();
            let flag = self.scan_in_flight.clone();
            thread::Builder::new()
                .name("fosfora-devscan".into())
                .spawn(move || {
                    // Pre-load libjack and install null error handlers before cpal touches ALSA
                    capture::suppress_jack_errors();
                    let devs = AudioCapture::list_devices();
                    // Recover from poisoned mutex — device list is non-critical UI data.
                    *cache.lock().unwrap_or_else(|e| e.into_inner()) = devs;
                    flag.store(false, Ordering::Release);
                })
                .ok();
            self.last_scan = Instant::now();
        }
        self.cached_devices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Drain the channel and return the features at the render playhead.
    ///
    /// A8 (#1459): analysis runs at a fixed 86.1 Hz hop while the render loop may poll at
    /// 144 Hz, so rather than repeat the newest frame this interpolates the two frames
    /// bracketing a playhead held [`TARGET_DELAY_HOPS`] behind the audio clock, per each
    /// slot's [`schema::InterpPolicy`], and advances `beat_phase` — and `bar_phase` (A8b,
    /// #1554) — locally. `dt` is the render frame time.
    pub fn latest_features(&mut self, dt: f32) -> Option<AudioFeatures> {
        let now = Instant::now();
        let poll_dt = now.duration_since(self.last_poll_at).as_secs_f32();
        self.last_poll_at = now;

        let mut got_frame = false;
        while let Ok(frame) = self.receiver.try_recv() {
            self.latest = Some(frame.features);
            self.interp.push(
                frame.timestamp,
                &frame.features,
                frame.phase_frozen,
                frame.bar_duration,
            );
            // Keep the newest spectrum; accumulate every mel column so the spectrogram
            // scrolls smoothly even when several audio frames arrive between polls.
            self.latest_spectrum.clear();
            self.latest_spectrum.extend_from_slice(&frame.spectrum);
            // Keep the newest mel column for the binding bus (A1b, #1512) before pushing
            // it onto the drain-once texture queue.
            self.latest_mel.clear();
            self.latest_mel.extend_from_slice(&frame.mel);
            // A16 (#1467): newest delta-MFCC slopes for the `audio.dmfcc.N` binding sources.
            self.latest_dmfcc = frame.dmfcc;
            self.pending_mel.push(frame.mel);
            got_frame = true;
        }

        if got_frame {
            self.last_frame_at = now;
        } else if self.last_frame_at.elapsed() > Duration::from_millis(250) {
            // No frames for a while (device stalled or removed): decay the held
            // features toward silence instead of freezing on the last loud frame.
            // Compounds per poll, so visuals settle to zero in roughly a second.
            if let Some(ref mut latest) = self.latest {
                let k = (-poll_dt / 0.3).exp();
                decay_features(latest, k);
            }
            // A8: the decay above mutates `self.latest`, which the interpolator does not
            // read — leaving its ring live here would keep serving the last *undecayed*
            // frame and silently defeat the decay, freezing visuals loud on a dead device.
            // Resetting drops us onto the `self.latest` fallback path; the ring refills
            // ~23 ms after the device recovers.
            self.interp.reset();
        }

        // Health check: detect stalled audio callbacks
        if self.active
            && self.last_error.is_none()
            && self.callback_count.load(Ordering::Relaxed) == 0
            && self.started_at.elapsed() > Duration::from_secs(5)
        {
            let msg = "Device opened but no audio data received — check audio routing";
            log::warn!("{msg}");
            self.last_error = Some(msg.to_string());
        }

        // A8 (#1459): blend the two frames bracketing the render playhead and advance
        // `beat_phase` (and `bar_phase`, A8b #1554) locally, falling back to the newest held
        // frame when the ring can't bracket it (startup, stall, device switch) — the pre-A8
        // behaviour.
        let interpolated = self.interp.sample(dt, self.latest.as_ref());

        // Beat pulses are 1-frame events that the drain-to-newest loop above (and
        // the channel's drop-on-full policy) can lose. The audio thread counts
        // beats in an atomic, so derive `beat` from the counter instead of the
        // channel's field: any advance since the last poll means a beat fired.
        // Runs last so it always wins over the interpolated slots.
        let beats_now = self.beat_counter.load(Ordering::Relaxed);
        let downbeats_now = self.downbeat_counter.load(Ordering::Relaxed);
        let drops_now = self.drop_counter.load(Ordering::Relaxed);
        let result = interpolated.map(|mut features| {
            features.beat = if beats_now == self.beats_seen {
                0.0
            } else {
                1.0
            };
            // Same latch for the A12 downbeat trigger (#1463).
            features.downbeat = if downbeats_now == self.downbeats_seen {
                0.0
            } else {
                1.0
            };
            // Same latch for the A18 drop trigger (#1469).
            features.drop = if drops_now == self.drops_seen {
                0.0
            } else {
                1.0
            };
            features
        });
        self.beats_seen = beats_now;
        self.downbeats_seen = downbeats_now;
        self.drops_seen = drops_now;

        result
    }

    /// Newest log-frequency magnitude spectrum (A17 `audio_spectrum`, #1468), 0..1 per
    /// bin. Call after `latest_features` each frame; returns zeros until the first frame
    /// arrives. Length is [`analyzer::SPECTRUM_BINS`].
    pub fn latest_spectrum(&self) -> &[f32] {
        &self.latest_spectrum
    }

    /// Newest mel-spectrogram column (A1b `audio.mel.N` binding sources, #1512), 0..1 per
    /// band. Call after `latest_features` each frame; empty until the first frame arrives.
    /// Length is [`analyzer::SPECTROGRAM_MELS`]. Unlike `take_mel_columns`, this does not
    /// drain — the render thread's spectrogram-texture path is unaffected.
    pub fn latest_mel(&self) -> &[f32] {
        &self.latest_mel
    }

    /// Running totals of the beat / downbeat / drop pulses (#1976), for consumers that cannot
    /// poll every frame — see [`PulseCounts`].
    ///
    /// Reads the atomics directly and does **not** touch the `*_seen` latch, so this is
    /// independent of [`Self::latest_features`]: calling it neither consumes a pulse nor
    /// depends on the order of the two calls.
    pub fn pulse_counts(&self) -> PulseCounts {
        PulseCounts {
            beat: self.beat_counter.load(Ordering::Relaxed),
            downbeat: self.downbeat_counter.load(Ordering::Relaxed),
            drop: self.drop_counter.load(Ordering::Relaxed),
        }
    }

    /// The raw analysis-rate frame stream, for the headless Signal loop — which
    /// must be the SOLE consumer: crossbeam receivers share one queue, so cloning
    /// this while the render thread drains `latest_features` would split the
    /// stream between them, each seeing only some frames.
    pub fn frame_receiver(&self) -> Receiver<AudioFrame> {
        self.receiver.clone()
    }

    /// Newest delta-MFCC slopes (A16 `audio.dmfcc.N` binding sources, #1467), 13 coefficients.
    /// Call after `latest_features` each frame; zeros until the first frame arrives. Bindings-only
    /// (not part of the `AudioFeatures` ABI).
    pub fn latest_dmfcc(&self) -> &[f32; 13] {
        &self.latest_dmfcc
    }

    /// Take the mel-spectrogram columns accumulated since the last call (oldest first),
    /// leaving the pending buffer empty (A17 `audio_spectrogram`, #1468). The render
    /// thread scrolls these into the spectrogram texture.
    pub fn take_mel_columns(&mut self) -> Vec<[f32; analyzer::SPECTROGRAM_MELS]> {
        std::mem::take(&mut self.pending_mel)
    }

    /// Turn auto-reconnect on or off (A9 #1460). Off abandons any episode in flight.
    pub fn set_auto_reconnect(&mut self, enabled: bool) {
        self.reconnect.set_enabled(enabled);
    }

    /// What the status bar's AUD dot should show (A9 #1460).
    pub fn indicator(&self) -> AudioIndicator {
        if self.reconnect.is_reconnecting() {
            AudioIndicator::Reconnecting {
                attempt: self.reconnect.attempt(),
            }
        } else if !self.active || self.reconnect.is_exhausted() {
            AudioIndicator::Failed
        } else if self.stall_reported {
            AudioIndicator::Quiet
        } else {
            AudioIndicator::Live
        }
    }

    /// Reap the current backend and start a reopen of the same source on a worker thread
    /// (A9 #1460).
    ///
    /// `open_backend` must not run on the render thread: on Linux it forks a `pactl`
    /// subprocess and makes two blocking PulseAudio server round-trips, and a dead server —
    /// the likeliest cause of the stall we are answering — bounds neither. Running it inline
    /// would put an unbounded wait back on the render thread and undo the reaper.
    fn start_reopen(&mut self) {
        let target = self.current_target();
        self.reopen_target = target.clone();

        // Reap first: it releases the device before the reopen (an exclusive ALSA device will
        // not open twice) and stops the stalled thread fighting for the source. Adopting the
        // `Err` shell parks us in the existing "no device" state, whose stale-feature decay in
        // `latest_features` already carries the visuals gracefully across the gap.
        self.adopt(
            target.as_deref(),
            Err("Reconnecting…".to_string()),
            Teardown::Reap,
        );

        let (tx, rx) = crossbeam_channel::bounded(1);
        self.pending_open = Some(rx);
        thread::Builder::new()
            .name("fosfora-audio-reopen".into())
            .spawn(move || {
                let _ = tx.send(open_backend(target.as_deref()));
            })
            // Spawn failure drops `tx`, so `rx` disconnects and `poll_health` fails the
            // attempt on its next tick — no special case needed.
            .ok();
    }

    /// A9b (#1617): notice that the PulseAudio/PipeWire default sink changed, and follow it.
    ///
    /// This is not a stall and not a death, so the watchdog in `poll_health` structurally
    /// cannot see it: PipeWire silently *migrates* a `pa_simple` stream to the new default's
    /// monitor, so reads keep flowing at 43/s and `callback_count` keeps advancing while we
    /// capture the wrong device (finding #1614, runtime-verified). The sink name is the only
    /// signal there is, so poll it.
    ///
    /// Reopening needs no new machinery: `current_target` returns `None` on this backend, so
    /// `start_reopen` re-runs `find_monitor_source` and lands on whatever is default *now*.
    ///
    /// Gated on `using_native_backend` for two independent reasons: `device_name` only holds a
    /// PA monitor source on that path (it is a cpal device name otherwise, so the comparison
    /// would be nonsense), and a user who explicitly picked a device did not ask to follow the
    /// system default. Reuses the `auto_reconnect` setting rather than adding a knob — picking
    /// the native backend already means "capture whatever my system is playing", and following
    /// the default sink is that choice's literal meaning.
    ///
    /// The poll runs on a worker because `pactl` is a subprocess fork; this only ever reads the
    /// cached answer. Polling is the cheap half of #1617 — the event-driven version wants
    /// `pa_context_subscribe` on `PA_SUBSCRIPTION_MASK_SERVER`, which needs ~12 more dlopen'd
    /// symbols from the async API that this simple-API backend does not bind.
    #[cfg(target_os = "linux")]
    fn poll_default_sink(&mut self) -> Option<String> {
        if !self.using_native_backend
            || !self.reconnect.is_enabled()
            || self.reconnect.is_reconnecting()
            || self.pending_open.is_some()
        {
            return None;
        }

        if self.last_sink_poll.elapsed() > SINK_POLL_INTERVAL
            && !self.sink_poll_in_flight.swap(true, Ordering::AcqRel)
        {
            let cell = self.default_sink.clone();
            let flag = self.sink_poll_in_flight.clone();
            thread::Builder::new()
                .name("fosfora-sinkpoll".into())
                .spawn(move || {
                    let found = pulse_capture::find_monitor_source();
                    // Recover from a poisoned mutex like `list_devices` does — a sink name is
                    // non-critical, and a panic here must not take the watchdog down with it.
                    *cell.lock().unwrap_or_else(|e| e.into_inner()) = found;
                    flag.store(false, Ordering::Release);
                })
                .ok();
            self.last_sink_poll = Instant::now();
        }

        let current = self
            .default_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()?;
        if current == self.device_name {
            return None;
        }

        log::info!(
            "Default sink changed: {} -> {current} — following",
            self.device_name
        );
        self.reconnect.note_reopen_started();
        self.start_reopen();
        Some(format!("Audio output changed — following to {current}"))
    }

    /// Non-Linux: no `pactl`, and WASAPI's equivalent is a follow-up (finding #1616).
    #[cfg(not(target_os = "linux"))]
    fn poll_default_sink(&mut self) -> Option<String> {
        None
    }

    /// Land a completed reopen, if one is in flight. Returns a message for the status toast.
    fn poll_pending_open(&mut self) -> Option<String> {
        let rx = self.pending_open.as_ref()?;
        match rx.try_recv() {
            Ok(result) => {
                self.pending_open = None;
                let opened = result.is_ok();
                let target = self.reopen_target.take();
                // Nothing to tear down — `start_reopen` already reaped it and adopted the
                // `Err` shell, so this join is over a `None` handle.
                self.adopt(target.as_deref(), result, Teardown::Blocking);
                self.reconnect.note_attempt(Instant::now(), opened);
                opened.then(|| format!("Audio reconnected: {}", self.device_name))
            }
            Err(crossbeam_channel::TryRecvError::Empty) => None,
            Err(crossbeam_channel::TryRecvError::Disconnected) => {
                // The worker never ran, or died before sending.
                self.pending_open = None;
                self.reopen_target = None;
                self.reconnect.note_attempt(Instant::now(), false);
                None
            }
        }
    }

    /// Watchdog: detect a capture backend that died or stalled mid-session and, when
    /// auto-reconnect is on (A9 #1460), reap it off-thread and reopen. Returns a one-shot
    /// message for the status toast.
    ///
    /// The trigger is a *positive* death signal (`capture_failed`) rather than a frozen
    /// callback count, because a freeze is ambiguous on both loopback backends: WASAPI
    /// delivers no packets while nothing plays, and a PulseAudio monitor of a suspended sink
    /// stops delivering. Only cpal, whose callbacks run on the device clock and deliver zeros
    /// through silence, may reconnect on a freeze alone — see `silence_delivers_data`.
    ///
    /// The 5-second startup check in `latest_features()` covers devices that never delivered.
    pub fn poll_health(&mut self) -> Option<String> {
        // Land any completed reopen first, so this frame's state machine sees the result.
        if let Some(msg) = self.poll_pending_open() {
            log::info!("{msg}");
            return Some(msg);
        }

        // A9b (#1617) must run *before* the healthy-path return below, not after: a migrated
        // stream keeps delivering (finding #1614), so a default-sink change only ever reaches
        // this function with `callback_count` advancing — i.e. down the one path that returns
        // early. Placing it after would make it dead code in exactly the case it exists for.
        if let Some(msg) = self.poll_default_sink() {
            self.last_error = Some(msg.clone());
            return Some(msg);
        }

        let cb = self.callback_count.load(Ordering::Relaxed);
        if cb != self.last_cb_count {
            self.last_cb_count = cb;
            self.cb_changed_at = Instant::now();
            self.stall_reported = false;
            self.reconnect.note_healthy();
            return None;
        }

        // Only trip once callbacks have flowed at least once and then stalled.
        let frozen = self.active && cb > 0 && self.cb_changed_at.elapsed() > STALL_TIMEOUT;
        let health = reconnect::Health {
            died: self.active && self.capture_failed.load(Ordering::Relaxed),
            frozen,
            any_callbacks: cb > 0,
            silence_delivers_data: self.silence_delivers_data,
        };

        let action = self.reconnect.poll(Instant::now(), health);
        let msg = match action {
            reconnect::ReconnectAction::Reopen { attempt } => {
                self.start_reopen();
                Some(format!(
                    "Audio device lost — reconnecting ({attempt}/{})…",
                    reconnect::MAX_ATTEMPTS
                ))
            }
            reconnect::ReconnectAction::GiveUp => Some(format!(
                "Audio reconnect failed after {} attempts (Settings → Audio)",
                reconnect::MAX_ATTEMPTS
            )),
            reconnect::ReconnectAction::Idle => None,
        };
        if let Some(msg) = msg {
            log::warn!("{msg}");
            self.last_error = Some(msg.clone());
            return Some(msg);
        }

        // Detection-only fallback: the stalls we deliberately do not act on — a quiet loopback
        // backend, or auto-reconnect turned off. Neutral wording because on those backends
        // this really may just be silence.
        if frozen && !self.stall_reported {
            self.stall_reported = true;
            let msg =
                "No audio data for 10s — device may be idle or disconnected (Settings → Audio)";
            self.last_error = Some(msg.to_string());
            log::warn!("{msg}");
            return Some(msg.to_string());
        }
        None
    }
}

/// Exponentially decay all features by `k`, per each feature's
/// [`DecayPolicy`](schema::DecayPolicy): energy levels scale toward silence,
/// `bpm` holds its last value (a tempo estimate, not a level), and `beat` is
/// forced to 0 so a stalled device can never hold a beat pulse high.
fn decay_features(features: &mut AudioFeatures, k: f32) {
    use schema::DecayPolicy;
    for (i, v) in features.as_slice_mut().iter_mut().enumerate() {
        match schema::FEATURES[i].decay {
            DecayPolicy::Scale => *v *= k,
            DecayPolicy::Hold => {}
            DecayPolicy::ForceZero => *v = 0.0,
        }
    }
}

impl Drop for AudioSystem {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(handle) = self.thread_handle.take() {
            let _ = handle.join();
        }
        // A9 (#1460): reap rather than drop the backend here. Dropping it joins the capture
        // thread, which during a stall may be blocked in a timeout-less read — that used to
        // hang the whole process on quit. The reaper is detached, so the process exits and the
        // OS reclaims the thread.
        if let Some(capture) = self._capture.take() {
            reconnect::reap("fosfora-audio-reaper", capture);
        }
    }
}

/// A5 (#1456): fixed analysis hop. The audio thread accumulates capture reads into a FIFO
/// and runs one analyze/beat/… frame per exactly this many samples, so spectral-flux and
/// onset amplitudes, the tempo frame rate (`sr / ANALYSIS_HOP`), and A18's decimation no
/// longer drift with scheduler jitter or read-burst size. 512 @ 44.1 kHz ≈ 11.6 ms/frame
/// (87.5% overlap of the 4096-sample analysis window).
pub const ANALYSIS_HOP: usize = 512;

/// Hop rate the analysis chain's frame-counted windows and per-hop decays were tuned at:
/// 44.1 kHz / [`ANALYSIS_HOP`] ≈ 86.1 Hz. At 48 kHz hops come ~9% faster, so a constant
/// counted in hops would shrink by 9% in seconds; [`rescale_hops`] and [`rescale_decay`]
/// carry each one to the running rate instead (#53).
pub const REFERENCE_HOP_RATE: f32 = 44_100.0 / ANALYSIS_HOP as f32;

/// Hops per second at `sample_rate`.
pub fn hop_rate(sample_rate: f32) -> f32 {
    sample_rate / ANALYSIS_HOP as f32
}

/// A window of `hops` tuned at [`REFERENCE_HOP_RATE`], resized to span the same time at
/// `hop_rate`. Exact at the reference rate; never less than one hop.
pub fn rescale_hops(hops: usize, hop_rate: f32) -> usize {
    ((hops as f32 * hop_rate / REFERENCE_HOP_RATE).round() as usize).max(1)
}

/// A per-hop decay factor tuned at [`REFERENCE_HOP_RATE`], adjusted to keep the same time
/// constant at `hop_rate`. Exact at the reference rate. For an EMA rate `a`, rescale `1 - a`.
pub fn rescale_decay(decay: f32, hop_rate: f32) -> f32 {
    decay.powf(REFERENCE_HOP_RATE / hop_rate)
}

/// Tap tempo (A7 #1458). A gap longer than this means the user stopped and started over,
/// so the sequence resets; `TAP_WINDOW` taps are averaged and `TAP_MIN_TAPS` (2 intervals)
/// are needed before a tempo is inferred at all.
const TAP_RESET_SECS: f64 = 3.0;
const TAP_WINDOW: usize = 4;
const TAP_MIN_TAPS: usize = 3;

/// Lock `m` only if that needs no wait: `None` while another thread holds it. Poison is
/// ignored, as at every other lock site on this config. The analysis thread uses this so a
/// UI panel holding the lock while it draws never stalls a hop (#77).
fn try_lock_now<T>(m: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match m.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

fn audio_thread(
    ring: Arc<RingBuffer>,
    sample_rate: f32,
    tx: DropOldestSender<AudioFrame>,
    shutdown: Arc<AtomicBool>,
    recording_ring: Arc<RingBuffer>,
    recording_rate: u32,
    beat_counter: Arc<AtomicU32>,
    downbeat_counter: Arc<AtomicU32>,
    drop_counter: Arc<AtomicU32>,
    band_scale: BandScale,
    tuning: Arc<Mutex<StructureConfig>>,
    tempo: Arc<Mutex<TempoControl>>,
    input: Arc<InputLevel>,
    carried: Option<CarriedAnalysis>,
) -> CarriedAnalysis {
    // Every stateful detector, in the one order that is correct (see `hop.rs`). The ring,
    // the recording mirror, the shared-config locks and the channel stay here.
    // #77: the latest snapshots of the shared config. Refreshed each hop when the lock is
    // free; while the UI holds it (it does for a whole panel draw) the hop reuses these
    // rather than waiting on the render thread.
    let (mut tempo_cfg, mut sync_offset_ms) = {
        let t = tempo.lock().unwrap_or_else(|e| e.into_inner());
        (t.config, t.sync_offset_ms())
    };
    // #80: hop outputs held back by a negative sync offset (a pass-through at 0 or above).
    let mut delay = sync_delay::OutputDelay::new();
    let mut struct_cfg = *tuning.lock().unwrap_or_else(|e| e.into_inner());
    // #53: above 88.2 kHz the input is halved down to 44.1–88.2 kHz before analysis, so every
    // stage below runs at a rate it was tuned for. The recording mirror keeps the device rate.
    let mut decimator = decimate::StereoDecimator::new(sample_rate as u32);
    let mut decimated: Vec<f32> = Vec::new();
    let analysis_rate = decimate::analysis_rate(sample_rate as u32) as f32;
    if decimator.is_active() {
        log::info!(
            "Analysis decimated {} Hz -> {analysis_rate} Hz",
            sample_rate as u32
        );
    }
    // GH #68: go on from the last thread's detectors when they were built for this rate and
    // band scale, so a device switch or a reconnect keeps the tempo, key and normalizer
    // ranges. The structure tracker and the rest of the chain start new either way.
    let (mut hop_analyzer, clock_start) = match carried {
        Some(c) if c.analysis_rate == analysis_rate as u32 && c.band_scale == band_scale => (
            HopAnalyzer::resume(analysis_rate, band_scale, tempo_cfg, c.detectors),
            c.samples_consumed,
        ),
        _ => (HopAnalyzer::new(analysis_rate, band_scale, tempo_cfg), 0),
    };
    // A13 (#1464): the capture ring yields interleaved L,R. `read_buf` reads it raw; `mono_scratch`
    // holds the mono mix derived from it (fed to the recording mirror + FFT, exactly as before).
    let mut read_buf = vec![0.0f32; 8192]; // 4096 stereo frames; larger for the 4096-pt FFT
    let mut mono_scratch: Vec<f32> = Vec::with_capacity(read_buf.len() / 2);
    // #79: set only when this device's rate differs from what the recording ring carries.
    let mut recording_resampler = (recording_rate != sample_rate as u32)
        .then(|| resample::LinearResampler::new(sample_rate as u32, recording_rate));
    let mut recording_scratch: Vec<f32> = Vec::new();
    if recording_resampler.is_some() {
        log::info!(
            "Recording audio resampled {} Hz -> {recording_rate} Hz",
            sample_rate as u32
        );
        // Room for the largest read at the steepest common ratio (192 kHz ring, 44.1 kHz device).
        recording_scratch.reserve(mono_scratch.capacity() * 5);
    }

    // A5 (#1456): accumulate capture reads here and analyze exactly ANALYSIS_HOP samples at
    // a time. `samples_consumed` is a sample clock — each frame's timestamp is derived from
    // it, so frame timing is exact and independent of scheduler jitter or read-burst size.
    let mut fifo: Vec<f32> = Vec::with_capacity(read_buf.len() + ANALYSIS_HOP);
    // A13 (#1464): interleaved L/R queued in lockstep with `fifo` (2 samples per mono frame), so
    // each hop's stereo slice aligns exactly with its mono hop.
    let mut fifo_stereo: Vec<f32> = Vec::with_capacity((read_buf.len() + ANALYSIS_HOP) * 2);
    let mut samples_consumed: u64 = clock_start;

    // #73: the capture callback's push wakes this thread, so a hop is analyzed as soon as its
    // last sample lands rather than up to a 10 ms poll later.
    ring.wake_on_push();
    loop {
        if shutdown.load(Ordering::Acquire) {
            log::info!("Audio thread shutting down");
            break;
        }

        let available = ring.available();
        if available == 0 {
            // A push between the check above and this park leaves the unpark token set, so
            // the park returns at once. The timeout bounds how long a shutdown waits when no
            // samples arrive (a stalled device, or one that never started).
            thread::park_timeout(SAMPLE_WAIT);
            continue;
        }

        let to_read = available.min(read_buf.len());
        let read = ring.read(&mut read_buf[..to_read]);
        if read == 0 {
            continue;
        }
        // A loopback device carries whatever an upstream app's DSP produced, NaN/Inf included,
        // and one such sample permanently poisons every running sum and EMA downstream
        // (loudness, the z-score normalizer). Silence it here, before anything reads it (#51).
        for s in &mut read_buf[..read] {
            if !s.is_finite() {
                *s = 0.0;
            }
        }
        // #84: meter the source as it arrived, before the trim.
        input.record(&read_buf[..read]);
        // Interleaved L,R off the capture ring — always even-length (ring L/R parity invariant).
        let stereo = &read_buf[..read];

        // A13 (#1464): derive the mono mix once from the stereo frames. Everything mono-facing — the
        // recording mirror and the FFT feed — consumes this, so their behavior is unchanged (for a
        // 2ch source it equals the old capture-time downmix).
        mono_scratch.clear();
        mono_scratch.extend(stereo.chunks_exact(2).map(|f| (f[0] + f[1]) * 0.5));

        // Mirror the mono mix to the recording ring (lock-free, no overhead if nobody reads).
        if let Some(resampler) = recording_resampler.as_mut() {
            recording_scratch.clear();
            resampler.process(&mono_scratch, &mut recording_scratch);
            recording_ring.push(&recording_scratch);
        } else {
            recording_ring.push(&mono_scratch);
        }
        // #84: the trim applies to analysis only — the recording above keeps the source level.
        if let Some(gain) = input.gain() {
            for s in &mut read_buf[..read] {
                *s *= gain;
            }
            for m in &mut mono_scratch {
                *m *= gain;
            }
        }
        let stereo = &read_buf[..read];
        // Queue mono for hop-aligned analysis, and the interleaved stereo in lockstep.
        if decimator.is_active() {
            decimator.process(stereo, &mut decimated);
            fifo.extend(decimated.chunks_exact(2).map(|f| (f[0] + f[1]) * 0.5));
            fifo_stereo.extend_from_slice(&decimated);
        } else {
            fifo.extend_from_slice(&mono_scratch);
            fifo_stereo.extend_from_slice(stereo);
        }

        // Process every complete hop the read produced (>=2 when catching up after a stall).
        let mut offset = 0;
        while fifo.len() - offset >= ANALYSIS_HOP {
            let hop = &fifo[offset..offset + ANALYSIS_HOP];
            // A13 (#1464): the interleaved L/R for this same hop (2 samples per mono frame).
            let hop_stereo = &fifo_stereo[offset * 2..(offset + ANALYSIS_HOP) * 2];
            offset += ANALYSIS_HOP;
            samples_consumed += ANALYSIS_HOP as u64;
            let timestamp = samples_consumed as f64 / f64::from(analysis_rate);

            // A7 (#1458): snapshot the shared tempo config and drain the command mailbox
            // once per hop, same as the A18 tuning below. In auto mode the estimator owns the
            // prior centre, so publish what it adapted to back into the shared config — that's
            // what the UI slider reads, and where it freezes when auto is switched off.
            // Never blocks (#77): a busy lock keeps the last snapshot and leaves queued
            // commands for the next hop, ~11 ms later.
            let tempo_cmds = match try_lock_now(&tempo) {
                Some(mut t) => {
                    if t.config.auto_prior {
                        t.config.prior_center_bpm = hop_analyzer.prior_center_bpm();
                    }
                    tempo_cfg = t.config;
                    sync_offset_ms = t.sync_offset_ms();
                    t.drain()
                }
                None => Vec::new(),
            };
            // Snapshot the shared A18 tuning once per hop (#1510) so this frame's structure
            // detection sees a consistent set of thresholds; the UI may be writing it live.
            if let Some(cfg) = try_lock_now(&tuning) {
                struct_cfg = *cfg;
            }

            // #80: a positive sync offset leads the beat grid; a negative one holds every
            // output back, pulses included, until the audio clock has moved on that far.
            let sync_secs = f64::from(sync_offset_ms) / 1000.0;
            hop_analyzer.set_sync_lead(sync_secs.max(0.0));
            let out = hop_analyzer.process_hop(
                hop, hop_stereo, timestamp, struct_cfg, tempo_cfg, tempo_cmds,
            );
            delay.push(timestamp, out);

            while let Some(out) = delay.pop_due(timestamp, (-sync_secs).max(0.0)) {
                // Count the three 1-frame pulses in atomics so the consumer can't miss one
                // when the channel overflows or it drains multiple frames at once (#1976).
                if out.beat_fired {
                    beat_counter.fetch_add(1, Ordering::Relaxed);
                }
                if out.downbeat_fired {
                    downbeat_counter.fetch_add(1, Ordering::Relaxed);
                }
                if out.drop_fired {
                    drop_counter.fetch_add(1, Ordering::Relaxed);
                }

                // Non-blocking; if the main thread is behind, the oldest queued frame goes.
                tx.send(out.frame);
            }
        }

        // Drop the samples we consumed; keep the sub-hop remainder for next time.
        if offset > 0 {
            fifo.drain(..offset);
            fifo_stereo.drain(..offset * 2);
        }
    }

    CarriedAnalysis {
        analysis_rate: analysis_rate as u32,
        band_scale,
        detectors: hop_analyzer.into_carried(),
        samples_consumed,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn approx_eq(a: f32, b: f32, eps: f32) -> bool {
        (a - b).abs() < eps
    }

    #[test]
    fn try_lock_now_skips_a_held_lock_and_ignores_poison() {
        let m = Arc::new(Mutex::new(1));
        {
            let _held = m.lock().unwrap();
            assert!(
                try_lock_now(&m).is_none(),
                "a held lock must not block or succeed"
            );
        }
        assert_eq!(*try_lock_now(&m).unwrap(), 1);

        let poisoner = m.clone();
        let _ = thread::spawn(move || {
            let _g = poisoner.lock().unwrap();
            panic!("poison the lock");
        })
        .join();
        assert!(m.is_poisoned());
        assert_eq!(*try_lock_now(&m).unwrap(), 1);
    }

    /// Deterministic stereo test signal: 60 Hz sub with a 2 Hz gate (kick-like), a steady
    /// 440 Hz mid, a 3 kHz burst every 0.5 s, and low-level LCG noise. L and R differ so the
    /// A13 stereo block sees a real image rather than a mono duplicate. Interleaved L,R.
    ///
    /// No `rand` — a fixed LCG so the vector below is reproducible from source alone.
    pub(crate) fn golden_signal(sample_rate: f32, secs: f32) -> Vec<f32> {
        let n = (sample_rate * secs) as usize;
        let mut out = Vec::with_capacity(n * 2);
        let mut lcg: u32 = 0x1234_5678;
        for i in 0..n {
            let t = i as f32 / sample_rate;
            lcg = lcg.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = ((lcg >> 8) as f32 / 8_388_608.0 - 1.0) * 0.02;

            let gate = if (t * 2.0).fract() < 0.25 { 1.0 } else { 0.15 };
            let sub = (t * 60.0 * std::f32::consts::TAU).sin() * 0.45 * gate;
            let mid = (t * 440.0 * std::f32::consts::TAU).sin() * 0.18;
            let burst = if (t * 2.0).fract() < 0.05 {
                (t * 3000.0 * std::f32::consts::TAU).sin() * 0.25
            } else {
                0.0
            };
            // Mid is panned slightly left, the burst slightly right.
            out.push(sub + mid * 1.15 + burst * 0.7 + noise);
            out.push(sub + mid * 0.85 + burst * 1.3 + noise);
        }
        out
    }

    /// Run `audio_thread` over a fixed signal via its real interface and return every frame's
    /// feature vector. Feeds the ring in chunks small enough that the 65536-sample ring never
    /// overruns, and sizes the frame queue to hold every hop so no frame is dropped — the
    /// per-hop values are independent of read chunking (the FFT window is a shift register and
    /// the timestamp comes from a pure sample counter), so the result is deterministic.
    fn run_audio_thread_over(signal: &[f32], sample_rate: f32) -> Vec<AudioFeatures> {
        run_audio_thread_collecting(signal, sample_rate)
            .0
            .into_iter()
            .map(|f| f.features)
            .collect()
    }

    /// The same harness, returning whole frames plus the final pulse counters — the
    /// Signal emitter's end-to-end test reconciles its event totals against them.
    pub(crate) fn run_audio_thread_collecting(
        signal: &[f32],
        sample_rate: f32,
    ) -> (Vec<AudioFrame>, PulseCounts) {
        let rec_ring = Arc::new(RingBuffer::new());
        run_audio_thread_with(
            signal,
            sample_rate,
            Arc::new(InputLevel::default()),
            &rec_ring,
        )
    }

    /// [`run_audio_thread_collecting`] with the input trim/meter and recording ring exposed.
    fn run_audio_thread_with(
        signal: &[f32],
        sample_rate: f32,
        input: Arc<InputLevel>,
        rec_ring: &Arc<RingBuffer>,
    ) -> (Vec<AudioFrame>, PulseCounts) {
        let ring = Arc::new(RingBuffer::new());
        let (tx, rx) = crate::inbound::bounded::<AudioFrame>(signal.len() / ANALYSIS_HOP + 8);
        let shutdown = Arc::new(AtomicBool::new(false));
        let beat_counter = Arc::new(AtomicU32::new(0));
        let downbeat_counter = Arc::new(AtomicU32::new(0));
        let drop_counter = Arc::new(AtomicU32::new(0));

        let handle = {
            let (ring, shutdown) = (ring.clone(), shutdown.clone());
            let (rec_ring, beats) = (rec_ring.clone(), beat_counter.clone());
            let (downbeats, drops) = (downbeat_counter.clone(), drop_counter.clone());
            thread::Builder::new()
                .name("golden-audio".into())
                .spawn(move || {
                    audio_thread(
                        ring,
                        sample_rate,
                        tx,
                        shutdown,
                        rec_ring,
                        sample_rate as u32,
                        beats,
                        downbeats,
                        drops,
                        BandScale::Db,
                        Arc::new(Mutex::new(StructureConfig::default())),
                        Arc::new(Mutex::new(TempoControl::new(TempoConfig::default()))),
                        input,
                        None,
                    );
                })
                .expect("spawn golden audio thread")
        };

        // Feed in 4096-sample chunks, waiting for the consumer to drain below one chunk so the
        // ring (65536) can never lap the reader and silently drop samples.
        const CHUNK: usize = 4096;
        for chunk in signal.chunks(CHUNK) {
            let mut spins = 0;
            while ring.available() > CHUNK {
                thread::sleep(Duration::from_millis(2));
                spins += 1;
                assert!(spins < 2000, "audio thread stalled draining the ring");
            }
            ring.push(chunk);
        }
        // Let the thread consume the tail, then stop it.
        let mut spins = 0;
        while ring.available() >= ANALYSIS_HOP * 2 {
            thread::sleep(Duration::from_millis(2));
            spins += 1;
            assert!(spins < 2000, "audio thread stalled on the tail");
        }
        thread::sleep(Duration::from_millis(50));
        shutdown.store(true, Ordering::Release);
        handle.join().expect("join golden audio thread");

        let counts = PulseCounts {
            beat: beat_counter.load(Ordering::Relaxed),
            downbeat: downbeat_counter.load(Ordering::Relaxed),
            drop: drop_counter.load(Ordering::Relaxed),
        };
        (rx.try_iter().collect(), counts)
    }

    /// GOLDEN VECTOR — pins the exact output of the production per-hop analysis chain.
    ///
    /// This exists to guard behaviour-preserving refactors of `audio_thread`'s hop body (the
    /// `HopAnalyzer` extraction, #2027). The values below were captured from the pre-refactor
    /// code; any reordering of the detector chain, a moved pre-normalization snapshot, or a
    /// dropped field moves them far beyond the tolerance. It drives the real `audio_thread`,
    /// not a replica of it, so it cannot pass by construction.
    #[test]
    fn audio_thread_golden_vector() {
        const SR: f32 = 44100.0;
        let signal = golden_signal(SR, 4.0);
        let frames = run_audio_thread_over(&signal, SR);

        // 4 s at 44.1 kHz / 512-sample hops = 344 complete hops.
        assert_eq!(frames.len(), 344, "hop count must be exact");

        for (hop, expected) in GOLDEN_HOPS {
            let got = frames[*hop].as_slice();
            for (i, (&g, &e)) in got.iter().zip(expected.iter()).enumerate() {
                assert!(
                    approx_eq(g, e, 1e-5),
                    "hop {hop} feature {i} ({}): got {g}, expected {e}",
                    schema::FEATURES[i].name,
                );
            }
        }
    }

    /// A 96 kHz device is decimated to 48 kHz before analysis (#53): it hops on the 48 kHz
    /// clock, and its raw band levels match the 48 kHz capture of the same signal.
    #[test]
    fn high_rate_input_analyzes_like_its_decimated_rate() {
        let at_96 = run_audio_thread_over(&golden_signal(96_000.0, 4.0), 96_000.0);
        assert_eq!(
            at_96.len(),
            4 * 48_000 / ANALYSIS_HOP,
            "96 kHz must hop on the 48 kHz clock"
        );

        // Raw (pre-normalization) levels, so the adaptive ranging can't hide or invent a gap.
        let raw = |signal: &[f32]| {
            let mut a = HopAnalyzer::new(48_000.0, BandScale::Db, TempoConfig::default());
            let mut mono = [0.0f32; ANALYSIS_HOP];
            let mut last = AudioFeatures::default();
            for (h, st) in signal.chunks_exact(ANALYSIS_HOP * 2).enumerate() {
                for (m, f) in mono.iter_mut().zip(st.chunks_exact(2)) {
                    *m = (f[0] + f[1]) * 0.5;
                }
                let ts = ((h + 1) * ANALYSIS_HOP) as f64 / 48_000.0;
                let cfg = (StructureConfig::default(), TempoConfig::default());
                last = a
                    .process_hop(&mono, st, ts, cfg.0, cfg.1, Vec::new())
                    .pre_norm;
            }
            last
        };
        let mut decimated = Vec::new();
        decimate::StereoDecimator::new(96_000)
            .process(&golden_signal(96_000.0, 4.0), &mut decimated);
        let (a, b) = (raw(&golden_signal(48_000.0, 4.0)), raw(&decimated));
        for (name, x, y) in [
            ("sub_bass", a.sub_bass, b.sub_bass),
            ("bass", a.bass, b.bass),
            ("low_mid", a.low_mid, b.low_mid),
            ("mid", a.mid, b.mid),
        ] {
            // The Db map is dB over a 60 dB window, so an absolute tolerance here is a dB
            // tolerance (0.005 = 0.3 dB); a relative one would shrink as a band sits nearer
            // the floor, which the band-map compensation made `mid` do (board #4172).
            assert!((x - y).abs() <= 0.005, "{name}: 48 kHz {x} vs 96 kHz {y}");
        }
    }

    /// #84: the trim lifts what the analysis hears (absolute loudness rises by the trim) but
    /// not what the recording mirror carries, and the meter counts clips on the raw input.
    #[test]
    fn input_trim_reaches_analysis_but_not_the_recording() {
        const SR: f32 = 44100.0;
        let mut signal: Vec<f32> = golden_signal(SR, 1.0).iter().map(|s| s * 0.5).collect();
        signal[1000] = 1.0;
        signal[1001] = -1.0;

        let run = |trim_db: f32| {
            let input = Arc::new(InputLevel::default());
            input.set_trim_db(trim_db);
            let rec = Arc::new(RingBuffer::new());
            let (frames, _) = run_audio_thread_with(&signal, SR, input.clone(), &rec);
            let mut recorded = vec![0.0f32; signal.len() / 2];
            let n = rec.read(&mut recorded);
            recorded.truncate(n);
            (frames.last().expect("frames").features, recorded, input)
        };
        let (flat, rec_flat, input_flat) = run(0.0);
        let (lifted, rec_lifted, input_lifted) = run(6.0);

        // +6 dB of trim is +6 LU of loudness, 0.1 on the 60 LU feature scale.
        let rise = lifted.loudness_m - flat.loudness_m;
        assert!((rise - 0.1).abs() < 0.01, "loudness rose {rise}");
        assert_eq!(rec_flat, rec_lifted, "the recording must not be trimmed");
        assert!(!rec_flat.is_empty());
        // Two clipped samples, counted before the trim either way.
        assert_eq!(input_flat.clips(), 2);
        assert_eq!(input_lifted.clips(), 2);
    }

    /// #84: the meter starts fresh after a pause, holds a peak, and latches the clip light.
    #[test]
    fn input_meter_ballistics() {
        let mut sys = AudioSystem::offline();
        sys.input.record(&[1.0]);
        let first = sys.input_meter();
        assert_eq!(
            first.peak_dbfs, METER_FLOOR_DB,
            "a stale peak must not show"
        );
        assert!(!first.clipping, "a stale clip must not light");

        sys.input.record(&[0.5, -0.25]);
        let m = sys.input_meter();
        assert!((m.peak_dbfs - -6.02).abs() < 0.05, "peak {}", m.peak_dbfs);
        assert!(!m.clipping);

        // Nothing new: the held peak falls slowly rather than dropping to the floor.
        let held = sys.input_meter();
        assert!(held.peak_dbfs > -7.0 && held.peak_dbfs <= m.peak_dbfs);

        sys.input.record(&[0.9995]);
        let c = sys.input_meter();
        assert!(c.clipping);
        assert_eq!(c.clips, 2);
        assert!(sys.input_meter().clipping, "the clip light holds");
    }

    /// A burst of NaN/Inf from the capture device must not leave any feature non-finite, then
    /// or afterwards: running sums (loudness) and EMAs (normalizer) never recover from one (#51).
    #[test]
    fn non_finite_samples_never_reach_the_features() {
        const SR: f32 = 44100.0;
        let mut signal = golden_signal(SR, 2.0);
        for (i, s) in signal[40_000..40_064].iter_mut().enumerate() {
            *s = match i % 3 {
                0 => f32::NAN,
                1 => f32::INFINITY,
                _ => f32::NEG_INFINITY,
            };
        }
        let frames = run_audio_thread_over(&signal, SR);
        assert!(!frames.is_empty());
        for (hop, f) in frames.iter().enumerate() {
            for (i, v) in f.as_slice().iter().enumerate() {
                assert!(
                    v.is_finite(),
                    "hop {hop} feature {i} ({}) is {v}",
                    schema::FEATURES[i].name
                );
            }
        }
    }

    /// Captured from the production chain before the `HopAnalyzer` extraction. Three hops:
    /// early (detectors still warming), mid, and late (percentile windows populated).
    /// Re-captured 2026-08-08 for Q2b's wire-hold: `bpm` now reads 0 until the first
    /// tempo lock, and this 4 s clip never locks — the sole intentional diff.
    /// Re-captured 2026-08-09 for Q3 (#2079): the key detector now consumes the pure-fold
    /// unnormalized key chroma (floored at `KEY_FOLD_LO_MIDI`), so `key_*` (49–51) move;
    /// chroma 33–44 and `dominant_chroma` (45) match the previous capture to the printed
    /// precision (≤ 1e-7 last-digit rounding — the visual path is untouched), and a few
    /// unrelated features wiggled ≤ 3e-6 from recompilation, well under tolerance.
    /// Re-captured 2026-09-29 for the input-path fixes (#54, #55, #56, #58): loudness is the
    /// L+R power sum, so `loudness_m`/`loudness_s` (46–47) read +3 LU (+0.05) on this
    /// dual-channel signal; the coherent-gain correction lifts spectra 6 dB, moving
    /// `mid`/`upper_mid`/`presence` (3–5), whose content here sits at the −60 dB band floor;
    /// the DC blocker nudges the rest by ≤ 0.025; `beat_in_bar` (54) on hop 340 changes its
    /// guess — this 4 s clip never gets a bar lock. The bench fixture's beat and downbeat
    /// scores are unchanged.
    /// Re-captured 2026-10-04 for the kick model (#3624): `kick` (8) is now the tree
    /// ensemble's score mapped so 0.5 means a kick; it moves on all three hops and nothing
    /// else does.
    /// Re-captured 2026-10-08 for the structure tick grid (#53): ticks now average exactly
    /// 10 Hz instead of 9.6 Hz, so `buildup` (59) moves on all three hops; the rest match to
    /// ≤ 1e-7 last-digit rounding.
    /// Re-captured 2026-10-08 for #62: `rolloff`, `bandwidth` and `zcr` (12–14) moved onto
    /// the centroid's log-frequency axis; nothing else moves.
    /// Re-captured 2026-10-08 for #81: `tempo_confidence`/`beat_locked` (83–84) appended.
    /// The clip never locks, so only the late hop's confidence is non-zero.
    /// Re-captured 2026-10-21 for #4250: once the flux has seeded, the beat activation's
    /// autocorrelation chooses the tempo's period; feature 17 (`beat_phase`) moves at hop 340.
    // Captured verbatim at 7 decimal places; left exactly as the harness printed them so a
    // re-capture diffs cleanly against this block.
    #[allow(clippy::unreadable_literal, clippy::excessive_precision)]
    pub(crate) const GOLDEN_HOPS: &[(usize, [f32; features::NUM_FEATURES])] = &[
        (
            40,
            [
                0.1407876, 0.1420596, 0.6145003, 0.0287977, 0.0032776, 0.9154602, 0.6669749,
                0.0566947, 0.0533245, 0.3560369, 0.0031109, 0.0127056, 0.3955412, 0.2795721,
                0.4623505, 0.1347190, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.2709294,
                0.6099498, 0.7784974, 0.7338393, 0.6270733, 0.5727629, 0.4557225, 0.3412038,
                0.2734340, 0.2777483, 0.3016583, 0.3823771, 0.5377032, 0.6482748, 0.5863790,
                0.3664406, 0.2348731, 0.0749160, 0.1860548, 0.1479038, 0.0841248, 0.3017020,
                0.9999736, 0.2573203, 0.0413149, 0.8181818, 0.8052005, 0.8124636, 0.0000000,
                0.7272727, 1.0000000, 0.0227470, 0.0000000, 0.0000000, 0.0000000, 0.3724320,
                0.0194766, 0.9947287, 0.0000000, 0.2222967, 0.0000000, 0.1732833, 0.0598805,
                0.9940155, 0.6009381, 0.9461797, 0.4126789, 0.9999693, 0.4485310, 0.4881209,
                0.4763152, 0.4603756, 0.5333704, 0.1859715, 0.4986978, 0.4986971, 0.3528318,
                0.4987957, 0.4993192, 0.4987762, 0.4986998, 0.0000000, 0.0000000, 0.0000000,
                0.0000000,
            ],
        ),
        (
            172,
            [
                0.1102264, 0.1081984, 0.7946693, 0.6912827, 0.7612378, 0.9351661, 0.8690844,
                0.2188624, 0.1281905, 0.3564948, 0.0098162, 0.0128876, 0.3930339, 0.2730777,
                0.4833857, 0.1681761, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.4163286,
                0.4930184, 0.5987619, 0.5700653, 0.4939171, 0.4750780, 0.5056298, 0.4571946,
                0.4101900, 0.4235388, 0.4410453, 0.4640084, 0.5006856, 0.6367147, 0.5761620,
                0.3581127, 0.2241911, 0.0637431, 0.1728067, 0.1373570, 0.0722338, 0.3008879,
                0.9999934, 0.2556811, 0.0375539, 0.8181818, 0.7882963, 0.7974412, 0.0210354,
                0.7272727, 1.0000000, 0.0001375, 0.0000000, 0.0000000, 0.0000000, 0.3876600,
                0.0201893, 0.9947813, 0.0000000, 0.4392110, 0.0000000, 0.3679971, 0.1145830,
                0.9699730, 0.6012337, 0.9462099, 0.3652980, 0.9999987, 0.4890743, 0.5026375,
                0.4690950, 0.4539478, 0.5269762, 0.0719375, 0.4999769, 0.5000178, 0.3531286,
                0.5012278, 0.5197853, 0.5005888, 0.5000213, 0.0000000, 0.0000000, 0.0000000,
                0.0000000,
            ],
        ),
        (
            340,
            [
                0.1530727, 0.1504618, 0.7956290, 0.1770404, 0.0049734, 0.3106367, 0.5809368,
                0.0753485, 0.0532104, 0.3561241, 0.0057274, 0.0126783, 0.3949849, 0.2794965,
                0.4611151, 0.1018582, 0.0000000, 0.6459667, 0.0000000, 0.0012428, 0.4574383,
                0.4586742, 0.5644628, 0.5217401, 0.4544856, 0.4380916, 0.5563499, 0.5298982,
                0.4502431, 0.4356841, 0.4874638, 0.5473089, 0.4820564, 0.6562741, 0.5932279,
                0.3684024, 0.2376923, 0.0745927, 0.1856951, 0.1463016, 0.0798915, 0.3004525,
                0.9999670, 0.2597559, 0.0414821, 0.8181818, 0.7969663, 0.7951008, 0.0411382,
                0.8181818, 1.0000000, 0.6746101, 0.0000000, 0.0000000, 0.2500000, 0.3740249,
                0.0193253, 0.9973397, 0.0000000, 0.4568526, 0.0000000, 0.1625745, 0.1114902,
                0.9936647, 0.6007999, 0.9458395, 0.3599527, 0.9999986, 0.4310307, 0.4896301,
                0.4748437, 0.4592255, 0.5218306, 0.0867677, 0.5000031, 0.4999986, 0.3532110,
                0.5011370, 0.5022405, 0.5006987, 0.5000429, 0.0000000, 3.0000000, 0.5416813,
                0.0000000,
            ],
        ),
    ];

    /// TEMPORARY capture harness — prints the literal for `GOLDEN_HOPS`. Ignored so it never
    /// runs in CI; invoke with `cargo test capture_golden -- --ignored --nocapture`.
    #[test]
    #[ignore = "capture harness, not an assertion"]
    fn capture_golden_vector() {
        const SR: f32 = 44100.0;
        let signal = golden_signal(SR, 4.0);
        let frames = run_audio_thread_over(&signal, SR);
        println!("FRAME COUNT = {}", frames.len());
        for hop in [40usize, 172, 340] {
            print!("        ({hop}, [");
            for (i, v) in frames[hop].as_slice().iter().enumerate() {
                if i % 6 == 0 {
                    print!("\n            ");
                }
                print!("{v:.7}, ");
            }
            println!("\n        ]),");
        }
    }

    #[test]
    fn decay_scales_everything_except_holds() {
        let mut f = AudioFeatures::default();
        for v in f.as_slice_mut().iter_mut() {
            *v = 1.0;
        }
        decay_features(&mut f, 0.5);
        for (i, &v) in f.as_slice().iter().enumerate() {
            match i {
                // The beat (16), downbeat (52) and drop (60) triggers, and the #81 lock flag
                // (84), are forced to 0 on silence.
                16 | 52 | 60 | 84 => {
                    assert!(approx_eq(v, 0.0, 1e-6), "trigger {i} must be forced to 0");
                }
                // bpm (18), the categorical key fields key_class (49) / key_is_minor (50), the
                // A15 pitch estimate (64), and the v4 overlay-clock counters (81, 82) hold
                // their last value rather than sweeping toward silence.
                18 | 49 | 50 | 64 | 81 | 82 => {
                    assert!(approx_eq(v, 1.0, 1e-6), "index {i} must hold");
                }
                _ => assert!(approx_eq(v, 0.5, 1e-6), "index {i} should decay to 0.5"),
            }
        }
    }

    #[test]
    fn decay_forces_beat_to_zero() {
        let mut f = AudioFeatures {
            beat: 1.0,
            bpm: 0.4,
            rms: 0.8,
            ..Default::default()
        };
        decay_features(&mut f, 0.9);
        assert!(approx_eq(f.beat, 0.0, 1e-6));
        assert!(approx_eq(f.bpm, 0.4, 1e-6));
        assert!(approx_eq(f.rms, 0.72, 1e-6));
    }

    /// An [`AudioSystem`] over a caller-fed ring, as `from_ring` builds for the XR tap.
    fn system_over(ring: &Arc<RingBuffer>, sample_rate: u32) -> AudioSystem {
        AudioSystem::from_ring(
            ring.clone(),
            sample_rate,
            Arc::new(AtomicU64::new(0)),
            BandScale::Db,
            Arc::new(Mutex::new(StructureConfig::default())),
            Arc::new(Mutex::new(TempoControl::new(TempoConfig::default()))),
        )
        .expect("spawn the analysis thread")
    }

    /// What `open_backend` returns for a device, minus the device.
    fn external_backend(ring: &Arc<RingBuffer>, sample_rate: f32) -> OpenedBackend {
        OpenedBackend {
            ring: ring.clone(),
            sample_rate,
            device_name: "external".to_owned(),
            callback_count: Arc::new(AtomicU64::new(0)),
            backend: CaptureBackend::External,
            using_native_backend: false,
            capture_failed: Arc::new(AtomicBool::new(false)),
            silence_delivers_data: true,
        }
    }

    /// Feed `signal` through `ring` and return the last frame the system's thread sent.
    fn feed_and_take_last(sys: &AudioSystem, ring: &RingBuffer, signal: &[f32]) -> AudioFeatures {
        const CHUNK: usize = 4096;
        let rx = sys.frame_receiver();
        let mut last = None;
        let drain = |last: &mut Option<AudioFeatures>| {
            if let Some(f) = rx.try_iter().last() {
                *last = Some(f.features);
            }
        };
        for chunk in signal.chunks(CHUNK) {
            let mut spins = 0;
            while ring.available() > CHUNK {
                thread::sleep(Duration::from_millis(2));
                spins += 1;
                assert!(spins < 2000, "audio thread stalled draining the ring");
            }
            ring.push(chunk);
            drain(&mut last);
        }
        let mut spins = 0;
        while ring.available() > 0 {
            thread::sleep(Duration::from_millis(2));
            spins += 1;
            assert!(spins < 2000, "audio thread stalled on the tail");
        }
        thread::sleep(Duration::from_millis(100));
        drain(&mut last);
        last.expect("the thread sent at least one frame")
    }

    /// GH #68: a same-rate device switch keeps the tempo, the key and the normalizer ranges.
    /// The signal is cut on a hop boundary and the halves go to two devices, so in the
    /// frame after the switch those features must match an uninterrupted run.
    #[test]
    fn same_rate_device_switch_carries_the_analysis_state() {
        const SR: f32 = 44100.0;
        let mut signal = golden_signal(SR, 13.0);
        // Interleaved stereo: one hop is 2 * ANALYSIS_HOP samples.
        let cut = (12.0 * SR) as usize / ANALYSIS_HOP * ANALYSIS_HOP * 2;
        let whole = signal.len() / (ANALYSIS_HOP * 2) * ANALYSIS_HOP * 2;
        signal.truncate(whole);
        // The second device plays the same music 12 dB down, so a normalizer that kept its
        // ranges reads it low and one that started over reads it full scale again.
        for s in &mut signal[cut..] {
            *s *= 0.25;
        }
        let (first, second) = signal.split_at(cut);

        let reference = *run_audio_thread_over(&signal, SR)
            .last()
            .expect("reference frames");
        let cold = *run_audio_thread_over(second, SR)
            .last()
            .expect("cold frames");
        assert!(
            reference.bpm > 0.0 && reference.beat_locked > 0.5,
            "the fixture must lock a tempo for this test to mean anything: bpm {} locked {}",
            reference.bpm,
            reference.beat_locked
        );

        let ring_a = Arc::new(RingBuffer::new());
        let mut sys = system_over(&ring_a, SR as u32);
        let before = feed_and_take_last(&sys, &ring_a, first);
        assert!(before.bpm > 0.0, "locked before the switch: {}", before.bpm);

        let ring_b = Arc::new(RingBuffer::new());
        sys.adopt(None, Ok(external_backend(&ring_b, SR)), Teardown::Blocking);
        let after = feed_and_take_last(&sys, &ring_b, second);

        // What the switch carries: the normalizer's ranges (every Adaptive feature), the
        // tempo and its grid, and the key. The FFT windows and the loudness meter refill
        // over the first ~100 ms on the new device, which is what the tolerance allows.
        const GRID_AND_KEY: [&str; 7] = [
            "bpm",
            "tempo_confidence",
            "beat_locked",
            "beat_index",
            "bar_index",
            "key_class",
            "key_confidence",
        ];
        let value = |f: &AudioFeatures, i: usize| f.as_slice()[i];
        let mut checked = 0;
        for (i, def) in schema::FEATURES.iter().enumerate() {
            let adaptive = matches!(def.norm, schema::NormPolicy::Adaptive);
            if !adaptive && !GRID_AND_KEY.contains(&def.name) {
                continue;
            }
            checked += 1;
            let (got, want) = (value(&after, i), value(&reference, i));
            assert!(
                approx_eq(got, want, 0.005),
                "{}: {got} after the switch, {want} uninterrupted",
                def.name
            );
        }
        assert!(
            checked > GRID_AND_KEY.len() + 8,
            "checked {checked} features"
        );
        // The fixture separates the two outcomes: a chain started on the quiet half alone
        // ranges it back up to full scale.
        assert!(
            cold.low_mid - reference.low_mid > 0.5 && cold.rms - reference.rms > 0.03,
            "cold low_mid {} rms {}, uninterrupted {} {}",
            cold.low_mid,
            cold.rms,
            reference.low_mid,
            reference.rms
        );
    }

    /// GH #68, #4495: the structure tracker does not cross a device switch. A riser arms
    /// the drop on the first device; on the second the arm timer and the build-up start
    /// from zero although the riser plays on, so the new source cannot fire on the old
    /// one's build.
    #[test]
    fn device_switch_starts_the_drop_arm_cold() {
        const SR: f32 = 44100.0;
        let cfg = (StructureConfig::default(), TempoConfig::default());
        let hops = |secs: f32| (secs * SR) as usize / ANALYSIS_HOP;
        // 8 s of the kick fixture, then noise rising 6 dB/s with the sub-bass gone.
        let mut lcg: u32 = 0x9e37_79b9;
        let mut sample = |n: usize| {
            let t = n as f32 / SR;
            if t < 8.0 {
                let gate = if (t * 2.0).fract() < 0.25 { 1.0 } else { 0.15 };
                (t * 60.0 * std::f32::consts::TAU).sin() * 0.45 * gate
                    + (t * 440.0 * std::f32::consts::TAU).sin() * 0.1
            } else {
                lcg = lcg.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (lcg >> 8) as f32 / 8_388_608.0 - 1.0;
                noise * 0.004 * 2.0f32.powf(t - 8.0)
            }
        };
        let mut run = |a: &mut HopAnalyzer, from: usize, to: usize| {
            let mut last = None;
            for h in from..to {
                let mono: Vec<f32> = (0..ANALYSIS_HOP)
                    .map(|i| sample(h * ANALYSIS_HOP + i))
                    .collect();
                let stereo: Vec<f32> = mono.iter().flat_map(|&x| [x, x]).collect();
                let ts = ((h + 1) * ANALYSIS_HOP) as f64 / f64::from(SR);
                last = Some(a.process_hop(&mono, &stereo, ts, cfg.0, cfg.1, Vec::new()));
            }
            last.expect("ran at least one hop").frame.features
        };

        let mut a = HopAnalyzer::new(SR, BandScale::Db, cfg.1);
        let cut = hops(13.5);
        let before = run(&mut a, 0, cut);
        let armed = a.drop_trace();
        assert!(
            armed.high_duration >= cfg.0.drop_arm_sustain && before.buildup > 0.5,
            "the riser must arm the drop: {} s above the arm level, build-up {}",
            armed.high_duration,
            before.buildup
        );

        let mut b = HopAnalyzer::resume(SR, BandScale::Db, cfg.1, a.into_carried());
        let first = run(&mut b, cut, cut + 1);
        assert!(
            b.drop_trace().high_duration.abs() < f32::EPSILON && first.buildup < 0.05,
            "the first hop after the switch: {} s on the arm timer, build-up {}",
            b.drop_trace().high_duration,
            first.buildup
        );
        // A second of the same riser later the timer has at most that second on it.
        run(&mut b, cut + 1, cut + hops(1.0));
        let after = b.drop_trace();
        assert!(
            after.high_duration <= 1.05 && after.high_duration < cfg.0.drop_arm_sustain,
            "arm timer {} s one second after the switch",
            after.high_duration
        );
    }

    /// GH #68: the analysis state also waits out a reconnect, where the system sits with
    /// no device between losing one and opening the next.
    #[test]
    fn analysis_state_waits_out_a_reconnect_gap() {
        const SR: f32 = 44100.0;
        let signal = golden_signal(SR, 13.0);
        let cut = (12.0 * SR) as usize / ANALYSIS_HOP * ANALYSIS_HOP * 2;

        let ring_a = Arc::new(RingBuffer::new());
        let mut sys = system_over(&ring_a, SR as u32);
        let before = feed_and_take_last(&sys, &ring_a, &signal[..cut]);
        assert!(before.bpm > 0.0, "locked before the gap: {}", before.bpm);

        sys.adopt(None, Err("Reconnecting…".to_string()), Teardown::Blocking);
        assert!(!sys.active);
        let ring_b = Arc::new(RingBuffer::new());
        sys.adopt(None, Ok(external_backend(&ring_b, SR)), Teardown::Blocking);
        let after = feed_and_take_last(&sys, &ring_b, &signal[cut..]);
        // A cold start takes over 4 s to report a tempo on this signal and 3 s for a key.
        assert!(
            (after.bpm - before.bpm).abs() < 0.005 && after.beat_locked > 0.5,
            "tempo {} before the gap, {} (locked {}) after",
            before.bpm,
            after.bpm,
            after.beat_locked
        );
        assert!(
            (after.key_class - before.key_class).abs() < 1e-6
                && (after.key_confidence - before.key_confidence).abs() < 0.05,
            "key {} ({}) before the gap, {} ({}) after",
            before.key_class,
            before.key_confidence,
            after.key_class,
            after.key_confidence
        );
    }

    /// A switch to a device at another analysis rate still starts cold: the analyzers are
    /// sized for their rate. One second in, no tempo has been found yet.
    #[test]
    fn device_switch_to_another_rate_starts_the_analysis_cold() {
        let ring_a = Arc::new(RingBuffer::new());
        let mut sys = system_over(&ring_a, 44_100);
        let first = golden_signal(44_100.0, 12.0);
        let before = feed_and_take_last(&sys, &ring_a, &first);
        assert!(before.bpm > 0.0, "locked before the switch: {}", before.bpm);

        let ring_b = Arc::new(RingBuffer::new());
        sys.adopt(
            None,
            Ok(external_backend(&ring_b, 48_000.0)),
            Teardown::Blocking,
        );
        assert_eq!(sys.sample_rate, 48_000);
        let after = feed_and_take_last(&sys, &ring_b, &golden_signal(48_000.0, 1.0));
        assert!(
            after.bpm.abs() < f32::EPSILON,
            "cold start: bpm {}",
            after.bpm
        );
    }

    #[test]
    fn decay_compounds_toward_silence() {
        let mut f = AudioFeatures {
            rms: 1.0,
            ..Default::default()
        };
        // ~60 polls at 16.7ms with tau=0.3s should settle well below 5%
        let k = (-0.0167f32 / 0.3).exp();
        for _ in 0..60 {
            decay_features(&mut f, k);
        }
        assert!(f.rms < 0.05, "rms should settle near zero, got {}", f.rms);
    }
}
