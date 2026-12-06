//! Side panels: two docks, left and right, around the main area. Each dock
//! holds some panels and shows one at a time. Panels can move between docks;
//! the layout is saved with the rest of the app state.

use serde_json::{Value, json};

use crate::ui::IconName;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PanelKind {
    Sessions,
    Files,
    File,
    Diff,
    Overview,
    Browser,
}

impl PanelKind {
    pub const ALL: [PanelKind; 6] = [
        PanelKind::Sessions,
        PanelKind::Files,
        PanelKind::File,
        PanelKind::Diff,
        PanelKind::Overview,
        PanelKind::Browser,
    ];

    fn key(self) -> &'static str {
        match self {
            PanelKind::Sessions => "sessions",
            PanelKind::Files => "files",
            PanelKind::File => "file",
            PanelKind::Diff => "diff",
            PanelKind::Overview => "overview",
            PanelKind::Browser => "browser",
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.key() == key)
    }

    pub fn title(self) -> &'static str {
        match self {
            PanelKind::Sessions => "Projects",
            PanelKind::Files => "Files",
            PanelKind::File => "File",
            PanelKind::Diff => "Changes",
            PanelKind::Overview => "Overview",
            PanelKind::Browser => "Browser",
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            PanelKind::Sessions => IconName::Message,
            PanelKind::Files => IconName::Folder,
            PanelKind::File => IconName::File,
            PanelKind::Diff => IconName::Diff,
            PanelKind::Overview => IconName::Info,
            PanelKind::Browser => IconName::Eye,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockSide {
    Left,
    Right,
}

impl DockSide {
    pub fn other(self) -> Self {
        match self {
            DockSide::Left => DockSide::Right,
            DockSide::Right => DockSide::Left,
        }
    }

    fn key(self) -> &'static str {
        match self {
            DockSide::Left => "left",
            DockSide::Right => "right",
        }
    }
}

pub struct Dock {
    pub panels: Vec<PanelKind>,
    pub active: Option<PanelKind>,
    pub open: bool,
    /// The right dock's width as a share of the window: the user's preference,
    /// not the width drawn. `Docks::widths` cuts it to the limits without
    /// overwriting it. The left dock ignores this field: its width is fixed.
    pub share: f32,
}

/// The left dock's width, the same on every window.
pub const LEFT_WIDTH: f32 = 300.;

/// The left dock steps aside when the chat would get less than this share of
/// the window: a fixed width cannot shrink, so it leaves instead.
pub const CHAT_MIN_SHARE: f32 = 0.40;

/// The right dock's narrowest, as a share of the window.
pub const RIGHT_MIN_SHARE: f32 = 0.14;

/// The right dock's share of the window: half of what the left dock leaves,
/// cut so the chat keeps `CHAT_MIN_SHARE` — otherwise dragging the right dock
/// wide would trip the rule that hides the left one mid-drag. Alone it takes
/// half the window.
pub fn right_share(preference: f32, viewport: f32, left_shown: bool) -> f32 {
    let cap = if left_shown {
        let left = (LEFT_WIDTH / viewport.max(1.)).min(1.);
        ((1. - left) / 2.).min(1. - CHAT_MIN_SHARE - left)
    } else {
        0.50
    };
    preference.min(cap).max(RIGHT_MIN_SHARE)
}

impl Dock {
    /// Open and holding something to show.
    pub fn is_shown(&self) -> bool {
        self.open && self.active.is_some()
    }

    fn fix_active(&mut self) {
        if !self.active.is_some_and(|kind| self.panels.contains(&kind)) {
            self.active = self.panels.first().copied();
        }
    }
}

pub struct Docks {
    pub left: Dock,
    pub right: Dock,
}

impl Default for Docks {
    /// Projects on the left as before; files, changes and the overview on the
    /// right, closed until asked for.
    fn default() -> Self {
        Self {
            left: Dock {
                panels: vec![PanelKind::Sessions],
                active: Some(PanelKind::Sessions),
                open: true,
                share: 0.14,
            },
            right: Dock {
                panels: vec![
                    PanelKind::Files,
                    PanelKind::File,
                    PanelKind::Diff,
                    PanelKind::Overview,
                    PanelKind::Browser,
                ],
                active: Some(PanelKind::Files),
                open: false,
                share: 0.19,
            },
        }
    }
}

impl Docks {
    pub fn dock(&self, side: DockSide) -> &Dock {
        match side {
            DockSide::Left => &self.left,
            DockSide::Right => &self.right,
        }
    }

    pub fn dock_mut(&mut self, side: DockSide) -> &mut Dock {
        match side {
            DockSide::Left => &mut self.left,
            DockSide::Right => &mut self.right,
        }
    }

    pub fn side_of(&self, kind: PanelKind) -> DockSide {
        if self.left.panels.contains(&kind) {
            DockSide::Left
        } else {
            DockSide::Right
        }
    }

    /// Pixel widths of the docks on a window `viewport` wide. A zero means the
    /// dock draws nothing: the left one leaves as soon as the chat would get
    /// less than `CHAT_MIN_SHARE`, and the right one widens to half the window
    /// once it is alone.
    pub fn widths(&self, viewport: f32) -> (f32, f32) {
        self.widths_for(viewport, self.left.is_shown())
    }

    /// Like `widths`, with the left dock's visibility chosen by the caller:
    /// the Settings page keeps its section list on the left even while the
    /// Sessions dock is closed.
    pub fn widths_for(&self, viewport: f32, left_shown: bool) -> (f32, f32) {
        let viewport = viewport.max(1.);
        let right = self.right_width(viewport, left_shown);
        let left = if left_shown && viewport - right - LEFT_WIDTH >= CHAT_MIN_SHARE * viewport {
            LEFT_WIDTH
        } else {
            0.
        };
        // The sidebar stepped aside, so the right dock is on its own.
        let right = if left_shown && left == 0. {
            self.right_width(viewport, false)
        } else {
            right
        };
        (left, right)
    }

    fn right_width(&self, viewport: f32, left_shown: bool) -> f32 {
        if !self.right.is_shown() {
            return 0.;
        }
        right_share(self.right.share, viewport, left_shown) * viewport
    }

    pub fn is_visible(&self, kind: PanelKind) -> bool {
        let dock = self.dock(self.side_of(kind));
        dock.open && dock.active == Some(kind)
    }

    /// Opens the panel's dock with the panel in front.
    pub fn show(&mut self, kind: PanelKind) {
        let dock = self.dock_mut(self.side_of(kind));
        dock.open = true;
        dock.active = Some(kind);
    }

    pub fn move_panel(&mut self, kind: PanelKind, to: DockSide) {
        let from = self.side_of(kind);
        if from == to {
            return;
        }
        self.dock_mut(from).panels.retain(|panel| *panel != kind);
        self.dock_mut(from).fix_active();
        let dock = self.dock_mut(to);
        dock.panels.push(kind);
        dock.active = Some(kind);
        dock.open = true;
    }

    pub fn to_json(&self) -> Value {
        let dock = |dock: &Dock| {
            json!({
                "panels": dock.panels.iter().map(|kind| kind.key()).collect::<Vec<_>>(),
                "active": dock.active.map(PanelKind::key),
                "open": dock.open,
                "width": dock.share,
            })
        };
        json!({ "left": dock(&self.left), "right": dock(&self.right) })
    }

    /// Reads a saved layout. Unknown panels are dropped and panels missing
    /// from it (added in a newer version) go where the default puts them.
    /// `window_width` turns a width saved as pixels by an older build into a
    /// share; the result is kept as the preference, the limits are not applied.
    pub fn from_json(value: &Value, window_width: f32) -> Self {
        let mut docks = Docks::default();
        if !value.is_object() {
            return docks;
        }
        let mut placed = Vec::new();
        for side in [DockSide::Left, DockSide::Right] {
            let saved = &value[side.key()];
            let dock = docks.dock_mut(side);
            dock.panels = saved["panels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|key| PanelKind::from_key(key.as_str()?))
                .filter(|kind| !placed.contains(kind))
                .collect();
            placed.extend(dock.panels.iter().copied());
            dock.active = saved["active"].as_str().and_then(PanelKind::from_key);
            if let Some(open) = saved["open"].as_bool() {
                dock.open = open;
            }
            if let Some(width) = saved["width"].as_f64() {
                let width = width as f32;
                // A share is at most 1, a pixel width never is.
                dock.share = if width > 1. {
                    width / window_width.max(1.)
                } else {
                    width
                }
                .clamp(0., 1.);
            }
        }
        let defaults = Docks::default();
        for kind in PanelKind::ALL {
            if !placed.contains(&kind) {
                docks.dock_mut(defaults.side_of(kind)).panels.push(kind);
            }
        }
        docks.left.fix_active();
        docks.right.fix_active();
        docks
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_round_trips() {
        let mut docks = Docks::default();
        docks.move_panel(PanelKind::Sessions, DockSide::Right);
        docks.right.share = 0.29;
        let restored = Docks::from_json(&docks.to_json(), 1440.);
        assert!(restored.left.panels.is_empty());
        assert_eq!(restored.left.active, None);
        assert_eq!(
            restored.right.panels,
            vec![
                PanelKind::Files,
                PanelKind::File,
                PanelKind::Diff,
                PanelKind::Overview,
                PanelKind::Browser,
                PanelKind::Sessions
            ]
        );
        assert_eq!(restored.right.active, Some(PanelKind::Sessions));
        assert_eq!(restored.right.share, 0.29);
    }

    #[test]
    fn a_width_saved_in_pixels_becomes_a_share_of_the_window() {
        let saved = json!({
            "left": { "panels": ["sessions"], "active": "sessions", "open": true, "width": 272. },
            "right": { "panels": ["files"], "active": "files", "open": true, "width": 720. },
        });
        let docks = Docks::from_json(&saved, 1440.);
        assert_eq!(docks.left.share, 0.18888889);
        assert_eq!(docks.right.share, 0.5);
    }

    #[test]
    fn the_left_dock_is_the_same_width_on_every_window() {
        let docks = Docks::default();
        assert_eq!(docks.widths(1000.).0, LEFT_WIDTH);
        assert_eq!(docks.widths(2600.).0, LEFT_WIDTH);
    }

    #[test]
    fn the_right_dock_takes_half_of_what_the_sidebar_leaves() {
        let mut docks = Docks::default();
        docks.right.open = true;
        docks.right.share = 1.;
        // 2000 px: the sidebar takes 300, and half of the rest is 850. The chat
        // keeps 40%, which is more than the other half would leave... it does
        // not: 2000 - 300 - 850 = 850, so the half rule and the floor agree.
        assert_eq!(docks.widths(2000.).1, 850.);
        // Alone, the right dock takes half the window.
        docks.left.open = false;
        assert_eq!(docks.widths(2000.).1, 1000.);
    }

    #[test]
    fn the_saved_share_is_kept_though_the_limits_cut_it_down() {
        let mut docks = Docks::default();
        docks.left.open = false;
        docks.right.open = true;
        docks.right.share = 0.5;
        assert_eq!(docks.widths(2000.).1, 1000.);
        // The sidebar takes its room back: the right dock draws half of what is
        // left but keeps the half the user picked, and shows all of it when the
        // sidebar goes.
        docks.left.open = true;
        assert_eq!(docks.widths(2000.).1, 850.);
        assert_eq!(docks.right.share, 0.5);
        docks.left.open = false;
        assert_eq!(docks.widths(2000.).1, 1000.);
    }

    #[test]
    fn the_left_dock_steps_aside_when_the_chat_needs_the_room() {
        let mut docks = Docks::default();
        docks.right.open = true;
        docks.right.share = 0.2;
        // 2000 px: the chat keeps more than its 40%, so the sidebar stays.
        assert_eq!(docks.widths(2000.), (LEFT_WIDTH, 400.));
        // 600 px: even the right dock's minimum would leave 216 px of chat,
        // under the 240 px the chat wants, so the sidebar steps aside.
        assert_eq!(docks.widths(600.), (0., 120.));
        // Widened to half: alone, the right dock may take its preference.
        docks.right.share = 0.5;
        assert_eq!(docks.widths(600.), (0., 300.));
    }

    #[test]
    fn a_hidden_dock_draws_nothing() {
        let mut docks = Docks::default();
        docks.left.open = false;
        assert_eq!(docks.widths(1440.), (0., 0.));
    }

    #[test]
    fn missing_and_duplicate_panels_are_fixed() {
        let saved = json!({
            "left": { "panels": ["files", "bogus"], "active": "diff", "open": true },
            "right": { "panels": ["files"], "open": false },
        });
        let docks = Docks::from_json(&saved, 1440.);
        assert_eq!(
            docks.left.panels,
            vec![PanelKind::Files, PanelKind::Sessions]
        );
        assert_eq!(docks.left.active, Some(PanelKind::Files));
        assert_eq!(
            docks.right.panels,
            vec![
                PanelKind::File,
                PanelKind::Diff,
                PanelKind::Overview,
                PanelKind::Browser
            ]
        );
        // The saved dock had no active panel, so it takes the first one.
        assert_eq!(docks.right.active, Some(PanelKind::File));
    }

    #[test]
    fn the_right_dock_shows_the_overview_after_changes() {
        assert_eq!(
            Docks::default().right.panels,
            vec![
                PanelKind::Files,
                PanelKind::File,
                PanelKind::Diff,
                PanelKind::Overview,
                PanelKind::Browser
            ]
        );
    }

    #[test]
    fn moving_the_last_panel_empties_the_dock() {
        let mut docks = Docks::default();
        docks.move_panel(PanelKind::Sessions, DockSide::Right);
        assert!(!docks.left.is_shown());
        assert!(docks.is_visible(PanelKind::Sessions));
        docks.move_panel(PanelKind::Sessions, DockSide::Left);
        assert_eq!(docks.right.active, Some(PanelKind::Files));
    }
}
