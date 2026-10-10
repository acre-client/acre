//! The preference store — `ui/prefs.md` §1/§3 (the 43 registered keys and their
//! seeds, A·R135) and `ui/widgets.md` §4.11.1 (the file: how a name splits into a
//! section and a key, and how a value prints and parses).
//!
//! Retail keeps one store: a `GlobalRegistry` variable per key with the
//! is-preference byte set, holding a **pointer to a live client global**, so a
//! key's shipped default is that variable's value at registration — the *seed*.
//! `UserPreferences::Save` walks every flagged variable and writes it with
//! `WritePrivateProfileStringA`, **splitting the name at the last `.`** (prefix →
//! section, suffix → key, no dot → `Default`); `Load` enumerates the file and
//! hands each `"Section.Key" = "value"` back, where a later registration applies
//! it through the variable's parse-from-text. Names are lowercased on insert, so
//! lookup is case-insensitive.
//!
//! **The value text** (§4.11.1, live witness): `Bool` prints `True` / `False`;
//! `Float32` prints `%.2f`; a `UInt32` **with choices** prints its choice STRING
//! (the value matched in `choiceValues`, the paired `choiceStrings` entry
//! written); a `UInt32` without choices prints decimal; `PString` verbatim. A raw
//! number also parses back for a choice-typed key.
//!
//! This client holds the 43 keys, their seeds and their choice lists; what it
//! *consumes* is a smaller set (`RenderPreferences`, `DisplayPreferences`), and
//! the rest round-trip untouched so a file this client writes is the player's
//! whole store rather than the part we happen to read.

use std::collections::BTreeMap;

/// `Input.KeymapFile` (§3.4) — the keymap file's name; seeds EMPTY.
pub const KEYMAP_FILE_KEY: &str = "Input.KeymapFile";

/// A registered preference's type — `GRVDataType`'s four preference tags
/// (`ui/widgets.md` §4.11.1: Bool 2, UInt32 4, Float32 9, PString 0xD).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ty {
    Bool,
    U32,
    F32,
    Str,
}

/// A value as the store holds it.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Bool(bool),
    U32(u32),
    F32(f32),
    Str(String),
}

/// How a `UInt32` key's number becomes text (§4.11.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choices {
    /// No choice array: decimal.
    None,
    /// `(value, name)` pairs — the registered arrays of `ui/prefs.md` §3.
    Named(&'static [(u32, &'static str)]),
    /// `Display.Resolution`: the menu is built at runtime as `%ix%i` over
    /// `(w << 16) | h` (§3.2).
    Resolution,
    /// `Display.RefreshRate`: the runtime list is `%ihz`, and 0 is `Auto` (§3.2).
    RefreshRate,
    /// A `UInt32` with choices whose STRINGS `specs/` does not list — `ui/prefs.md`
    /// §3.1 gives `Render.SceneryDrawDistance` only a seed name and
    /// `Render.AspectRatio` only "registered with 3 choices". Written as decimal,
    /// which §4.11.1 says parses back for a choice-typed key. RE ask.
    UnstatedNames,
}

/// One registered preference (`ui/prefs.md` §3).
#[derive(Debug, Clone, Copy)]
pub struct Key {
    pub name: &'static str,
    pub ty: Ty,
    pub seed: Seed,
    pub choices: Choices,
}

/// A key's registration-time value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Seed {
    Bool(bool),
    U32(u32),
    F32(f32),
    Str(&'static str),
}

const QUALITY: &[(u32, &str)] = &[
    (4, "VeryLow"),
    (3, "Low"),
    (2, "Medium"),
    (1, "High"),
    (0, "VeryHigh"),
];
const DRAW_DISTANCE: &[(u32, &str)] = &[
    (3, "VeryLow"),
    (5, "Low"),
    (8, "Medium"),
    (11, "High"),
    (15, "VeryHigh"),
    (25, "Extreme"),
];
const FILTERING: &[(u32, &str)] = &[
    (0, "Bilinear"),
    (1, "Trilinear"),
    (2, "Sharp"),
    (3, "Anisotropic"),
];
const SOUND_FEATURES: &[(u32, &str)] = &[(0, "Stereo"), (1, "Mono")];
const FONT_FACE: &[(u32, &str)] = &[
    (0, "Arial"),
    (1, "CourierNew"),
    (2, "PalatinoLinotype"),
    (3, "Tahoma"),
    (4, "TimesNewRoman"),
];
const FONT_SIZE: &[(u32, &str)] = &[
    (0, "Tiny"),
    (1, "Small"),
    (2, "Medium"),
    (3, "Large"),
    (4, "XL"),
];

/// `UI.ChatFontFace` / `UI.ChatFontSize` as the menu spells them (`ui/prefs.md` §3):
/// the ordinals name `Chat_<Face>_<Size>` in `EnumIDMap` row 0x26 (`ui/chat.md` §4).
pub fn font_face_name(ordinal: u32) -> Option<&'static str> {
    FONT_FACE
        .iter()
        .find(|(o, _)| *o == ordinal)
        .map(|(_, n)| *n)
}
pub fn font_size_name(ordinal: u32) -> Option<&'static str> {
    FONT_SIZE
        .iter()
        .find(|(o, _)| *o == ordinal)
        .map(|(_, n)| *n)
}

const fn b(name: &'static str, seed: bool) -> Key {
    Key {
        name,
        ty: Ty::Bool,
        seed: Seed::Bool(seed),
        choices: Choices::None,
    }
}
const fn f(name: &'static str, seed: f32) -> Key {
    Key {
        name,
        ty: Ty::F32,
        seed: Seed::F32(seed),
        choices: Choices::None,
    }
}
const fn u(name: &'static str, seed: u32, choices: Choices) -> Key {
    Key {
        name,
        ty: Ty::U32,
        seed: Seed::U32(seed),
        choices,
    }
}
const fn s(name: &'static str, seed: &'static str) -> Key {
    Key {
        name,
        ty: Ty::Str,
        seed: Seed::Str(seed),
        choices: Choices::None,
    }
}

/// The 43 registered preferences of `ui/prefs.md` §3, in its own order: the
/// fifteen `Render.*`, four `Display.*`, eight `Sound.*`, then §3.4's rest.
/// (The 19 plain registry variables of §3.5 are ini-SETTABLE but never written,
/// so they are not here — a client that writes them would write a file retail's
/// `Save` does not.)
pub const KEYS: [Key; 43] = [
    u("Render.TextureFiltering", 1, Choices::Named(FILTERING)),
    b("Render.LandscapeDetailTextures", false),
    b("Render.BuildingDetailTextures", true),
    b("Render.MultiPassAlpha", false),
    u("Render.LandscapeTextureDetail", 2, Choices::Named(QUALITY)),
    u(
        "Render.EnvironmentTextureDetail",
        1,
        Choices::Named(QUALITY),
    ),
    u("Render.SceneryDrawDistance", 1, Choices::UnstatedNames),
    u(
        "Render.LandscapeDrawDistance",
        8,
        Choices::Named(DRAW_DISTANCE),
    ),
    u("Render.AspectRatio", 1, Choices::UnstatedNames),
    u("Render.DisplayAdapter", 0, Choices::None),
    f("Render.ScreenBrightness", 0.0),
    f("Render.FieldOfView", 90.0),
    b("Render.AutomaticDegrades", true),
    f("Render.GraphicsPerformance", 0.0),
    f("Render.DegradeDistance", 50.0),
    u("Display.Resolution", 0x0400_0300, Choices::Resolution),
    b("Display.FullScreen", true),
    u("Display.RefreshRate", 0, Choices::RefreshRate),
    b("Display.SyncToRefresh", false),
    b("Sound.SoundDisabled", true),
    f("Sound.SoundVolume", 1.0),
    b("Sound.AmbientSoundDisabled", true),
    f("Sound.AmbientSoundVolume", 1.0),
    b("Sound.InterfaceSoundDisabled", true),
    f("Sound.InterfaceSoundVolume", 1.0),
    b("Sound.PlaySoundOnlyWhenActive", true),
    u("Sound.SoundFeatures", 0, Choices::Named(SOUND_FEATURES)),
    u("UI.ChatFontFace", 2, Choices::Named(FONT_FACE)),
    u("UI.ChatFontSize", 1, Choices::Named(FONT_SIZE)),
    b("International.UseIME", false),
    s(KEYMAP_FILE_KEY, ""),
    f("Input.MouseLookSensitivity", 0.25),
    f("Input.MouseLookSmoothingAmount", 0.0),
    b("Input.InvertMouseLookYAxis", false),
    b("Input.UseMouseTurning", false),
    b("Misc.TooltipEnable", true),
    f("Misc.TooltipDelay", 0.25),
    s("Net.BindInterface", ""),
    b("Net.ComputeUniquePort", false),
    u("Net.UserSpecifiedPort", 0, Choices::None),
    b("Camera.AlignToSlope", true),
    f("Camera.Stiffness", 0.45),
    f("Camera.AdjustmentSpeed", 40.0),
];

/// `Save`'s split: the name at the LAST `.`; no dot → section `Default`.
pub fn split_name(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) => (&name[..i], &name[i + 1..]),
        None => ("Default", name),
    }
}

fn print_value(key: &Key, v: &Value) -> String {
    match (v, key.choices) {
        (Value::Bool(true), _) => "True".into(),
        (Value::Bool(false), _) => "False".into(),
        (Value::F32(x), _) => format!("{x:.2}"),
        (Value::Str(s), _) => s.clone(),
        (Value::U32(n), Choices::Named(rows)) => rows
            .iter()
            .find(|(v, _)| v == n)
            .map_or_else(|| n.to_string(), |(_, s)| (*s).to_string()),
        (Value::U32(n), Choices::Resolution) => format!("{}x{}", n >> 16, n & 0xFFFF),
        (Value::U32(0), Choices::RefreshRate) => "Auto".into(),
        (Value::U32(n), Choices::RefreshRate) => format!("{n}hz"),
        (Value::U32(n), _) => n.to_string(),
    }
}

fn parse_value(key: &Key, text: &str) -> Option<Value> {
    let t = text.trim();
    match key.ty {
        Ty::Bool => match t.to_ascii_lowercase().as_str() {
            "true" | "1" => Some(Value::Bool(true)),
            "false" | "0" => Some(Value::Bool(false)),
            _ => None,
        },
        Ty::F32 => t.parse().ok().map(Value::F32),
        Ty::Str => Some(Value::Str(t.to_string())),
        Ty::U32 => {
            if let Choices::Named(rows) = key.choices {
                if let Some((v, _)) = rows.iter().find(|(_, s)| s.eq_ignore_ascii_case(t)) {
                    return Some(Value::U32(*v));
                }
            }
            if key.choices == Choices::Resolution {
                if let Some((w, h)) = t.split_once(['x', 'X']) {
                    if let (Ok(w), Ok(h)) = (w.trim().parse::<u32>(), h.trim().parse::<u32>()) {
                        return Some(Value::U32((w << 16) | (h & 0xFFFF)));
                    }
                }
            }
            if key.choices == Choices::RefreshRate {
                if t.eq_ignore_ascii_case("Auto") {
                    return Some(Value::U32(0));
                }
                if let Some(n) = t
                    .strip_suffix("hz")
                    .or_else(|| t.strip_suffix("Hz"))
                    .and_then(|n| n.trim().parse().ok())
                {
                    return Some(Value::U32(n));
                }
            }
            // §4.11.1: a raw number parses for a choice-typed key too.
            t.parse().ok().map(Value::U32)
        }
    }
}

/// The keys [`Preferences::set_render_preferences`] writes — the render half a
/// frame reads, and so what a capture's sidecar records (item SD2).
const RENDER_HALF: [&str; 10] = [
    "Render.LandscapeDrawDistance",
    "Render.FieldOfView",
    "Render.LandscapeTextureDetail",
    "Render.EnvironmentTextureDetail",
    "Render.BuildingDetailTextures",
    "Render.TextureFiltering",
    "Render.AutomaticDegrades",
    "Render.GraphicsPerformance",
    "Render.DegradeDistance",
    "Render.MultiPassAlpha",
];

/// The live store: every registered key, at its seed until a file or a caller
/// moves it. Keyed by the lowercased name, as the registry is.
#[derive(Debug, Clone, PartialEq)]
pub struct Preferences {
    values: BTreeMap<String, Value>,
}

impl Default for Preferences {
    fn default() -> Self {
        Preferences::seeds()
    }
}

impl Preferences {
    /// Every key at its registration seed (§3) — what a client with no
    /// preferences file has (§2.2's first-run step 2).
    pub fn seeds() -> Preferences {
        let values = KEYS
            .iter()
            .map(|k| {
                let v = match k.seed {
                    Seed::Bool(b) => Value::Bool(b),
                    Seed::U32(n) => Value::U32(n),
                    Seed::F32(x) => Value::F32(x),
                    Seed::Str(s) => Value::Str(s.to_string()),
                };
                (k.name.to_ascii_lowercase(), v)
            })
            .collect();
        Preferences { values }
    }

    pub fn key(name: &str) -> Option<&'static Key> {
        KEYS.iter().find(|k| k.name.eq_ignore_ascii_case(name))
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        self.values.get(&name.to_ascii_lowercase())
    }

    pub fn u32(&self, name: &str) -> Option<u32> {
        match self.get(name) {
            Some(Value::U32(n)) => Some(*n),
            _ => None,
        }
    }

    pub fn f32(&self, name: &str) -> Option<f32> {
        match self.get(name) {
            Some(Value::F32(x)) => Some(*x),
            _ => None,
        }
    }

    pub fn bool(&self, name: &str) -> Option<bool> {
        match self.get(name) {
            Some(Value::Bool(b)) => Some(*b),
            _ => None,
        }
    }

    pub fn string(&self, name: &str) -> String {
        match self.get(name) {
            Some(Value::Str(s)) => s.clone(),
            _ => String::new(),
        }
    }

    /// `SetValue` through the registry's pointer: the tag must match, so a value
    /// of the wrong type is refused rather than coerced.
    pub fn set(&mut self, name: &str, v: Value) -> bool {
        let Some(k) = Preferences::key(name) else {
            return false;
        };
        let ok = matches!(
            (k.ty, &v),
            (Ty::Bool, Value::Bool(_))
                | (Ty::U32, Value::U32(_))
                | (Ty::F32, Value::F32(_))
                | (Ty::Str, Value::Str(_))
        );
        if ok {
            self.values.insert(k.name.to_ascii_lowercase(), v);
        }
        ok
    }

    pub fn set_string(&mut self, name: &str, s: &str) -> bool {
        self.set(name, Value::Str(s.to_string()))
    }

    /// `UserPreferences::Load`: every `Section.Key = value` pair applied through
    /// the key's parse-from-text. A name that is not a registered preference is
    /// one of §3.5's plain registry variables (or a stranger) — retail keeps it in
    /// a side store and never writes it back, so it is read and dropped here.
    pub fn load_ini(&mut self, text: &str) {
        let mut section = String::from("Default");
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = name.trim().to_string();
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let full = format!("{section}.{}", k.trim());
            let Some(key) = Preferences::key(&full) else {
                continue;
            };
            match parse_value(key, v) {
                Some(value) => {
                    self.values.insert(key.name.to_ascii_lowercase(), value);
                }
                None => println!("preferences: {full} = {v:?} does not parse as {:?}", key.ty),
            }
        }
    }

    /// `UserPreferences::Save`: all 43 keys, grouped by section in [`KEYS`] order,
    /// each value printed in §4.11.1's form. `WritePrivateProfileStringA`'s file
    /// shape — `[Section]` then `Key=value`, CRLF.
    pub fn save_ini(&self) -> String {
        let mut out = String::new();
        let mut sections: Vec<&str> = Vec::new();
        for k in KEYS.iter() {
            let (section, _) = split_name(k.name);
            if !sections.contains(&section) {
                sections.push(section);
            }
        }
        for section in sections {
            out.push_str(&format!("[{section}]\r\n"));
            for k in KEYS.iter().filter(|k| split_name(k.name).0 == section) {
                let (_, key) = split_name(k.name);
                let v = self.get(k.name).cloned().unwrap_or_else(|| match k.seed {
                    Seed::Bool(b) => Value::Bool(b),
                    Seed::U32(n) => Value::U32(n),
                    Seed::F32(x) => Value::F32(x),
                    Seed::Str(s) => Value::Str(s.to_string()),
                });
                out.push_str(&format!("{key}={}\r\n", print_value(k, &v)));
            }
            out.push_str("\r\n");
        }
        out
    }

    /// **Item SD2** — the render half a frame was drawn with, for a capture's
    /// sidecar: every key [`Self::set_render_preferences`] writes, `Key=value` in
    /// the file's own form (`ui/prefs.md` §4.11.1), `;`-joined, in [`KEYS`] order.
    /// [`Self::load_render_line`] reads it back.
    pub fn render_line(p: &crate::display::RenderPreferences) -> String {
        let mut store = Preferences::seeds();
        store.set_render_preferences(p);
        KEYS.iter()
            .filter(|k| RENDER_HALF.contains(&k.name))
            .filter_map(|k| {
                let v = store.get(k.name)?;
                Some(format!("{}={}", split_name(k.name).1, print_value(k, v)))
            })
            .collect::<Vec<_>>()
            .join(";")
    }

    /// [`Self::render_line`] applied to this store, through the file's own parse
    /// ([`Self::load_ini`] under `[Render]`).
    pub fn load_render_line(&mut self, line: &str) {
        self.load_ini(&format!("[Render]\n{}", line.replace(';', "\n")));
    }

    /// The render half this client consumes (`display.rs`), every field off the
    /// live store: `Render.FieldOfView` reaches the lens from here (U4).
    pub fn render_preferences(&self) -> crate::display::RenderPreferences {
        let d = crate::display::RenderPreferences::default();
        crate::display::RenderPreferences {
            landscape_draw_distance: self
                .u32("Render.LandscapeDrawDistance")
                .map_or(d.landscape_draw_distance, |n| n as i32),
            field_of_view: self
                .f32("Render.FieldOfView")
                .map_or(d.field_of_view, f32::to_radians),
            landscape_texture_detail: self
                .u32("Render.LandscapeTextureDetail")
                .unwrap_or(d.landscape_texture_detail),
            environment_texture_detail: self
                .u32("Render.EnvironmentTextureDetail")
                .unwrap_or(d.environment_texture_detail),
            building_detail_textures: self
                .bool("Render.BuildingDetailTextures")
                .unwrap_or(d.building_detail_textures),
            texture_filtering: self
                .u32("Render.TextureFiltering")
                .unwrap_or(d.texture_filtering),
            automatic_degrades: self
                .bool("Render.AutomaticDegrades")
                .unwrap_or(d.automatic_degrades),
            graphics_performance: self
                .f32("Render.GraphicsPerformance")
                .unwrap_or(d.graphics_performance),
            degrade_distance: self
                .f32("Render.DegradeDistance")
                .unwrap_or(d.degrade_distance),
            multipass_alpha: self
                .bool("Render.MultiPassAlpha")
                .unwrap_or(d.multipass_alpha),
        }
    }

    /// `Display.Resolution` unpacked + `Display.FullScreen`.
    pub fn display_preferences(&self) -> crate::display::DisplayPreferences {
        let d = crate::display::DisplayPreferences::default();
        let resolution = self
            .u32("Display.Resolution")
            .map_or(d.resolution, |n| (n >> 16, n & 0xFFFF));
        crate::display::DisplayPreferences {
            resolution,
            full_screen: self.bool("Display.FullScreen").unwrap_or(d.full_screen),
        }
    }

    /// Write the display half back, so a `--size` / `--fullscreen` run saves what
    /// it played at (the CLI layers over the file, `Render`/`Device` read the
    /// store).
    pub fn set_display_preferences(&mut self, p: &crate::display::DisplayPreferences) {
        self.set(
            "Display.Resolution",
            Value::U32((p.resolution.0 << 16) | (p.resolution.1 & 0xFFFF)),
        );
        self.set("Display.FullScreen", Value::Bool(p.full_screen));
    }

    /// Write the render half back (the same reason).
    pub fn set_render_preferences(&mut self, p: &crate::display::RenderPreferences) {
        self.set(
            "Render.LandscapeDrawDistance",
            Value::U32(p.landscape_draw_distance.max(0) as u32),
        );
        self.set(
            "Render.FieldOfView",
            Value::F32(p.field_of_view.to_degrees()),
        );
        self.set(
            "Render.LandscapeTextureDetail",
            Value::U32(p.landscape_texture_detail),
        );
        self.set(
            "Render.EnvironmentTextureDetail",
            Value::U32(p.environment_texture_detail),
        );
        self.set(
            "Render.BuildingDetailTextures",
            Value::Bool(p.building_detail_textures),
        );
        self.set("Render.TextureFiltering", Value::U32(p.texture_filtering));
        self.set(
            "Render.AutomaticDegrades",
            Value::Bool(p.automatic_degrades),
        );
        self.set(
            "Render.GraphicsPerformance",
            Value::F32(p.graphics_performance),
        );
        self.set("Render.DegradeDistance", Value::F32(p.degrade_distance));
        self.set("Render.MultiPassAlpha", Value::Bool(p.multipass_alpha));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §1: exactly 43 registered keys, and `Render.MaxHardwareClass` is not one.
    #[test]
    fn the_census_is_43_keys() {
        assert_eq!(KEYS.len(), 43);
        assert!(Preferences::key("Render.MaxHardwareClass").is_none());
        let mut names: Vec<&str> = KEYS.iter().map(|k| k.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), 43);
        // §4.11.1's split, including the no-dot arm.
        assert_eq!(split_name("Sound.SoundVolume"), ("Sound", "SoundVolume"));
        assert_eq!(split_name("Bare"), ("Default", "Bare"));
    }

    /// §4.11.1's text forms, over the keys §6's witness quotes.
    #[test]
    fn values_print_and_parse_in_the_stated_forms() {
        let mut p = Preferences::seeds();
        // Seeds, as a fresh file is written.
        let ini = p.save_ini();
        assert!(ini.contains("[Sound]\r\nSoundDisabled=True\r\n"), "{ini}");
        assert!(ini.contains("SoundVolume=1.00\r\n"), "{ini}");
        assert!(ini.contains("Stiffness=0.45\r\n"), "{ini}");
        assert!(ini.contains("LandscapeDrawDistance=Medium\r\n"), "{ini}");
        assert!(ini.contains("SoundFeatures=Stereo\r\n"), "{ini}");
        assert!(ini.contains("RefreshRate=Auto\r\n"), "{ini}");
        assert!(ini.contains("Resolution=1024x768\r\n"), "{ini}");
        assert!(ini.contains("DisplayAdapter=0\r\n"), "{ini}");
        assert!(ini.contains("KeymapFile=\r\n"), "{ini}");
        // §6's twelve off-seed values read back.
        p.load_ini(concat!(
            "[Render]\r\n",
            "TextureFiltering=Anisotropic\r\n",
            "LandscapeTextureDetail=High\r\n",
            "LandscapeDrawDistance=High\r\n",
            "MultiPassAlpha=True\r\n",
            "AutomaticDegrades=False\r\n",
            "[Display]\r\n",
            "Resolution=2560x1440\r\n",
            "FullScreen=False\r\n",
            "[Sound]\r\n",
            "SoundVolume=0.01\r\n",
            "AmbientSoundVolume=0.02\r\n",
            "InterfaceSoundVolume=0.03\r\n",
            "[Input]\r\n",
            "KeymapFile=default.keymap\r\n",
            "[UI]\r\n",
            "ChatFontSize=Medium\r\n",
        ));
        assert_eq!(p.u32("Render.TextureFiltering"), Some(3));
        assert_eq!(p.u32("Render.LandscapeTextureDetail"), Some(1));
        assert_eq!(p.u32("Render.LandscapeDrawDistance"), Some(11));
        assert_eq!(p.bool("Render.MultiPassAlpha"), Some(true));
        assert_eq!(p.bool("Render.AutomaticDegrades"), Some(false));
        assert_eq!(p.u32("Display.Resolution"), Some((2560 << 16) | 1440));
        assert_eq!(p.bool("Display.FullScreen"), Some(false));
        assert_eq!(p.f32("Sound.SoundVolume"), Some(0.01));
        assert_eq!(p.string(KEYMAP_FILE_KEY), "default.keymap");
        assert_eq!(p.u32("UI.ChatFontSize"), Some(2));
        // A raw number parses for a choice-typed key (§4.11.1, live).
        p.load_ini("[Display]\r\nResolution=52429400\r\n");
        assert_eq!(p.display_preferences().resolution, (800, 600));
        // …and the file round-trips.
        let text = p.save_ini();
        let mut q = Preferences::seeds();
        q.load_ini(&text);
        assert_eq!(q, p);
    }

    /// The bridges: `Render.FieldOfView` reaches the lens (U4), and the display
    /// half unpacks.
    #[test]
    fn the_store_feeds_the_render_and_display_preferences() {
        let mut p = Preferences::seeds();
        assert_eq!(
            p.render_preferences().field_of_view,
            90.0f32.to_radians(),
            "the seed is 90°"
        );
        p.load_ini("[Render]\r\nFieldOfView=60.00\r\n[Display]\r\nResolution=2560x1440\r\n");
        let r = p.render_preferences();
        assert!((r.field_of_view - 60.0f32.to_radians()).abs() < 1e-6);
        assert_eq!(p.display_preferences().resolution, (2560, 1440));
        // Writing the halves back is the same values again.
        let mut q = Preferences::seeds();
        q.set_render_preferences(&r);
        assert!((q.f32("Render.FieldOfView").unwrap() - 60.0).abs() < 1e-3);
    }

    /// A value of the wrong type is refused, as the tag test refuses it.
    #[test]
    fn a_wrong_typed_value_is_refused() {
        let mut p = Preferences::seeds();
        assert!(!p.set("Render.FieldOfView", Value::Bool(true)));
        assert!(p.set("Render.FieldOfView", Value::F32(75.0)));
        assert!(!p.set("Nope.Nope", Value::Bool(true)));
    }
}
