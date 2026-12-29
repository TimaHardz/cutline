//! Keyboard shortcuts the user can change. They are saved to
//! `shortcuts.json` next to the autosave.

use std::collections::BTreeMap;
use std::path::PathBuf;

use egui::{Event, Key, Modifiers};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Action {
    PlayPause,
    Play,
    Back5,
    FrameBack,
    FrameForward,
    SecondBack,
    SecondForward,
    ToStart,
    ToEnd,
    Split,
    Delete,
    Cut,
    Copy,
    Paste,
    Detach,
    AddText,
    AddMarker,
    MarkIn,
    MarkOut,
    ClearMarks,
    Undo,
    Redo,
    Save,
    SaveAs,
    Open,
    Export,
}

impl Action {
    pub const ALL: [Action; 26] = [
        Action::PlayPause,
        Action::Play,
        Action::Back5,
        Action::FrameBack,
        Action::FrameForward,
        Action::SecondBack,
        Action::SecondForward,
        Action::ToStart,
        Action::ToEnd,
        Action::Split,
        Action::Delete,
        Action::Cut,
        Action::Copy,
        Action::Paste,
        Action::Detach,
        Action::AddText,
        Action::AddMarker,
        Action::MarkIn,
        Action::MarkOut,
        Action::ClearMarks,
        Action::Undo,
        Action::Redo,
        Action::Save,
        Action::SaveAs,
        Action::Open,
        Action::Export,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Action::PlayPause => "Play / pause",
            Action::Play => "Play",
            Action::Back5 => "Back 5 seconds",
            Action::FrameBack => "Previous frame",
            Action::FrameForward => "Next frame",
            Action::SecondBack => "Back 1 second",
            Action::SecondForward => "Forward 1 second",
            Action::ToStart => "Go to start",
            Action::ToEnd => "Go to end",
            Action::Split => "Split at playhead",
            Action::Delete => "Delete clip",
            Action::Cut => "Cut clip",
            Action::Copy => "Copy clip",
            Action::Paste => "Paste at playhead",
            Action::Detach => "Detach audio",
            Action::AddText => "Add text",
            Action::AddMarker => "Add marker",
            Action::MarkIn => "Mark in",
            Action::MarkOut => "Mark out",
            Action::ClearMarks => "Clear marks",
            Action::Undo => "Undo",
            Action::Redo => "Redo",
            Action::Save => "Save project",
            Action::SaveAs => "Save project as",
            Action::Open => "Open project",
            Action::Export => "Export",
        }
    }

    fn defaults(self) -> &'static [&'static str] {
        match self {
            Action::PlayPause => &["Space", "K"],
            Action::Play => &["L"],
            Action::Back5 => &["J"],
            Action::FrameBack => &["Left"],
            Action::FrameForward => &["Right"],
            Action::SecondBack => &["Shift+Left"],
            Action::SecondForward => &["Shift+Right"],
            Action::ToStart => &["Home"],
            Action::ToEnd => &["End"],
            Action::Split => &["S"],
            Action::Delete => &["Delete", "Backspace"],
            Action::Cut => &["Ctrl+X"],
            Action::Copy => &["Ctrl+C"],
            Action::Paste => &["Ctrl+V"],
            Action::Detach => &["Ctrl+D"],
            Action::AddText => &["T"],
            Action::AddMarker => &["M"],
            Action::MarkIn => &["I"],
            Action::MarkOut => &["O"],
            Action::ClearMarks => &["Alt+X"],
            Action::Undo => &["Ctrl+Z"],
            Action::Redo => &["Ctrl+Y", "Ctrl+Shift+Z"],
            Action::Save => &["Ctrl+S"],
            Action::SaveAs => &["Ctrl+Shift+S"],
            Action::Open => &["Ctrl+O"],
            Action::Export => &["Ctrl+E"],
        }
    }
}

/// A key with modifiers, written like "Ctrl+Shift+Z".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Combo {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub key: Key,
}

impl Combo {
    pub fn parse(s: &str) -> Option<Self> {
        let mut c = Combo {
            ctrl: false,
            shift: false,
            alt: false,
            key: Key::A,
        };
        let mut key = None;
        for part in s.split('+').map(str::trim) {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "cmd" | "command" => c.ctrl = true,
                "shift" => c.shift = true,
                "alt" => c.alt = true,
                _ => key = Key::from_name(part),
            }
        }
        c.key = key?;
        Some(c)
    }

    pub fn from_event(key: Key, m: Modifiers) -> Self {
        Combo {
            ctrl: m.command || m.ctrl,
            shift: m.shift,
            alt: m.alt,
            key,
        }
    }

    fn modifiers(&self) -> Modifiers {
        let mut m = Modifiers::NONE;
        if self.ctrl {
            m |= Modifiers::COMMAND;
        }
        if self.shift {
            m |= Modifiers::SHIFT;
        }
        if self.alt {
            m |= Modifiers::ALT;
        }
        m
    }

    fn weight(&self) -> u8 {
        self.ctrl as u8 + self.shift as u8 + self.alt as u8
    }

    /// Short form for the UI, e.g. "Ctrl Shift Z", "←".
    pub fn display(&self) -> String {
        let key = match self.key {
            Key::ArrowLeft => "←",
            Key::ArrowRight => "→",
            Key::ArrowUp => "↑",
            Key::ArrowDown => "↓",
            Key::Delete => "Del",
            Key::Backspace => "Backspace",
            k => k.symbol_or_name(),
        };
        let mut out = String::new();
        if self.ctrl {
            out += "Ctrl ";
        }
        if self.shift {
            out += "Shift ";
        }
        if self.alt {
            out += "Alt ";
        }
        out + key
    }
}

impl std::fmt::Display for Combo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.ctrl {
            f.write_str("Ctrl+")?;
        }
        if self.shift {
            f.write_str("Shift+")?;
        }
        if self.alt {
            f.write_str("Alt+")?;
        }
        f.write_str(self.key.name())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Shortcuts {
    pub map: BTreeMap<Action, Vec<Combo>>,
}

impl Default for Shortcuts {
    fn default() -> Self {
        let map = Action::ALL
            .iter()
            .map(|&a| {
                let combos = a
                    .defaults()
                    .iter()
                    .filter_map(|s| Combo::parse(s))
                    .collect();
                (a, combos)
            })
            .collect();
        Self { map }
    }
}

/// The window layer reports Ctrl+X, Ctrl+C and Ctrl+V as clipboard events
/// instead of keys. Turns them back into keys so they work like any shortcut.
/// Only for when no text field has the keyboard.
pub fn clipboard_to_keys(events: &mut [Event]) {
    for e in events {
        let key = match e {
            Event::Cut => Key::X,
            Event::Copy => Key::C,
            Event::Paste(_) | Event::PasteImage(_) => Key::V,
            _ => continue,
        };
        *e = Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::CTRL | Modifiers::COMMAND,
        };
    }
}

fn file() -> Option<PathBuf> {
    crate::project::autosave_path().map(|p| p.with_file_name("shortcuts.json"))
}

impl Shortcuts {
    /// Saved shortcuts; actions missing from the file keep their defaults.
    pub fn load() -> Self {
        let saved: Option<BTreeMap<Action, Vec<String>>> = file()
            .and_then(|f| std::fs::read(f).ok())
            .and_then(|b| serde_json::from_slice(&b).ok());
        Self::with_saved(saved.unwrap_or_default())
    }

    fn with_saved(saved: BTreeMap<Action, Vec<String>>) -> Self {
        let mut out = Self::default();
        let saved: BTreeMap<Action, Vec<Combo>> = saved
            .into_iter()
            .map(|(a, cs)| (a, cs.iter().filter_map(|s| Combo::parse(s)).collect()))
            .collect();
        // An action added by an update must not share a key the user already
        // gave to something else.
        let taken: Vec<Combo> = saved.values().flatten().copied().collect();
        for (a, cs) in out.map.iter_mut() {
            if !saved.contains_key(a) {
                cs.retain(|c| !taken.contains(c));
            }
        }
        out.map.extend(saved);
        out
    }

    pub fn save(&self) {
        let Some(path) = file() else { return };
        let text: BTreeMap<Action, Vec<String>> = self
            .map
            .iter()
            .map(|(a, cs)| (*a, cs.iter().map(Combo::to_string).collect()))
            .collect();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_vec_pretty(&text) {
            let _ = std::fs::write(path, json);
        }
    }

    pub fn get(&self, a: Action) -> &[Combo] {
        self.map.get(&a).map_or(&[], Vec::as_slice)
    }

    /// "Ctrl S" style text for an action, or "" when it has no key.
    pub fn text(&self, a: Action) -> String {
        self.get(a)
            .iter()
            .map(Combo::display)
            .collect::<Vec<_>>()
            .join("  /  ")
    }

    /// Gives `action` this one key, taking it away from any other action.
    /// Returns the action that had it before, if any.
    pub fn assign(&mut self, action: Action, combo: Combo) -> Option<Action> {
        let mut was = None;
        for (a, cs) in self.map.iter_mut() {
            if *a != action && cs.contains(&combo) {
                cs.retain(|c| *c != combo);
                was = Some(*a);
            }
        }
        self.map.insert(action, vec![combo]);
        was
    }

    /// Actions whose keys were pressed this frame. Combos with more
    /// modifiers are checked first, so Shift+← doesn't also count as ←.
    pub fn pressed(&self, ctx: &egui::Context) -> Vec<Action> {
        let mut all: Vec<(Action, Combo)> = self
            .map
            .iter()
            .flat_map(|(a, cs)| cs.iter().map(move |c| (*a, *c)))
            .collect();
        all.sort_by_key(|(_, c)| std::cmp::Reverse(c.weight()));
        let mut out = Vec::new();
        ctx.input_mut(|i| {
            clipboard_to_keys(&mut i.events);
            for (a, c) in all {
                if i.consume_key(c.modifiers(), c.key) && !out.contains(&a) {
                    out.push(a);
                }
            }
        });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_prints_combos() {
        let c = Combo::parse("Ctrl+Shift+Z").unwrap();
        assert!(c.ctrl && c.shift && !c.alt && c.key == Key::Z);
        assert_eq!(c.to_string(), "Ctrl+Shift+Z");
        assert_eq!(Combo::parse(&c.to_string()), Some(c));
        assert_eq!(Combo::parse("Left").unwrap().display(), "←");
        assert!(Combo::parse("Ctrl+Nope").is_none());
        // Every default parses.
        let d = Shortcuts::default();
        for a in Action::ALL {
            assert_eq!(d.get(a).len(), a.defaults().len(), "{a:?}");
        }
    }

    #[test]
    fn new_actions_dont_steal_saved_keys() {
        let saved = BTreeMap::from([(Action::Split, vec!["M".to_string()])]);
        let s = Shortcuts::with_saved(saved);
        assert_eq!(s.get(Action::Split), &[Combo::parse("M").unwrap()]);
        assert!(s.get(Action::AddMarker).is_empty());
        assert_eq!(s.get(Action::Undo).len(), 1);
    }

    #[test]
    fn clipboard_events_trigger_shortcuts() {
        let ctx = egui::Context::default();
        let s = Shortcuts::default();
        for (event, action) in [
            (Event::Cut, Action::Cut),
            (Event::Copy, Action::Copy),
            (Event::Paste("x".into()), Action::Paste),
        ] {
            ctx.input_mut(|i| i.events = vec![event]);
            assert_eq!(s.pressed(&ctx), [action]);
        }
    }

    #[test]
    fn assigning_a_taken_key_moves_it() {
        let mut s = Shortcuts::default();
        let space = Combo::parse("Space").unwrap();
        assert_eq!(s.assign(Action::Split, space), Some(Action::PlayPause));
        assert_eq!(s.get(Action::Split), &[space]);
        assert!(!s.get(Action::PlayPause).contains(&space));
        // K still plays.
        assert_eq!(s.get(Action::PlayPause).len(), 1);
    }
}
