//! User settings, saved as JSON in the app's config directory.

use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub type Shared = Arc<RwLock<Config>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    Dit,
    Dah,
    Straight,
    Backspace,
    Space,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Keys {
    pub dit: String,
    pub dah: String,
    pub straight: String,
    pub backspace: String,
    pub space: String,
}

impl Role {
    pub const ALL: [Role; 5] = [Role::Dit, Role::Dah, Role::Straight, Role::Space, Role::Backspace];

    pub fn id(self) -> &'static str {
        match self {
            Role::Dit => "dit",
            Role::Dah => "dah",
            Role::Straight => "straight",
            Role::Backspace => "backspace",
            Role::Space => "space",
        }
    }

    pub fn from_id(id: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|r| r.id() == id)
    }

    pub fn label(self) -> &'static str {
        match self {
            Role::Dit => "Dit",
            Role::Dah => "Dah",
            Role::Straight => "Straight key",
            Role::Backspace => "Delete",
            Role::Space => "Space",
        }
    }
}

impl Keys {
    pub fn get(&self, role: Role) -> &str {
        match role {
            Role::Dit => &self.dit,
            Role::Dah => &self.dah,
            Role::Straight => &self.straight,
            Role::Backspace => &self.backspace,
            Role::Space => &self.space,
        }
    }

    pub fn set(&mut self, role: Role, key: String) {
        match role {
            Role::Dit => self.dit = key,
            Role::Dah => self.dah = key,
            Role::Straight => self.straight = key,
            Role::Backspace => self.backspace = key,
            Role::Space => self.space = key,
        }
    }
}

impl Default for Keys {
    fn default() -> Self {
        Keys {
            dit: "left".into(),
            dah: "right".into(),
            straight: "down".into(),
            backspace: "up".into(),
            space: "down".into(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// "paddle" | "straight" | "both"
    pub mode: String,
    /// What turns Morse keying on: "caps" (Caps Lock on), "toggle" (a key
    /// press flips it), or "always".
    pub activate: String,
    pub toggle_key: String,
    pub wpm: u32,
    /// Silence, in dit lengths, that ends a letter.
    pub letter_gap: f64,
    /// Type a space when nothing has been keyed for this long after a
    /// letter appears. 0 = never.
    pub auto_space_ms: u64,
    pub hold_repeat: bool,
    pub hold_delay_ms: u64,
    /// What pressing both paddles together does: "space" types a space;
    /// "iambic_a" and "iambic_b" alternate dits and dahs. In mode B, letting
    /// go of both paddles during an element adds one more, opposite element.
    pub squeeze: String,
    /// How long both paddles must stay down together before a space is typed.
    pub squeeze_ms: u64,
    pub upper: bool,
    /// Show the elements keyed so far in a small on-screen overlay.
    pub show_overlay: bool,
    pub sidetone: bool,
    pub tone_hz: u32,
    /// 0-100
    pub volume: u32,
    /// Serial port of a K1EL WinKeyer to take keying from. Empty = none.
    pub winkeyer_port: String,
    /// Swap the dit and dah contacts of the keyer's paddle.
    pub winkeyer_reverse: bool,
    pub keys: Keys,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            mode: "paddle".into(),
            activate: "caps".into(),
            toggle_key: String::new(),
            wpm: 18,
            letter_gap: 8.0,
            auto_space_ms: 0,
            hold_repeat: true,
            hold_delay_ms: 250,
            squeeze: "space".into(),
            squeeze_ms: 200,
            upper: false,
            show_overlay: true,
            sidetone: true,
            tone_hz: 600,
            volume: 50,
            winkeyer_port: String::new(),
            winkeyer_reverse: false,
            keys: Keys::default(),
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Config {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, json);
        }
    }

    pub fn is_toggle_key(&self, key: &str) -> bool {
        self.activate == "toggle" && !self.toggle_key.is_empty() && self.toggle_key == key
    }

    /// One dit.
    pub fn unit(&self) -> Duration {
        Duration::from_secs_f64(1.2 / self.wpm.max(1) as f64)
    }

    pub fn units(&self, n: f64) -> Duration {
        self.unit().mul_f64(n.max(0.0))
    }

    /// Which role, if any, a named key plays in the current mode. When two
    /// roles share a key, keying roles win over space and backspace.
    pub fn role_for(&self, key: &str) -> Option<Role> {
        let paddle = self.mode == "paddle" || self.mode == "both";
        let straight = self.mode == "straight" || self.mode == "both";
        if paddle && key == self.keys.dah {
            Some(Role::Dah)
        } else if paddle && key == self.keys.dit {
            Some(Role::Dit)
        } else if straight && key == self.keys.straight {
            Some(Role::Straight)
        } else if key == self.keys.backspace {
            Some(Role::Backspace)
        } else if key == self.keys.space {
            Some(Role::Space)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn down_is_space_in_paddle_and_straight_key_otherwise() {
        let mut c = Config::default();
        assert_eq!(c.role_for("down"), Some(Role::Space));
        assert_eq!(c.role_for("left"), Some(Role::Dit));
        c.mode = "straight".into();
        assert_eq!(c.role_for("down"), Some(Role::Straight));
        assert_eq!(c.role_for("left"), None);
        c.mode = "both".into();
        assert_eq!(c.role_for("down"), Some(Role::Straight));
        assert_eq!(c.role_for("right"), Some(Role::Dah));
        assert_eq!(c.role_for("up"), Some(Role::Backspace));
    }
}
