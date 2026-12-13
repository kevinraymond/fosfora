//! Presets: load, save, copy and delete, and the transition a switch uses.

use super::UiCommand;
use crate::app::App;
use crate::preset::PresetStore;
use crate::scene::types::TransitionType;

#[derive(Debug, Clone, PartialEq)]
pub enum PresetCommand {
    /// Switch to the preset at this index, with the default transition.
    Load(usize),
    /// The transition a plain preset switch uses.
    SetTransition {
        kind: TransitionType,
        secs: f32,
        keep_moving: bool,
    },
    /// Save the current look under this name, replacing a user preset that
    /// already has it.
    Save(String),
    Delete(usize),
    /// Keep the look and stop calling it the current preset.
    Deselect,
    /// Clear every layer and start with no preset selected.
    New,
    /// Copy the preset at this index to a new user preset and load the copy.
    Copy(usize),
}

impl From<PresetCommand> for UiCommand {
    fn from(c: PresetCommand) -> Self {
        UiCommand::Preset(c)
    }
}

pub(super) fn apply(app: &mut App, command: PresetCommand) {
    match command {
        PresetCommand::Load(index) => app.switch_preset(index),
        PresetCommand::SetTransition {
            kind,
            secs,
            keep_moving,
        } => app.set_preset_transition(Some(kind), Some(secs), Some(keep_moving)),
        PresetCommand::Save(name) => app.save_preset(&name),
        PresetCommand::Delete(index) => {
            if let Err(e) = app.preset_store.delete(index) {
                log::error!("Failed to delete preset: {e}");
            }
        }
        PresetCommand::Deselect => deselect(&mut app.preset_store),
        PresetCommand::New => {
            deselect(&mut app.preset_store);
            app.clear_all_layers();
        }
        PresetCommand::Copy(source) => {
            let Some(name) = copy_name(&app.preset_store, source) else {
                return;
            };
            match app.preset_store.copy_preset(source, &name) {
                Ok(copy) => app.load_preset(copy),
                Err(e) => log::error!("Failed to copy preset: {e}"),
            }
        }
    }
}

fn deselect(store: &mut PresetStore) {
    store.current_preset = None;
    store.dirty = false;
}

/// A name no preset has yet for a copy of the preset at `source`: "Tide
/// Copy", then "Tide Copy 2", "Tide Copy 3". `None` when there is no preset
/// at `source`.
fn copy_name(store: &PresetStore, source: usize) -> Option<String> {
    let (source_name, _) = store.presets.get(source)?;
    let taken = |name: &str| store.presets.iter().any(|(n, _)| n == name);
    let base = format!("{source_name} Copy");
    if !taken(&base) {
        return Some(base);
    }
    // One more candidate than there are presets, so one of them is free.
    (2..=store.presets.len() + 2)
        .map(|n| format!("{base} {n}"))
        .find(|candidate| !taken(candidate))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(names: &[&str]) -> PresetStore {
        let preset: crate::preset::Preset =
            serde_json::from_str(r#"{"layers":[]}"#).expect("a minimal preset parses");
        PresetStore {
            presets: names
                .iter()
                .map(|n| (n.to_string(), preset.clone()))
                .collect(),
            current_preset: Some(0),
            dirty: true,
            builtin_count: 1,
        }
    }

    #[test]
    fn a_copy_takes_the_first_free_name() {
        let s = store(&["Tide", "Murmur"]);
        assert_eq!(copy_name(&s, 0).as_deref(), Some("Tide Copy"));
        let s = store(&["Tide", "Tide Copy"]);
        assert_eq!(copy_name(&s, 0).as_deref(), Some("Tide Copy 2"));
        let s = store(&["Tide", "Tide Copy", "Tide Copy 2", "Tide Copy 4"]);
        assert_eq!(copy_name(&s, 0).as_deref(), Some("Tide Copy 3"));
        // A copy of a copy is named after the copy.
        assert_eq!(copy_name(&s, 1).as_deref(), Some("Tide Copy Copy"));
    }

    #[test]
    fn a_copy_of_no_preset_has_no_name() {
        assert_eq!(copy_name(&store(&["Tide"]), 1), None);
    }

    #[test]
    fn deselecting_keeps_the_presets_and_clears_the_selection() {
        let mut s = store(&["Tide", "Murmur"]);
        deselect(&mut s);
        assert_eq!(s.current_preset, None);
        assert!(!s.dirty);
        assert_eq!(s.presets.len(), 2);
    }
}
