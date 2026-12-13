//! Scenes: the stored scenes, the transport, and edits to the cue list.

use std::time::Instant;

use super::UiCommand;
use crate::app::App;
use crate::scene::timeline::Timeline;
use crate::scene::types::{AdvanceMode, SceneSet, TransitionType};

/// The hold a cue gets when the scene first advances by timer.
const DEFAULT_HOLD_SECS: f32 = 4.0;

#[derive(Debug, Clone, PartialEq)]
pub enum SceneCommand {
    /// Save the cue list under this name. A name no scene has starts a new,
    /// empty scene.
    Save(String),
    /// Load a scene and play it.
    Load(usize),
    /// Open a scene to edit it, without playing it.
    Open(usize),
    Rename {
        index: usize,
        name: String,
    },
    Duplicate(usize),
    Delete(usize),
    GoNext,
    GoPrev,
    /// Start from the first cue, or stop.
    TogglePlay,
    JumpToCue(usize),
    /// Add a cue for this preset at the end.
    AddCue(String),
    /// Add a cue for this preset before the cue now at `at`.
    InsertCue {
        preset: String,
        at: usize,
    },
    /// An edit to the cue list, saved to the scene's file.
    Edit(TimelineEdit),
}

/// A change to the cue list or to how it advances.
#[derive(Debug, Clone, PartialEq)]
pub enum TimelineEdit {
    MoveCue {
        from: usize,
        to: usize,
    },
    RemoveCue(usize),
    /// A cue's name. Blank removes it.
    SetCueLabel {
        cue: usize,
        label: String,
    },
    SetCueTransition {
        cue: usize,
        kind: TransitionType,
    },
    SetCueTransitionSecs {
        cue: usize,
        secs: f32,
    },
    SetCueHoldSecs {
        cue: usize,
        secs: f32,
    },
    /// A Timer cue that waits for Go.
    ClearCueHold(usize),
    SetLoop(bool),
    SetAdvanceMode(AdvanceMode),
    /// Beats each cue holds. Only while the scene advances by beats.
    SetBeatsPerCue(u32),
}

impl From<SceneCommand> for UiCommand {
    fn from(c: SceneCommand) -> Self {
        UiCommand::Scene(c)
    }
}

impl From<TimelineEdit> for UiCommand {
    fn from(e: TimelineEdit) -> Self {
        UiCommand::Scene(SceneCommand::Edit(e))
    }
}

impl TimelineEdit {
    /// Make the edit. `false` when it changed nothing: the cue is not there,
    /// or the scene does not advance by beats.
    fn apply(self, timeline: &mut Timeline) -> bool {
        match self {
            Self::MoveCue { from, to } => {
                timeline.move_cue(from, to);
                true
            }
            Self::RemoveCue(cue) => {
                if cue >= timeline.cues.len() {
                    return false;
                }
                timeline.cues.remove(cue);
                timeline.notify_cue_removed(cue);
                true
            }
            Self::SetCueLabel { cue, label } => {
                let label = label.trim();
                let label = (!label.is_empty()).then(|| label.to_string());
                edit_cue(timeline, cue, |c| c.label = label)
            }
            Self::SetCueTransition { cue, kind } => {
                edit_cue(timeline, cue, |c| c.transition = kind)
            }
            Self::SetCueTransitionSecs { cue, secs } => {
                edit_cue(timeline, cue, |c| c.transition_secs = secs)
            }
            Self::SetCueHoldSecs { cue, secs } => {
                edit_cue(timeline, cue, |c| c.hold_secs = Some(secs))
            }
            Self::ClearCueHold(cue) => edit_cue(timeline, cue, |c| c.hold_secs = None),
            Self::SetLoop(on) => {
                timeline.loop_mode = on;
                true
            }
            Self::SetAdvanceMode(mode) => {
                if mode == AdvanceMode::Timer {
                    for cue in &mut timeline.cues {
                        cue.hold_secs.get_or_insert(DEFAULT_HOLD_SECS);
                    }
                }
                timeline.advance_mode = mode;
                true
            }
            Self::SetBeatsPerCue(beats) => match &mut timeline.advance_mode {
                AdvanceMode::BeatSync { beats_per_cue } => {
                    *beats_per_cue = beats;
                    true
                }
                _ => false,
            },
        }
    }
}

fn edit_cue(
    timeline: &mut Timeline,
    cue: usize,
    edit: impl FnOnce(&mut crate::scene::types::SceneCue),
) -> bool {
    timeline.cues.get_mut(cue).map(edit).is_some()
}

pub(super) fn apply(app: &mut App, command: SceneCommand) {
    match command {
        SceneCommand::Save(name) => save(app, name),
        SceneCommand::Load(index) => {
            app.load_scene(index);
        }
        SceneCommand::Open(index) => {
            app.open_scene(index);
        }
        SceneCommand::Rename { index, name } => {
            if let Err(e) = app.scene_store.rename(index, &name) {
                app.status_error =
                    Some((format!("Could not rename the scene: {e}"), Instant::now()));
            }
        }
        SceneCommand::Duplicate(index) => {
            if let Err(e) = app.scene_store.duplicate(index) {
                app.status_error = Some((
                    format!("Could not duplicate the scene: {e}"),
                    Instant::now(),
                ));
            }
        }
        SceneCommand::Delete(index) => {
            if let Err(e) = app.scene_store.delete(index) {
                log::error!("Failed to delete scene: {e}");
            }
        }
        SceneCommand::GoNext => {
            let event = app.timeline.go_next();
            app.process_timeline_event(event);
        }
        SceneCommand::GoPrev => {
            let event = app.timeline.go_prev();
            app.process_timeline_event(event);
        }
        SceneCommand::TogglePlay => {
            if app.timeline.active {
                app.timeline.stop();
            } else if !app.timeline.cues.is_empty() {
                let event = app.timeline.start(0);
                app.process_timeline_event(event);
            }
        }
        SceneCommand::JumpToCue(cue) => {
            let event = app.timeline.go_to_cue(cue);
            app.process_timeline_event(event);
        }
        SceneCommand::AddCue(preset) => {
            let cue = app.new_cue(preset);
            app.timeline.cues.push(cue);
            app.autosave_scene();
        }
        SceneCommand::InsertCue { preset, at } => {
            let cue = app.new_cue(preset);
            app.timeline.insert_cue(at, cue);
            app.autosave_scene();
        }
        SceneCommand::Edit(edit) => {
            if edit.apply(&mut app.timeline) {
                app.autosave_scene();
            }
        }
    }
}

fn save(app: &mut App, name: String) {
    let is_new = !app.scene_store.scenes.iter().any(|(n, _)| *n == name);
    if is_new {
        // A new scene starts with a blank cue list.
        app.timeline.cues.clear();
        app.timeline.stop();
        app.timeline.loop_mode = false;
        app.timeline.advance_mode = AdvanceMode::Manual;
    }
    let set = SceneSet {
        version: 1,
        name: name.clone(),
        cues: app.timeline.cues.clone(),
        loop_mode: app.timeline.loop_mode,
        advance_mode: app.timeline.advance_mode,
    };
    if let Err(e) = app.scene_store.save(&name, set) {
        log::error!("Failed to save scene: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::types::SceneCue;

    /// Three cues, A B C. B holds 3 s; A and C wait for Go.
    fn timeline(mode: AdvanceMode) -> Timeline {
        let mut b = SceneCue::new("B");
        b.hold_secs = Some(3.0);
        Timeline::new(vec![SceneCue::new("A"), b, SceneCue::new("C")], false, mode)
    }

    fn presets(t: &Timeline) -> Vec<&str> {
        t.cues.iter().map(|c| c.preset_name.as_str()).collect()
    }

    #[test]
    fn cue_edits_change_the_cue_they_name() {
        let mut t = timeline(AdvanceMode::Manual);
        assert!(
            TimelineEdit::SetCueLabel {
                cue: 1,
                label: "  Drop  ".into()
            }
            .apply(&mut t)
        );
        assert!(
            TimelineEdit::SetCueTransition {
                cue: 1,
                kind: TransitionType::Dissolve
            }
            .apply(&mut t)
        );
        assert!(TimelineEdit::SetCueTransitionSecs { cue: 1, secs: 2.5 }.apply(&mut t));
        assert!(TimelineEdit::SetCueHoldSecs { cue: 2, secs: 8.0 }.apply(&mut t));
        assert_eq!(t.cues[1].label.as_deref(), Some("Drop"));
        assert_eq!(t.cues[1].transition, TransitionType::Dissolve);
        assert_eq!(t.cues[1].transition_secs, 2.5);
        assert_eq!(t.cues[2].hold_secs, Some(8.0));
        assert_eq!(t.cues[0].label, None);
        assert_eq!(t.cues[0].hold_secs, None);

        assert!(TimelineEdit::ClearCueHold(1).apply(&mut t));
        assert_eq!(t.cues[1].hold_secs, None);
        // A blank name removes the name.
        assert!(
            TimelineEdit::SetCueLabel {
                cue: 1,
                label: "   ".into()
            }
            .apply(&mut t)
        );
        assert_eq!(t.cues[1].label, None);
    }

    // Nothing changed means nothing to save.
    #[test]
    fn an_edit_to_a_cue_that_is_not_there_changes_nothing() {
        let mut t = timeline(AdvanceMode::Manual);
        for edit in [
            TimelineEdit::RemoveCue(3),
            TimelineEdit::SetCueLabel {
                cue: 3,
                label: "x".into(),
            },
            TimelineEdit::SetCueTransition {
                cue: 3,
                kind: TransitionType::Dissolve,
            },
            TimelineEdit::SetCueTransitionSecs { cue: 3, secs: 2.0 },
            TimelineEdit::SetCueHoldSecs { cue: 3, secs: 2.0 },
            TimelineEdit::ClearCueHold(3),
        ] {
            assert!(!edit.clone().apply(&mut t), "{edit:?}");
        }
        assert_eq!(presets(&t), ["A", "B", "C"]);
    }

    #[test]
    fn removing_and_moving_cues_reorders_the_list() {
        let mut t = timeline(AdvanceMode::Manual);
        assert!(TimelineEdit::MoveCue { from: 0, to: 2 }.apply(&mut t));
        assert_eq!(presets(&t), ["B", "C", "A"]);
        assert!(TimelineEdit::RemoveCue(1).apply(&mut t));
        assert_eq!(presets(&t), ["B", "A"]);
    }

    // Advancing by timer needs a time on every cue: the ones without get the
    // default, the one with keeps its own.
    #[test]
    fn switching_to_timer_gives_every_cue_a_hold() {
        let mut t = timeline(AdvanceMode::Manual);
        assert!(TimelineEdit::SetAdvanceMode(AdvanceMode::Timer).apply(&mut t));
        assert_eq!(t.advance_mode, AdvanceMode::Timer);
        let holds: Vec<_> = t.cues.iter().map(|c| c.hold_secs).collect();
        assert_eq!(
            holds,
            [Some(DEFAULT_HOLD_SECS), Some(3.0), Some(DEFAULT_HOLD_SECS)]
        );

        let mut t = timeline(AdvanceMode::Manual);
        let beats = AdvanceMode::BeatSync { beats_per_cue: 4 };
        assert!(TimelineEdit::SetAdvanceMode(beats).apply(&mut t));
        assert_eq!(t.advance_mode, beats);
        assert_eq!(t.cues[0].hold_secs, None, "only Timer fills the holds in");
    }

    #[test]
    fn beats_per_cue_applies_only_while_advancing_by_beats() {
        let mut t = timeline(AdvanceMode::BeatSync { beats_per_cue: 4 });
        assert!(TimelineEdit::SetBeatsPerCue(16).apply(&mut t));
        assert_eq!(t.advance_mode, AdvanceMode::BeatSync { beats_per_cue: 16 });

        let mut t = timeline(AdvanceMode::Timer);
        assert!(!TimelineEdit::SetBeatsPerCue(16).apply(&mut t));
        assert_eq!(t.advance_mode, AdvanceMode::Timer);
    }

    #[test]
    fn loop_is_set_as_sent() {
        let mut t = timeline(AdvanceMode::Manual);
        assert!(TimelineEdit::SetLoop(true).apply(&mut t));
        assert!(t.loop_mode);
        assert!(TimelineEdit::SetLoop(false).apply(&mut t));
        assert!(!t.loop_mode);
    }
}
