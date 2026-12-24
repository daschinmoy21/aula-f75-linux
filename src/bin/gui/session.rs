//! What is being edited, where it is saved, and how it gets to the keyboard. No UI in here, so
//! the tests can run it against a fake keyboard.
//!
//! A file only says what it contains, never what the keyboard holds. Apply therefore compares the
//! edits with a fresh read of the keyboard instead of remembering what was loaded or sent before.
use anyhow::{Context, Result};
use aula_f75::devices::Device;
use aula_f75::types::{Color, Effect, EffectColor, Key, KeyLayer};
use aula_f75::utils::{extract_color_from_lights, parse_hex};
use aula_f75::{
    DEFAULT_CONFIG, KeysWrapper, parse_config, parse_profile, serialize_profile_with_color,
    validate_keys,
};
use std::path::{Path, PathBuf};

type Connect = Box<dyn Fn() -> Result<Box<dyn Device>>>;

pub struct Session {
    pub keys: Vec<Key>,
    /// Index into `keys`.
    pub selected: Option<usize>,
    pub effect: Effect,
    /// `effect` was chosen or loaded, and not applied yet.
    pub effect_dirty: bool,
    pub effect_color: EffectColor,
    pub effect_color_dirty: bool,
    /// Effect last read from or applied to the keyboard.
    device_effect: Effect,
    pub path: PathBuf,
    pub profiles: Vec<String>,
    pub active_profile: Option<String>,
    pub battery: Option<(u8, bool)>,
    pub connected: bool,
    pub status: String,
    connect: Connect,
}

/// Where named profiles live, next to the default config file.
fn profiles_dir(config: &Path) -> PathBuf {
    config
        .parent()
        .map(|p| p.join("profiles"))
        .unwrap_or_else(|| PathBuf::from("profiles"))
}

fn list_profiles(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            (p.extension()? == "toml").then(|| p.file_stem()?.to_str().map(str::to_owned))?
        })
        .collect();
    v.sort();
    v
}

fn read_profile(path: &Path) -> Result<KeysWrapper> {
    parse_profile(&std::fs::read_to_string(path)?)
}

fn bundled_defaults() -> KeysWrapper {
    parse_profile(DEFAULT_CONFIG).expect("bundled default config")
}

fn unknown_effect_color() -> EffectColor {
    EffectColor {
        color: Color::create(255, 255, 255),
        rainbow: true,
    }
}

impl Session {
    pub fn new(path: PathBuf, connect: Connect) -> Self {
        let (profile, status) = match std::fs::read_to_string(&path).map(|s| parse_profile(&s)) {
            Ok(Ok(p)) => (p, format!("Loaded {}", path.display())),
            Ok(Err(e)) => (
                bundled_defaults(),
                format!(
                    "Invalid config ({}): {e:#}; showing bundled defaults",
                    path.display()
                ),
            ),
            Err(e) => (
                bundled_defaults(),
                format!(
                    "Could not read {}: {e}; showing bundled defaults",
                    path.display()
                ),
            ),
        };
        let mut s = Self {
            keys: Vec::new(),
            selected: None,
            effect: Effect::Off,
            effect_dirty: false,
            effect_color: unknown_effect_color(),
            effect_color_dirty: false,
            device_effect: Effect::Off,
            profiles: list_profiles(&profiles_dir(&path)),
            path,
            active_profile: None,
            battery: None,
            connected: false,
            status: String::new(),
            connect,
        };
        s.load(profile);
        s.status = status;
        if s.connected {
            // The keyboard is the source of truth: show what it is actually doing.
            match s.read() {
                Ok(()) => s.status = "Loaded current keymap + colours from keyboard".into(),
                Err(e) => s.status += &format!("; could not read the keyboard: {e:#}"),
            }
        }
        s
    }

    /// Replace all edits with a file's contents, pending until applied.
    fn load(&mut self, profile: KeysWrapper) {
        self.keys = profile.keys;
        self.selected = None;
        let effect = profile.effect.and_then(|e| Effect::try_from(e).ok());
        self.effect_dirty = effect.is_some();
        self.effect = effect.unwrap_or(self.device_effect);
        self.effect_color_dirty = profile.effect_color.is_some();
        self.effect_color = profile.effect_color.unwrap_or_else(unknown_effect_color);
        self.refresh_device();
    }

    pub fn choose_effect(&mut self, effect: Effect) {
        self.effect = effect;
        if effect.supports_color() && !self.effect_color_dirty {
            match (self.connect)().and_then(|d| d.get_effect_color(effect)) {
                Ok(color) => self.effect_color = color,
                Err(e) => self.status = format!("Could not read effect colour: {e:#}"),
            }
        }
        self.effect_dirty = true;
    }

    /// Re-read battery and (unless you have an unapplied choice) the current lighting effect.
    pub fn refresh_device(&mut self) {
        let Ok(d) = (self.connect)() else {
            self.battery = None;
            self.connected = false;
            return;
        };
        self.connected = true;
        self.battery = d.fetch_battery().ok().map(|b| (b.level, b.charging));
        if let Ok(info) = d.get_basic_info() {
            self.device_effect = info.light_mode;
            if !self.effect_dirty {
                self.effect = info.light_mode;
            }
        }
        if self.effect.supports_color() && !self.effect_color_dirty {
            if let Ok(color) = d.get_effect_color(self.effect) {
                self.effect_color = color;
            }
        }
    }

    fn profile_path(&self, profile: Option<&str>) -> PathBuf {
        match profile {
            Some(n) => profiles_dir(&self.path).join(format!("{n}.toml")),
            None => self.path.clone(),
        }
    }

    /// File that Save/Reload act on: the active profile, else the default config.
    fn current_path(&self) -> PathBuf {
        self.profile_path(self.active_profile.as_deref())
    }

    fn write_to(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let color = self
            .effect
            .supports_color()
            .then(|| self.effect_color.clone());
        let s = serialize_profile_with_color(&self.keys, Some(self.effect as u16), color)?;
        Ok(std::fs::write(path, s)?)
    }

    pub fn save(&mut self) {
        let path = self.current_path();
        self.status = match self.write_to(&path) {
            Ok(()) => format!("Saved {}", path.display()),
            Err(e) => format!("Save failed: {e}"),
        };
    }

    /// Discard unsaved edits: re-read the current file from disk and re-check the keyboard.
    pub fn reload(&mut self) {
        let path = self.current_path();
        self.refresh_profiles();
        match read_profile(&path) {
            Ok(p) => {
                self.load(p);
                self.status = format!("Reloaded {}: press Apply to send it", path.display());
            }
            Err(e) => {
                self.refresh_device();
                self.status = format!("Reload failed ({}): {e:#}", path.display());
            }
        }
    }

    fn refresh_profiles(&mut self) {
        self.profiles = list_profiles(&profiles_dir(&self.path));
    }

    /// Switch to the default config. If it can't be loaded, stay on the current profile, so its
    /// keys can't be saved over the default config.
    pub fn load_default(&mut self) {
        self.refresh_profiles();
        let (profile, status) = if self.path.exists() {
            match read_profile(&self.path) {
                Ok(p) => (p, format!("Loaded {}", self.path.display())),
                Err(e) => {
                    self.status = format!("Could not load {}: {e:#}", self.path.display());
                    return;
                }
            }
        } else {
            (
                bundled_defaults(),
                format!("Loaded bundled defaults (no {})", self.path.display()),
            )
        };
        self.active_profile = None;
        self.load(profile);
        self.status = format!("{status}: press Apply to send it");
    }

    pub fn load_profile(&mut self, name: &str) {
        match read_profile(&self.profile_path(Some(name))) {
            Ok(p) => {
                self.active_profile = Some(name.to_string());
                self.load(p);
                self.status = format!("Loaded profile \"{name}\": press Apply to send it");
            }
            Err(e) => self.status = format!("Could not load profile \"{name}\": {e:#}"),
        }
    }

    pub fn create_profile(&mut self, raw: &str) {
        let name: String = raw
            .trim()
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
            .collect();
        let name = if name.is_empty() {
            format!("Profile {}", self.profiles.len() + 1)
        } else {
            name
        };
        self.status = match self.write_to(&self.profile_path(Some(&name))) {
            Ok(()) => {
                self.active_profile = Some(name.clone());
                self.refresh_profiles();
                format!("Saved profile \"{name}\"")
            }
            Err(e) => format!("Could not save profile: {e}"),
        };
    }

    pub fn delete_profile(&mut self) {
        let Some(name) = self.active_profile.take() else {
            return;
        };
        self.status = match std::fs::remove_file(self.profile_path(Some(&name))) {
            Ok(()) => format!("Deleted profile \"{name}\""),
            Err(e) => format!("Could not delete profile: {e}"),
        };
        self.refresh_profiles();
    }

    /// Switch the key codes to a preset layout, keeping each key's colour.
    pub fn apply_layout(&mut self, preset: &str) {
        let Ok(p) = parse_config(preset) else { return };
        for k in &mut self.keys {
            if let Some(src) = p.iter().find(|s| s.light_pos == k.light_pos) {
                k.value = src.value.clone();
                k.name = src.name.clone();
            }
        }
        self.status = "Layout changed: press Apply to send it".into();
    }

    /// Write only what differs from the keyboard: key codes, per-key colours and/or the effect.
    pub fn apply(&mut self) {
        // Before connecting: opening the device already sends it a request.
        if let Err(e) = validate_keys(&self.keys) {
            self.status = format!("Apply failed: {e:#}");
            return;
        }
        let mut sent = Vec::new();
        let result = self.send_changes(&mut sent);
        let sent = sent.join(", ");
        self.status = match result {
            Ok(()) if sent.is_empty() => "Nothing to apply: the keyboard already matches".into(),
            Ok(()) => format!("Applied: {sent}"),
            Err(e) => {
                self.refresh_device();
                if sent.is_empty() {
                    format!("Apply failed: {e:#}")
                } else {
                    format!("Apply failed after sending {sent}: {e:#}")
                }
            }
        };
        if self.keys.iter().any(|k| k.layer != KeyLayer::Normal) {
            self.status += " (Fn-layer keys are not sent: not supported yet)";
        }
    }

    /// Each part is reported in `sent`, and no longer pending, only once the keyboard took it.
    fn send_changes(&mut self, sent: &mut Vec<&'static str>) -> Result<()> {
        let d = (self.connect)()?;
        let keymap = d
            .get_keys(KeyLayer::Normal)
            .context("Cannot read current keymap; refusing to write")?;
        let lights = d
            .get_custom_light()
            .context("Cannot read current custom lighting; refusing to write")?;
        let (mut keys_changed, mut colours_changed) = (false, false);
        for k in self.keys.iter().filter(|k| k.layer == KeyLayer::Normal) {
            let value = parse_hex(&k.value)?.to_be_bytes();
            keys_changed |= keymap.get(k.pos..k.pos + 4) != Some(value.as_slice());
            let c = extract_color_from_lights(&lights, k.light_pos);
            colours_changed |= (c.r, c.g, c.b) != (k.color.r, k.color.g, k.color.b);
        }
        if keys_changed {
            d.set_keys(KeyLayer::Normal, &self.keys)?;
            sent.push("keys");
        }
        if colours_changed {
            d.set_custom_light(&self.keys)?;
            sent.push("per-key colours");
            // Writing the colour table also switches the keyboard to Custom.
            self.device_effect = Effect::Custom;
            if !self.effect_dirty {
                self.effect = Effect::Custom;
            }
        }
        if self.effect_dirty {
            if self.effect.supports_color() {
                if !self.effect_color_dirty {
                    // Not picked by the user or the file: keep the keyboard's own.
                    self.effect_color = d.get_effect_color(self.effect)?;
                }
                d.set_effect_color(self.effect, &self.effect_color)?;
            } else {
                d.set_light_mode(self.effect)?;
            }
            sent.push("effect");
            self.device_effect = self.effect;
            self.effect_dirty = false;
            self.effect_color_dirty = false;
        }
        Ok(())
    }

    pub fn read_from_keyboard(&mut self) {
        self.status = match self.read() {
            Ok(()) => "Read keymap + colours from keyboard".into(),
            Err(e) => format!("Read failed: {e:#}"),
        };
    }

    /// Discard all edits in favour of what the keyboard holds. A failed read discards nothing.
    fn read(&mut self) -> Result<()> {
        let d = (self.connect)()?;
        let keys = d.fetch_keys_layer(KeyLayer::Normal, &[], &self.keys)?;
        self.device_effect = d.get_basic_info()?.light_mode;
        self.keys = keys;
        self.selected = None;
        self.effect = self.device_effect;
        self.effect_dirty = false;
        self.effect_color_dirty = false;
        self.refresh_device();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::{anyhow, bail};
    use aula_f75::types::{BatteryStatus, DeviceInfo, Macro};
    use std::cell::RefCell;
    use std::rc::Rc;

    /// Stands in for the keyboard and logs every write; nothing here opens a real device.
    struct FakeKeyboard {
        online: bool,
        keymap: Vec<u8>,
        lights: Vec<u8>,
        effect: Effect,
        effect_color: EffectColor,
        /// Name of the one operation that fails.
        broken: Option<&'static str>,
        connections: usize,
        writes: Vec<&'static str>,
    }

    impl FakeKeyboard {
        fn check(&self, operation: &str) -> Result<()> {
            if self.broken == Some(operation) {
                bail!("{operation} failed");
            }
            Ok(())
        }
    }

    #[derive(Clone)]
    struct Fake(Rc<RefCell<FakeKeyboard>>);

    impl Device for Fake {
        fn fetch_battery(&self) -> Result<BatteryStatus> {
            Ok(BatteryStatus {
                charging: false,
                level: 80,
            })
        }

        fn get_basic_info(&self) -> Result<DeviceInfo> {
            let kb = self.0.borrow();
            kb.check("get_basic_info")?;
            Ok(DeviceInfo {
                mac_mode: false,
                polling_level: 3,
                low_latency: false,
                win_lock: false,
                light_mode: kb.effect,
                sleep_level: 0,
                light_params: Vec::new(),
            })
        }

        fn set_light_mode(&self, effect: Effect) -> Result<()> {
            let mut kb = self.0.borrow_mut();
            kb.check("set_light_mode")?;
            kb.writes.push("effect");
            kb.effect = effect;
            Ok(())
        }

        fn get_effect_color(&self, _effect: Effect) -> Result<EffectColor> {
            Ok(self.0.borrow().effect_color.clone())
        }

        fn set_effect_color(&self, effect: Effect, color: &EffectColor) -> Result<()> {
            let mut kb = self.0.borrow_mut();
            kb.check("set_effect_color")?;
            kb.writes.push("effect colour");
            kb.effect = effect;
            kb.effect_color = color.clone();
            Ok(())
        }

        fn get_keys(&self, _layer: KeyLayer) -> Result<Vec<u8>> {
            let kb = self.0.borrow();
            kb.check("get_keys")?;
            Ok(kb.keymap.clone())
        }

        fn set_keys(&self, layer: KeyLayer, keys: &[Key]) -> Result<()> {
            let mut kb = self.0.borrow_mut();
            kb.check("set_keys")?;
            kb.writes.push("keys");
            for k in keys.iter().filter(|k| k.layer == layer) {
                let value = parse_hex(&k.value)?.to_be_bytes();
                kb.keymap[k.pos..k.pos + 4].copy_from_slice(&value);
            }
            Ok(())
        }

        fn get_custom_light(&self) -> Result<Vec<u8>> {
            Ok(self.0.borrow().lights.clone())
        }

        fn set_custom_light(&self, keys: &[Key]) -> Result<()> {
            let mut kb = self.0.borrow_mut();
            kb.check("set_custom_light")?;
            kb.writes.push("colours");
            for k in keys.iter().filter(|k| k.layer == KeyLayer::Normal) {
                kb.lights[k.light_pos] = k.color.r;
                kb.lights[k.light_pos + 126] = k.color.g;
                kb.lights[k.light_pos + 252] = k.color.b;
            }
            kb.effect = Effect::Custom; // as the firmware needs for the table to show
            Ok(())
        }

        fn fetch_keys_layer(
            &self,
            layer: KeyLayer,
            _macros: &[Macro],
            _names: &[Key],
        ) -> Result<Vec<Key>> {
            let keymap = self.get_keys(layer)?;
            let lights = self.get_custom_light()?;
            let slots = keymap.chunks(4).enumerate();
            Ok(slots
                .filter(|(_, value)| **value != [0; 4])
                .map(|(i, value)| Key {
                    light_pos: i,
                    color: extract_color_from_lights(&lights, i),
                    ..Key::new_basic(
                        format!("Key {i}"),
                        format!("0x{:08x}", u32::from_be_bytes(value.try_into().unwrap())),
                        i * 4,
                        layer,
                    )
                })
                .collect())
        }

        fn get_uuid(&self) -> Result<u64> {
            unimplemented!()
        }
        fn set_basic_info(&self, _info: &DeviceInfo) -> Result<()> {
            unimplemented!()
        }
        fn fetch_custom_light(&self, _keys: &mut [Key]) -> Result<()> {
            unimplemented!()
        }
        fn get_light_color(&self) -> Result<Vec<u8>> {
            unimplemented!()
        }
        fn set_light_color(&self) -> Result<()> {
            unimplemented!()
        }
        fn send_reset(&self) -> Result<()> {
            unimplemented!()
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    const RED: (u8, u8, u8) = (255, 0, 0);
    const GREEN: (u8, u8, u8) = (0, 255, 0);

    /// Three keys (slots 0..3) with the given codes, all in one colour.
    fn keys(codes: [u32; 3], (r, g, b): (u8, u8, u8)) -> Vec<Key> {
        let key = |(i, code): (usize, u32)| Key {
            light_pos: i,
            color: Color::create(r, g, b),
            ..Key::new_basic(
                format!("Key {i}"),
                format!("0x{code:08x}"),
                i * 4,
                KeyLayer::Normal,
            )
        };
        codes.into_iter().enumerate().map(key).collect()
    }

    /// A keyboard holding codes 4, 5, 6 in red with the Rainbow effect, plus a config directory.
    struct Setup {
        keyboard: Rc<RefCell<FakeKeyboard>>,
        dir: PathBuf,
    }

    impl Setup {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("aula-f75-{}-{name}", std::process::id()));
            std::fs::create_dir_all(dir.join("profiles")).unwrap();
            let fake = Fake(Rc::new(RefCell::new(FakeKeyboard {
                online: true,
                keymap: vec![0; 504],
                lights: vec![0; 384],
                effect: Effect::Rainbow,
                effect_color: EffectColor {
                    color: Color::create(1, 2, 3),
                    rainbow: false,
                },
                broken: None,
                connections: 0,
                writes: Vec::new(),
            })));
            let held = keys([4, 5, 6], RED);
            fake.set_keys(KeyLayer::Normal, &held).unwrap();
            fake.set_custom_light(&held).unwrap();
            fake.0.borrow_mut().effect = Effect::Rainbow;
            fake.0.borrow_mut().writes.clear();
            Self {
                keyboard: fake.0,
                dir,
            }
        }

        fn file(&self, name: &str, keys: &[Key], effect: Option<Effect>) {
            let text = serialize_profile_with_color(keys, effect.map(|e| e as u16), None).unwrap();
            std::fs::write(self.dir.join(name), text).unwrap();
        }

        fn start(&self) -> Session {
            let keyboard = self.keyboard.clone();
            Session::new(
                self.dir.join("config.toml"),
                Box::new(move || {
                    keyboard.borrow_mut().connections += 1;
                    if !keyboard.borrow().online {
                        return Err(anyhow!("no keyboard"));
                    }
                    Ok(Box::new(Fake(keyboard.clone())))
                }),
            )
        }

        fn codes(&self) -> [u8; 3] {
            [3, 7, 11].map(|i| self.keyboard.borrow().keymap[i])
        }

        fn writes(&self) -> Vec<&'static str> {
            std::mem::take(&mut self.keyboard.borrow_mut().writes)
        }

        fn effect(&self) -> Effect {
            self.keyboard.borrow().effect
        }
    }

    impl Drop for Setup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn reload_then_apply_sends_what_differs_from_the_keyboard() {
        let t = Setup::new("reload");
        t.file("config.toml", &keys([4, 5, 7], RED), None);
        let mut s = t.start();
        s.keys[0].value = "0x00000009".into(); // unsaved, so Reload drops it
        s.reload();
        assert_eq!(t.writes(), [""; 0]);
        s.apply();
        assert_eq!(t.codes(), [4, 5, 7]);
        assert_eq!(t.writes(), ["keys"], "{}", s.status);
        s.apply();
        assert_eq!(t.writes(), [""; 0]);
        assert!(s.status.starts_with("Nothing to apply"), "{}", s.status);
    }

    #[test]
    fn a_file_loaded_without_a_keyboard_is_still_pending_once_one_is_plugged_in() {
        for reload in [false, true] {
            let t = Setup::new(&format!("offline-{reload}"));
            t.file("config.toml", &keys([4, 5, 7], RED), Some(Effect::Off));
            t.keyboard.borrow_mut().online = false;
            let mut s = t.start();
            s.apply();
            assert!(s.status.starts_with("Apply failed"), "{}", s.status);
            t.keyboard.borrow_mut().online = true;
            if reload {
                s.reload();
            }
            s.apply();
            assert_eq!(t.codes(), [4, 5, 7], "{}", s.status);
            assert_eq!(t.effect(), Effect::Off);
            // The colours already matched, so the table (and with it Custom mode) is left alone.
            assert_eq!(t.writes(), ["keys", "effect"]);
        }
    }

    #[test]
    fn switching_to_default_drops_the_profile_and_keeps_differences_pending() {
        let t = Setup::new("default");
        t.file("config.toml", &keys([4, 5, 7], RED), None);
        t.file(
            "profiles/game.toml",
            &keys([8, 9, 10], RED),
            Some(Effect::Off),
        );
        let mut s = t.start();
        s.load_profile("game");
        assert_eq!((s.effect, s.effect_dirty), (Effect::Off, true));
        s.load_default();
        assert_eq!(s.active_profile, None);
        // The default file names no effect: "game"'s must not be sent with it.
        assert_eq!((s.effect, s.effect_dirty), (Effect::Rainbow, false));
        s.apply();
        assert_eq!(t.codes(), [4, 5, 7]);
        assert_eq!(t.effect(), Effect::Rainbow);
        assert_eq!(t.writes(), ["keys"]);
    }

    #[test]
    fn a_broken_default_file_leaves_the_current_profile_open() {
        let t = Setup::new("broken-default");
        t.file("profiles/game.toml", &keys([8, 9, 10], RED), None);
        std::fs::write(t.dir.join("config.toml"), "keys = 3").unwrap();
        let mut s = t.start();
        s.load_profile("game");
        s.load_default();
        assert!(s.status.starts_with("Could not load"), "{}", s.status);
        assert_eq!(s.active_profile.as_deref(), Some("game"));
        assert_eq!(s.keys, keys([8, 9, 10], RED));
        // Without a default file there is nothing to protect: use the bundled one, as at startup.
        std::fs::remove_file(t.dir.join("config.toml")).unwrap();
        s.load_default();
        assert_eq!(s.active_profile, None);
        assert_eq!(s.keys, bundled_defaults().keys);
        assert_eq!(t.writes(), [""; 0]);
    }

    #[test]
    fn a_loaded_effect_stays_pending_until_applied_or_discarded() {
        let t = Setup::new("effect");
        t.file("config.toml", &keys([4, 5, 6], RED), Some(Effect::Reaction));
        let mut s = t.start();
        s.reload();
        s.refresh_device();
        assert_eq!((s.effect, s.effect_dirty), (Effect::Reaction, true));
        // The file names no colour, so the keyboard's own is kept.
        s.apply();
        assert_eq!(t.effect(), Effect::Reaction);
        assert_eq!(
            t.keyboard.borrow().effect_color.color,
            Color::create(1, 2, 3)
        );
        assert!(!s.effect_dirty);
        s.choose_effect(Effect::Off);
        s.read_from_keyboard();
        assert_eq!((s.effect, s.effect_dirty), (Effect::Reaction, false));
    }

    #[test]
    fn reload_discards_unsaved_effect_edits() {
        let t = Setup::new("effect-edit");
        t.file("config.toml", &keys([4, 5, 6], RED), None);
        let mut s = t.start();
        s.choose_effect(Effect::Reaction);
        s.effect_color.color = Color::create(9, 9, 9);
        s.effect_color_dirty = true;
        s.reload();
        assert_eq!((s.effect, s.effect_dirty), (Effect::Rainbow, false));
        s.apply();
        assert_eq!(t.writes(), [""; 0]);
    }

    #[test]
    fn a_partial_apply_can_be_retried_or_undone() {
        for undo in [false, true] {
            let t = Setup::new(&format!("partial-{undo}"));
            t.file("config.toml", &keys([4, 5, 6], RED), None);
            t.file(
                "profiles/game.toml",
                &keys([8, 9, 10], GREEN),
                Some(Effect::Off),
            );
            let mut s = t.start();
            s.load_profile("game");
            t.keyboard.borrow_mut().broken = Some("set_custom_light");
            s.apply();
            assert_eq!(t.codes(), [8, 9, 10]);
            assert!(
                s.status.contains("failed after sending keys"),
                "{}",
                s.status
            );
            assert_eq!((s.effect, s.effect_dirty), (Effect::Off, true));
            t.keyboard.borrow_mut().broken = None;
            t.writes();
            if undo {
                s.load_default();
                s.apply();
                assert_eq!(t.codes(), [4, 5, 6], "{}", s.status);
                assert_eq!(t.writes(), ["keys"]);
            } else {
                s.apply();
                assert_eq!(t.writes(), ["colours", "effect"]);
                assert_eq!(t.effect(), Effect::Off);
                assert!(!s.effect_dirty);
            }
        }
    }

    #[test]
    fn a_failed_effect_or_keymap_write_stays_pending() {
        let t = Setup::new("failed-write");
        t.file("config.toml", &keys([4, 5, 7], RED), Some(Effect::Off));
        let mut s = t.start();
        s.reload();
        for operation in ["get_keys", "set_keys", "set_light_mode"] {
            t.keyboard.borrow_mut().broken = Some(operation);
            s.apply();
            assert!(s.status.contains(operation), "{}", s.status);
            assert_eq!((s.effect, s.effect_dirty), (Effect::Off, true));
            assert_eq!(t.effect(), Effect::Rainbow);
        }
        t.keyboard.borrow_mut().broken = None;
        s.apply();
        assert_eq!((t.codes(), t.effect()), ([4, 5, 7], Effect::Off));
        assert_eq!(t.writes(), ["keys", "effect"]);
    }

    #[test]
    fn applying_colours_shows_that_the_keyboard_switched_to_custom() {
        let t = Setup::new("custom");
        t.file("config.toml", &keys([4, 5, 6], GREEN), None);
        let mut s = t.start();
        s.reload();
        s.apply();
        assert_eq!(t.effect(), Effect::Custom);
        assert_eq!((s.effect, s.effect_dirty), (Effect::Custom, false));
    }

    #[test]
    fn unsupported_fn_layer_keys_are_reported_as_not_sent() {
        let t = Setup::new("fn-layer");
        let mut file = keys([4, 5, 6], RED);
        file.push(Key {
            layer: KeyLayer::Fn,
            value: "0x0000003a".into(),
            ..file[0].clone()
        });
        t.file("config.toml", &file, None);
        let mut s = t.start();
        s.reload();
        s.apply();
        assert_eq!(t.writes(), [""; 0]);
        assert!(
            s.status.contains("Fn-layer keys are not sent"),
            "{}",
            s.status
        );
    }

    #[test]
    fn a_failed_read_discards_nothing() {
        let t = Setup::new("failed-read");
        t.file("config.toml", &keys([4, 5, 7], RED), Some(Effect::Off));
        let mut s = t.start();
        s.reload();
        for operation in ["get_keys", "get_basic_info"] {
            t.keyboard.borrow_mut().broken = Some(operation);
            s.read_from_keyboard();
            assert!(s.status.starts_with("Read failed"), "{}", s.status);
            assert_eq!(s.keys, keys([4, 5, 7], RED));
            assert_eq!((s.effect, s.effect_dirty), (Effect::Off, true));
        }
    }

    #[test]
    fn an_invalid_config_never_reaches_the_keyboard() {
        let t = Setup::new("invalid");
        let mut s = t.start();
        s.choose_effect(Effect::Off);
        s.keys[1].value = "oops".into();
        let connections = t.keyboard.borrow().connections;
        s.apply();
        assert!(s.status.starts_with("Apply failed"), "{}", s.status);
        assert_eq!(t.writes(), [""; 0]);
        assert_eq!(t.keyboard.borrow().connections, connections);
        // An unreadable file is rejected on load and changes nothing either.
        std::fs::write(t.dir.join("profiles/bad.toml"), "keys = 3").unwrap();
        s.load_profile("bad");
        assert_eq!(s.active_profile, None);
        assert_eq!(t.writes(), [""; 0]);
    }
}
