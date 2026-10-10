//! The App's sound — `audio/sound.md` over the `ac-audio` engine (item SN1).
//!
//! - **Init** (§3.1, `SoundManager::Init` from `Client::InitUI`): the eight `Sound.*`
//!   prefs from the store (`ui/prefs.md` §3.3 — the reference ini round-trips), the device, and
//!   the no-device arm (effects forced off, and — being the same global the *Sound
//!   Effects* checkbox is bound to — the store's `Sound.SoundDisabled` with them). Then
//!   `ClientUISystem::GetUISoundTable` loads the UI table `0x2000004B` once.
//! - **The UI click** (§3.7.3, media op 9): every Sound media a state entry ran
//!   (`UiManager::media_sounds`) — `m_stype == 0` → `PlaySoundFromCenter(m_file as a WAVE,
//!   1.0)`; otherwise `m_file` is a SOUND TABLE and `PlaySoundFromCenter(m_stype, table)`.
//! - **The inactive window** (§3.7.1): `Device::m_bIsActiveApp` follows the window focus.
//!
//! **Item SN2 — the triggers:**
//! - `0xF750 SoundEvent` (`net/messages-inbound.md` §3.10.5, parked for an unknown gid by
//!   SF1) → `CPhysicsObj::play_sound` → `PlaySoundA(type, obj, vol)`: the object's own table,
//!   the wire's volume REPLACING the row's (`audio/sound.md` §3.5.1).
//! - The hooks (`physics/animation.md` §3.4.4 types 1 / 2 / 21) from the one effects tick —
//!   animation frames and particle scripts alike — at the owner's position.
//! - The portal pair `UI_EnterPortal` / `UI_ExitPortal` from the UI table (§3.7.4).
//! - The listener (§3.5.4): `SetPlayerPosition` from `set_viewer`, every frame — the CAMERA.
//!
//! **The object's table** (`render/particles.md` §3.1, "exactly as it handles the sound
//! table"): a created object plays from its create's `STABLE 0x800` and nothing else — no
//! `STABLE`, no table, the Setup's `default_stable_id` dropped; a DAT static (and a sky
//! object, `makeObject` with no create) keeps its Setup's `default_stable_id`.
//!
//! **Not here:** the Environs admin sounds (§3.7.5) — the message is not decoded in `specs/`
//! (`net/messages-inbound.md`: *"a GM/admin message this spec does not decode"*), STOPPED;
//! **Item SN3 — the ambient layer** (§3.6, `world/crossing.md` §1.7 steps 21–24 and 29): at
//! every change of the player's cell, `Ambient::InitSounds(pos)`; only outdoors or
//! `seen_outside`, every land cell of the nine full-detail blocks offers its vertex to its
//! terrain's STB desc (`GetSTBDesc` loads the desc's table on first use, `AddSound` weighs
//! it); then `UpdatePlayQueue` and `ReleaseSoundTables`. `Ambient::UseTime` every frame.

use ac_audio::{Play, Records, SoundManager, SoundPrefs};
use ac_dat::soundtable::UI_SOUND_TABLE;
use ac_types::frame::Frame as AcFrame;
use ac_types::{DataId, LandcellId, Position};
use glam::Vec3;

use crate::particles::HookSound;

use crate::particles::RecordReader;
use crate::play::app::App;
use crate::prefs::{Preferences, Value};

/// The portal, by DID, for the engine.
struct Portal<'a, S: RecordReader>(&'a mut S);

impl<S: RecordReader> Records for Portal<'_, S> {
    fn record(&mut self, did: u32) -> Option<Vec<u8>> {
        self.0.read_record(did)
    }
}

/// **Item UT1 — `CreatureMode::Render`'s sound hooks** (`ui/widgets.md` §4.7.2): the
/// `SoundManager` listener swapped to the scene camera `eye` around the plays and put back
/// after; each hook sounds at the model's frame in the scene's cell 0.
///
/// **Item UT2 — a `SoundTableHook`** (§4.7.2 (3)): `SoundManager::PlaySound` reads the
/// object's own table (`CPhysicsObj+0x28`), which for a viewport clone is its Setup's
/// `default_stable_id` (`InitDefaults`) and never the world object's PhysicsDesc STABLE;
/// `setup` is that Setup. No table plays nothing — every player doll and avatar. With one:
/// a uniform row of the type, its probability, its volume, the effects distance law against
/// the scene-camera listener (`play_table_hook`).
#[allow(clippy::too_many_arguments)]
pub fn play_viewport_hooks(
    sound: &mut SoundManager,
    rec: &mut dyn Records,
    hooks: Vec<crate::particles::HookSound>,
    eye: ac_dat::setup::Frame,
    model: ac_dat::setup::Frame,
    setup: Option<u32>,
    element: u32,
) {
    use crate::particles::HookSound;
    let at = |f: ac_dat::setup::Frame| {
        let [w, x, y, z] = f.quat;
        let o = glam::Vec3::from(f.origin);
        ac_types::position::Position::new(
            ac_types::LandcellId(0),
            ac_types::frame::Frame::new(o, ac_types::frame::Quat::new(w, x, y, z))
                .unwrap_or_else(|| ac_types::frame::Frame::from_origin(o)),
        )
    };
    let (camera, source) = (at(eye), at(model));
    let saved = sound.listener();
    sound.set_player_position(camera);
    for hook in hooks {
        match hook {
            HookSound::Wave { did } => {
                sound.ensure_sound(did, rec);
                let _ = sound.play_hook(did, &source);
            }
            HookSound::Tweaked {
                did,
                probability,
                volume,
            } => {
                sound.ensure_sound(did, rec);
                let _ = sound.play_tweaked_hook(did, &source, probability, volume);
            }
            HookSound::Table { sound_type } => {
                let table = setup
                    .and_then(|s| rec.record(s))
                    .and_then(|b| ac_dat::setup::SetupModel::parse(&b).ok())
                    .and_then(|m| m.default_stable)
                    .map(|d| d.raw())
                    .filter(|d| *d != 0);
                let loaded = table.filter(|&t| sound.load_table(t, rec));
                let play = sound.play_table_hook(sound_type, loaded, &source);
                if table.is_none() {
                    println!(
                        "[sound] viewport {element:#010x}: table hook {sound_type:#x} — the clone's Setup has no default_stable_id, silent ({:?})",
                        play.result
                    );
                }
            }
        }
    }
    sound.set_player_position(saved);
}

/// A viewport's fired sound hooks with the scene-camera frame, the model frame and the
/// clone's Setup (item UT2).
pub type ViewSounds = (
    Vec<crate::particles::HookSound>,
    ac_dat::setup::Frame,
    ac_dat::setup::Frame,
    Option<u32>,
);

/// [`Portal`] for a caller outside this module (the front end's creator view).
pub fn records_of<S: RecordReader>(s: &mut S) -> impl Records + '_ {
    Portal(s)
}

/// The eight `Sound.*` keys → the engine's globals (`ui/prefs.md` §3.3; the `*Disabled`
/// keys are stored UN-inverted, True = enabled). A key the store lacks takes its seed.
pub fn sound_prefs(p: &Preferences) -> SoundPrefs {
    let s = SoundPrefs::default();
    SoundPrefs {
        effect_sounds_enabled: p
            .bool("Sound.SoundDisabled")
            .unwrap_or(s.effect_sounds_enabled),
        effect_sound_volume: p.f32("Sound.SoundVolume").unwrap_or(s.effect_sound_volume),
        ambient_sounds_enabled: p
            .bool("Sound.AmbientSoundDisabled")
            .unwrap_or(s.ambient_sounds_enabled),
        ambient_sound_volume: p
            .f32("Sound.AmbientSoundVolume")
            .unwrap_or(s.ambient_sound_volume),
        interface_sounds_enabled: p
            .bool("Sound.InterfaceSoundDisabled")
            .unwrap_or(s.interface_sounds_enabled),
        interface_sound_volume: p
            .f32("Sound.InterfaceSoundVolume")
            .unwrap_or(s.interface_sound_volume),
        play_sound_only_when_active: p
            .bool("Sound.PlaySoundOnlyWhenActive")
            .unwrap_or(s.play_sound_only_when_active),
        sound_features: p.u32("Sound.SoundFeatures").unwrap_or(s.sound_features),
    }
}

/// The portal tunnel's hooks (item PT1): `CreatureMode::Render` swaps the listener to
/// `{cell 0, creature_view_frame}` around the tunnel object's `update_position`, whose
/// `process_hooks` runs the queued hooks, then restores it (`audio/sound.md` §3.5.4 item 3).
/// The object stands at the private cell's origin (`SetPlacementFrame`, the identity draw
/// frame, `world/portalspace.md` §3.6.1); a `SoundTableHook` would read its Setup's
/// `default_stable_id` (a `makeObject` with no create, `render/particles.md` §3.1).
pub fn play_tunnel_hooks(
    sound: &mut Option<SoundManager>,
    dats: &mut crate::scene::Dats,
    hooks: &[(u32, ac_dat::animation::AnimHook)],
    listener: AcFrame,
    now: f64,
) {
    let Some(s) = sound.as_mut() else {
        return;
    };
    s.now = now;
    let saved = s.listener();
    s.set_player_position(Position::new(LandcellId(0), listener));
    let obj = Position::new(LandcellId(0), AcFrame::from_origin(Vec3::ZERO));
    let table = dats
        .setup(DataId::new(crate::portalspace::TUNNEL_SETUP))
        .and_then(|st| st.default_stable)
        .map(|d| d.raw())
        .filter(|d| *d != 0);
    for (frame, h) in hooks {
        let Some(hs) = crate::particles::hook_sound(&h.payload) else {
            println!(
                "[sound] tunnel hook frame {frame}: type {} is not a sound hook — not built here",
                h.payload.hook_type()
            );
            continue;
        };
        let play = {
            let mut portal = dats.portal();
            let mut rec = Portal(&mut portal);
            match hs {
                HookSound::Wave { did } => {
                    s.ensure_sound(did, &mut rec);
                    s.play_hook(did, &obj)
                }
                HookSound::Tweaked {
                    did,
                    probability,
                    volume,
                } => {
                    s.ensure_sound(did, &mut rec);
                    s.play_tweaked_hook(did, &obj, probability, volume)
                }
                HookSound::Table { sound_type } => {
                    let loaded = table.filter(|&t| s.load_table(t, &mut rec));
                    s.play_table_hook(sound_type, loaded, &obj)
                }
            }
        };
        println!(
            "[sound] tunnel hook frame {frame} at t={now:.3} (listener swapped to cell 0 [{:.2} {:.2} {:.2}], restored after): {play} (voices sounding {})",
            listener.origin.x,
            listener.origin.y,
            listener.origin.z,
            s.sounding()
        );
    }
    s.set_player_position(saved);
}

/// `SoundManager::Init` (§3.1, from `Client::InitUI` — before the pre-world screens) and
/// `ClientUISystem::GetUISoundTable` (§3.7.4): the eight `Sound.*` prefs, the device (the
/// no-device arm forces effects off and writes the store's `Sound.SoundDisabled` with them), then
/// the UI table `0x2000004B` loaded once. The front end calls this at start-up (item CG1); the
/// App adopts the manager it hands over ([`App::init_sound`]).
pub fn start_sound_manager<S: RecordReader>(
    preferences: &mut Preferences,
    device: bool,
    portal: &mut S,
    log: &mut dyn FnMut(String),
) -> SoundManager {
    let prefs = sound_prefs(preferences);
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |d| d.as_secs() as u32);
    let mut sound = SoundManager::init(prefs, device, seed);
    match (sound.device(), &sound.device_error) {
        (Some((name, rate, ch, fmt)), _) => log(format!(
            "[sound] device {name:?}: {rate} Hz, {ch} ch, {fmt}; srand(time)"
        )),
        (None, e) => {
            // §3.1: `SoundOK()` false → `effect_sounds_enabled := false` — the global
            // the Sound Effects checkbox is bound to, so the store follows.
            preferences.set("Sound.SoundDisabled", Value::Bool(false));
            log(format!(
                "[sound] NO DEVICE ({}): effect_sounds_enabled := false (Sound.SoundDisabled = False); every other play is a silent no-op",
                e.as_deref().unwrap_or("?")
            ));
        }
    }
    let p = sound.prefs;
    log(format!(
        "[sound] prefs: effects {} vol {}, ambient {} vol {}, interface {} (vol {} never read), only-when-active {}, features {} ({})",
        p.effect_sounds_enabled,
        p.effect_sound_volume,
        p.ambient_sounds_enabled,
        p.ambient_sound_volume,
        p.interface_sounds_enabled,
        p.interface_sound_volume,
        p.play_sound_only_when_active,
        p.sound_features,
        if p.sound_features == 1 { "Mono" } else { "Stereo" }
    ));
    let ok = sound.load_table(UI_SOUND_TABLE, &mut Portal(portal));
    log(format!(
        "[sound] UI table {UI_SOUND_TABLE:#010x}: {}",
        if ok {
            "loaded, its Waves pinned"
        } else {
            "NOT loaded"
        }
    ));
    sound
}

/// §3.7.3, media op 9 — one Sound media a UI state entry ran (`UiManager::media_sounds`):
/// `m_stype == 0` → `PlaySoundFromCenter(m_file as a WAVE, 1.0)`; otherwise `m_file` is a SOUND
/// TABLE (`DBObj::Get(m_file, 0x22)`) and `PlaySoundFromCenter(m_stype, table)`. The one body
/// the gameplay HUD and the pre-world screens both play through (item CG1).
pub fn play_ui_sound<S: RecordReader>(
    sound: &mut SoundManager,
    file: u32,
    stype: u32,
    portal: &mut S,
) -> Play {
    if stype == 0 {
        sound.play_from_center_wave(file, 1.0)
    } else {
        let loaded = sound.load_table(file, &mut Portal(portal));
        sound.play_from_center_type(stype, loaded.then_some(file))
    }
}

impl App {
    /// `SoundManager::Init` (§3.1) and `GetUISoundTable` (§3.7.4) — normally already run by
    /// the front end at start-up, whose manager is adopted here (item CG1); a world entered
    /// without one (a probe, `--character`) starts its own.
    pub fn init_sound(&mut self) {
        let sound = match self.ui.sound.take() {
            Some(s) => {
                self.log("[sound] the front end's SoundManager adopted (Client::InitUI, §3.1)");
                s
            }
            None => {
                let mut lines = Vec::new();
                let s = {
                    let mut portal = self.dats.portal();
                    start_sound_manager(
                        &mut self.args.preferences,
                        !self.args.no_audio_device,
                        &mut *portal,
                        &mut |l| lines.push(l),
                    )
                };
                for l in lines {
                    self.log(&l);
                }
                s
            }
        };
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_secs() as u32);
        self.sound = Some(sound);
        self.ambient_regions = self.dats.region().sounds.clone().unwrap_or_default();
        self.ambient = Some(ac_audio::ambient::Ambient::new(seed ^ 0xA3B1_E000));
        self.log(&format!(
            "[sound] ambient: {} region STB descs, {} sounds",
            self.ambient_regions.len(),
            self.ambient_regions
                .iter()
                .map(|s| s.sounds.len())
                .sum::<usize>()
        ));
    }

    /// The engine's globals re-read from the store — every `UIOption::Apply` of a
    /// `Sound.*` row writes the store first (`ui/widgets.md` §4.11.4: "write the backing
    /// global").
    pub fn sound_prefs_changed(&mut self) {
        let prefs = sound_prefs(&self.args.preferences);
        if let Some(s) = self.sound.as_mut() {
            s.prefs = prefs;
        }
    }

    /// `Device::m_bIsActiveApp` (§3.7.1): the window's focus.
    pub fn sound_set_active(&mut self, active: bool) {
        if let Some(s) = self.sound.as_mut() {
            s.active_app = active;
        }
    }

    /// Per frame: the clock, then every Sound media the UI ran (§3.7.3).
    pub fn tick_sound(&mut self) {
        // Item FT8: every tree's machines tick from the one table, so every tree's op-9
        // sounds are played — the gameplay HUD's, the open dialogs', the talk-focus popup's.
        // A dialog's media MESSAGES have no listener (the spew box listens to the HUD's rows
        // only): dropped, as a broadcast with no listener is.
        let mut sounds: Vec<(u32, usize, u32, u32)> =
            std::mem::take(&mut self.ui.gameplay.media_sounds)
                .into_iter()
                .map(|(el, f, t)| (self.ui.gameplay.elements[el].desc.element_id, el, f, t))
                .collect();
        for d in self.dialogs.open_mut() {
            d.mgr.media_messages.clear();
            sounds.extend(
                std::mem::take(&mut d.mgr.media_sounds)
                    .into_iter()
                    .map(|(el, f, t)| (d.mgr.elements[el].desc.element_id, el, f, t)),
            );
        }
        if let Some(t) = self.talk_focus.tree.as_mut() {
            t.media_messages.clear();
            sounds.extend(
                std::mem::take(&mut t.media_sounds)
                    .into_iter()
                    .map(|(el, f, ty)| (t.elements[el].desc.element_id, el, f, ty)),
            );
        }
        let now = self.now();
        let Some(mut sound) = self.sound.take() else {
            return;
        };
        sound.now = now;
        for (id, _el, file, stype) in sounds {
            let play = {
                let mut portal = self.dats.portal();
                play_ui_sound(&mut sound, file, stype, &mut *portal)
            };
            self.log_sound(&format!("media op 9 on {id:#010x}"), &play, &sound);
        }
        self.sound = Some(sound);
    }

    /// `SoundManager::SetPlayerPosition(viewer)` — `SmartBox::set_viewer` every frame with
    /// the viewer (the CAMERA): its cell, its origin, and its facing as the frame's
    /// compass heading (`FlyCamera::yaw` is radians counter-clockwise from north).
    pub fn sound_feed_listener(&mut self) {
        // §3.5.4 (A·R278): `SmartBox::Draw` runs `DrawNoBlit` → `update_viewer` →
        // `set_viewer` only while the SmartBox is not HIDDEN — the tunnel's `Hide()` stops
        // it, so the listener holds the last world camera (or the arrival's body).
        if self.world_hidden {
            return;
        }
        let mut frame = AcFrame::from_origin(self.cam.pos);
        frame.set_heading((-self.cam.yaw).to_degrees().rem_euclid(360.0));
        let p = Position::new(LandcellId(self.cam.cell), frame);
        if let Some(s) = self.sound.as_mut() {
            s.set_player_position(p);
        }
    }

    /// `SmartBox::PlayerPositionUpdated` → `set_viewer(player->m_position)` (§3.5.4 step 2):
    /// the listener becomes the player's BODY — on a teleport, at the destination.
    pub fn sound_listener_to_body(&mut self) {
        let Some(p) = self.body_position() else {
            return;
        };
        if let Some(s) = self.sound.as_mut() {
            s.set_player_position(p);
        }
        if self.world_hidden {
            self.log(&format!(
                "[sound] listener := the player's body at {:#010x} [{:.2} {:.2} {:.2}] (PlayerPositionUpdated, SmartBox hidden)",
                p.objcell.raw(),
                p.frame.origin.x,
                p.frame.origin.y,
                p.frame.origin.z
            ));
        }
    }

    /// `CPlayerSystem::Handle_Admin__Environs(v)` (`net/messages-inbound.md` §3.23): a fog
    /// arm writes the seven `LScape` override globals and the radar blank; a sound arm plays
    /// its UI-table type from centre when the player object and the UI system exist; every
    /// other `v` does nothing.
    pub fn handle_admin_environs(&mut self, v: i32) {
        use ac_world::sky::{admin_environ, AdminEnviron};
        match admin_environ(v) {
            AdminEnviron::Fog { over, radar_blank } => {
                self.atmos.lscape_time.admin = over;
                self.radar_blank = radar_blank;
                self.log(&format!(
                    "[environ] 0xEA60 v {v:#x}: override {} — ambient {} {:?}, fog {}..{} {:?}, t 0; radar {}",
                    if over.enabled { "ON" } else { "OFF (Clear)" },
                    over.ambient_level,
                    over.ambient_color,
                    over.fog_min,
                    over.fog_max,
                    over.fog_color,
                    if radar_blank { "BLANK" } else { "clear" }
                ));
            }
            AdminEnviron::Sound { sound_type } => {
                let me = self.session.player_id().map(|i| i.0);
                let has_player = me.is_some_and(|g| self.session.objects().any(|o| o.gid.0 == g));
                if !has_player {
                    self.log(&format!(
                        "[environ] 0xEA60 v {v:#x}: no player object — nothing plays"
                    ));
                    return;
                }
                self.play_ui_table_sound(sound_type, &format!("environ 0xEA60 v {v:#x}"));
            }
            AdminEnviron::SoundSilent => self.log(&format!(
                "[environ] 0xEA60 v {v:#x}: a sound slot with no sound"
            )),
            AdminEnviron::Nothing => {
                self.log(&format!("[environ] 0xEA60 v {v:#x}: no arm — nothing"))
            }
        }
    }

    /// Where an owner plays from: `m_position` — the owner's pose this frame (a server
    /// object, the player, a static, a sky object), else the session's last wire position.
    fn owner_sound_position(&mut self, key: u32) -> Option<Position> {
        let pose = if crate::play::skyfx::is_sky_key(key) {
            self.sky_owner_pose(key)
        } else {
            self.owner_pose(key)
        };
        if let Some(p) = pose {
            return Some(Position::new(
                LandcellId(p.cell),
                AcFrame::from_origin(Vec3::from_array(p.frame.origin)),
            ));
        }
        let wire = self
            .session
            .objects()
            .find(|o| o.gid.0 == key)
            .and_then(|o| o.position)?;
        Some(Position::new(
            LandcellId(wire.objcell_id),
            AcFrame::from_origin(Vec3::from_array(wire.origin)),
        ))
    }

    /// The owner's `CSoundTable` (`CPhysicsObj+0x28`): a created object's create `STABLE`
    /// (0 or absent → none); a static's or sky object's Setup `default_stable_id`.
    fn owner_sound_table(&mut self, key: u32) -> Option<u32> {
        let setup = if crate::play::skyfx::is_sky_key(key) {
            let serial = *self.sky_fx.serial_of.get(&key)?;
            self.atmos
                .lscape_time
                .sky
                .objects
                .iter()
                .flatten()
                .find(|o| o.serial == serial)
                .map(|o| o.gfx.raw())
        } else if let Some(&owner) = self.static_owner_of.get(&key) {
            self.static_home(owner)
                .map(|(s, _, _)| s.placement.did.raw())
        } else {
            return self
                .session
                .objects()
                .find(|o| o.gid.0 == key)
                .and_then(|o| o.stable_id)
                .filter(|d| *d != 0);
        };
        let setup = setup.filter(|d| d >> 24 == 0x02)?;
        if let Some(v) = self.sound_setup_stable.get(&setup) {
            return *v;
        }
        let v = self
            .dats
            .setup(DataId::new(setup))
            .and_then(|s| s.default_stable)
            .map(|d| d.raw())
            .filter(|d| *d != 0);
        self.sound_setup_stable.insert(setup, v);
        v
    }

    /// **Item UT1 — a Viewport model's sound hooks** (`ui/widgets.md` §4.7.2: `CreatureMode::Render`
    /// calls `update_position` on every scene object "with `SoundManager`'s listener swapped to
    /// the scene camera around the loop"): the listener is the scene camera for the plays and is
    /// put back after them; the source is the model in the scene's cell 0. A `SoundTableHook` is
    /// STOPPED — which sound table the clone carries (`makeObject` / `MorphToExistingObject`,
    /// §4.7.2 step 1–2) is not stated — and is logged.
    pub fn play_viewport_sounds(&mut self, element: u32) {
        let doll = if element == ac_ui::panels::paperdoll::DOLL_VIEWPORT {
            self.doll.as_mut()
        } else {
            self.avatar.as_mut()
        };
        let Some(doll) = doll else {
            return;
        };
        let (hooks, eye, model, setup) = doll.take_sounds();
        if hooks.is_empty() {
            return;
        }
        let Some(mut sound) = self.sound.take() else {
            return;
        };
        {
            let mut portal = self.dats.portal();
            play_viewport_hooks(
                &mut sound,
                &mut Portal(&mut portal),
                hooks,
                eye,
                model,
                setup,
                element,
            );
        }
        self.sound = Some(sound);
    }

    /// A sound hook's `Execute` (`physics/animation.md` §3.4.4) → `PlaySoundA` at the owner
    /// (`audio/sound.md` §3.5.1 rows 2–4).
    pub fn play_hook_sound(&mut self, key: u32, hook: HookSound) {
        let Some(pos) = self.owner_sound_position(key) else {
            self.log(&format!(
                "[sound] hook {hook:?} on {key:#010x}: no position, nothing plays"
            ));
            return;
        };
        let table = match hook {
            HookSound::Table { .. } => self.owner_sound_table(key),
            _ => None,
        };
        let Some(mut sound) = self.sound.take() else {
            return;
        };
        let play = {
            let mut portal = self.dats.portal();
            let mut rec = Portal(&mut portal);
            match hook {
                HookSound::Wave { did } => {
                    sound.ensure_sound(did, &mut rec);
                    sound.play_hook(did, &pos)
                }
                HookSound::Tweaked {
                    did,
                    probability,
                    volume,
                } => {
                    sound.ensure_sound(did, &mut rec);
                    sound.play_tweaked_hook(did, &pos, probability, volume)
                }
                HookSound::Table { sound_type } => {
                    let loaded = table.filter(|&t| sound.load_table(t, &mut rec));
                    sound.play_table_hook(sound_type, loaded, &pos)
                }
            }
        };
        // A table without the type is retail's silence (the player tables carry no
        // footstep or `Speak1` rows, `audio/sound.md` §3.7.6): logged once per owner and
        // type, not once per animation frame.
        let quiet = matches!(play.result, Err(ac_audio::Refusal::NoNode))
            && !self
                .sound_silent_logged
                .insert((key, play.sound_type.unwrap_or(0)));
        if !quiet {
            let who = self.object_name(key);
            self.log_sound(&format!("hook on {who} ({key:#010x})"), &play, &sound);
        }
        self.sound = Some(sound);
    }

    /// `SmartBox::HandleSoundEvent` → `CPhysicsObj::play_sound(type, vol)` (§3.5.1 row 1):
    /// the object's own table; no table → nothing (`NETBLOB_ERROR`).
    pub fn play_sound_event(&mut self, gid: u32, sound_type: i32, volume: f32) {
        let Some(pos) = self.owner_sound_position(gid) else {
            self.log(&format!(
                "[sound] 0xF750 type {sound_type:#x} on {gid:#010x}: no position, nothing plays"
            ));
            return;
        };
        let table = self.owner_sound_table(gid);
        let Some(mut sound) = self.sound.take() else {
            return;
        };
        let loaded = {
            let mut portal = self.dats.portal();
            table.filter(|&t| sound.load_table(t, &mut Portal(&mut portal)))
        };
        let play = sound.play_sound_event(sound_type as u32, loaded, &pos, volume);
        let who = self.object_name(gid);
        self.log_sound(
            &format!("0xF750 on {who} ({gid:#010x}) vol {volume}"),
            &play,
            &sound,
        );
        self.sound = Some(sound);
    }

    /// **Item FT6** — `ChangePosition`'s steps 21–24 alone (`world/crossing.md` §1.2 item 7):
    /// the ambient rebuild on a cell change, at W9b.
    pub fn ambient_change_position(&mut self) {
        // Item LF4: steps 21–24 run inside `ChangePosition`, which needs the player.
        let Some(pos) = self.body_position() else {
            return;
        };
        if pos.objcell.raw() == self.ambient_cell {
            return;
        }
        let now = self.now();
        let (Some(mut sound), Some(mut amb)) = (self.sound.take(), self.ambient.take()) else {
            return;
        };
        sound.now = now;
        self.ambient_cell = pos.objcell.raw();
        self.ambient_rebuild(pos, now, &mut amb, &mut sound);
        self.sound = Some(sound);
        self.ambient = Some(amb);
    }

    /// **Item FT6** — W9g `Ambient::UseTime` alone (`physics/frame.md` §3.7.2): the due heads.
    pub fn ambient_use_time(&mut self) {
        if self.body_position().is_none() {
            return;
        }
        let now = self.now();
        let (Some(mut sound), Some(mut amb)) = (self.sound.take(), self.ambient.take()) else {
            return;
        };
        sound.now = now;
        if sound.prefs.ambient_sounds_enabled {
            // Item CR3: `Ambient::UseTime` READS the region table in place
            // (`audio/sound.md` §3.6.3: the play takes the desc's table, chance
            // and volume as the last rebuild left them — nothing is copied per
            // frame). Before CR3 the whole `Vec<AmbientStb>` (37 descs, 383
            // sounds, ~8.8 KB in 38 allocations) was cloned on EVERY frame for
            // the borrow, two-thirds of the tick's time in the FP6 profile.
            let plays = amb.use_time(&self.ambient_regions, now, &mut sound);
            for p in plays {
                self.log_ambient_play(&p, &sound);
            }
        }
        self.sound = Some(sound);
        self.ambient = Some(amb);
    }

    /// Steps 21–24 (§3.6.2).
    fn ambient_rebuild(
        &mut self,
        pos: Position,
        now: f64,
        amb: &mut ac_audio::ambient::Ambient,
        sound: &mut SoundManager,
    ) {
        let enabled = sound.prefs.ambient_sounds_enabled;
        // Step 1.
        amb.init_sounds(pos);
        // Step 2 — only outdoors or `seen_outside`: the nine full-detail blocks' land cells,
        // each offering its south-west vertex (with its height) to its terrain's desc.
        let outside = self.scene.seen_outside;
        let mut offers: Vec<(usize, Position)> = Vec::new();
        if outside {
            let region = self.dats.region();
            let centre = self.scene.lscape.load_point();
            for (bw, blk) in self.scene.lscape.loaded() {
                let Some(c) = centre else { break };
                if ac_world::lscape::block_detail_of(c, bw).divisor != 1 {
                    continue;
                }
                for x in 0..8usize {
                    for y in 0..8usize {
                        let v = x * 9 + y;
                        let word = u32::from(blk.land.terrain[v]);
                        let (ty, slot) = (
                            ((word >> 2) & 0x1F) as usize,
                            ((word >> 11) & 0x1F) as usize,
                        );
                        if slot >= region.num_scene_types(ty) {
                            continue;
                        }
                        let Some(desc) = region
                            .scene_type_index(ty, slot)
                            .and_then(|st| region.scene_types.as_ref()?.get(st as usize))
                            .and_then(|st| st.stb_index)
                            .map(|i| i as usize)
                            .filter(|&i| i < self.ambient_regions.len())
                        else {
                            continue;
                        };
                        let z = region.height_table[usize::from(blk.land.height[v])];
                        let origin = Vec3::new(x as f32 * 24.0, y as f32 * 24.0, z);
                        let cell = (bw << 16) | (x as u32 * 8 + y as u32 + 1);
                        offers.push((
                            desc,
                            Position::new(LandcellId(cell), AcFrame::from_origin(origin)),
                        ));
                    }
                }
            }
        }
        {
            let mut portal = self.dats.portal();
            let mut rec = Portal(&mut portal);
            for (desc, point) in &offers {
                let stb = &self.ambient_regions[*desc];
                amb.init_sound_table(*desc, stb, sound, &mut rec);
                if enabled {
                    amb.add_sound(*desc, stb, point);
                }
            }
        }
        // Steps 3 and 4 — the table read in place here too (item CR3).
        let plays = if enabled {
            amb.update_play_queue(&self.ambient_regions, now, sound)
        } else {
            Vec::new()
        };
        let released = amb.release_sound_tables(sound);
        let intermit = amb
            .sounds
            .iter()
            .filter(|s| {
                matches!(s.kind, ac_audio::ambient::Kind::Intermit { .. }) && s.sound_count > 0.0
            })
            .count();
        let constant = amb
            .sounds
            .iter()
            .filter(|s| {
                matches!(s.kind, ac_audio::ambient::Kind::Constant { .. }) && s.sound_count > 0.0
            })
            .count();
        let descs: std::collections::BTreeSet<usize> = amb
            .sounds
            .iter()
            .filter(|s| s.sound_count > 0.0)
            .map(|s| s.desc)
            .collect();
        self.log(&format!(
            "[sound] ambient rebuild at {:#010x} ({}): {} cell offers, total weight {:.3}, descs {:?}, {intermit} intermittent + {constant} continuous in range; {} known; tables released {:x?}",
            pos.objcell.raw(),
            if outside { "outdoors / seen_outside" } else { "sealed — no region ambient" },
            offers.len(),
            amb.total,
            descs,
            amb.sounds.len(),
            released
        ));
        for s in amb.sounds.iter().filter(|s| s.sound_count > 0.0) {
            let d = &self.ambient_regions[s.desc].sounds[s.index];
            let share = if amb.total > 0.0 {
                s.sound_count / amb.total
            } else {
                0.0
            };
            let what = match &s.kind {
                ac_audio::ambient::Kind::Intermit { play_chance, dirs } => format!(
                    "intermittent chance {play_chance:.3} (base {}), {} dirs",
                    d.base_chance,
                    dirs.len()
                ),
                ac_audio::ambient::Kind::Constant { current_volume } => {
                    format!("continuous volume {current_volume:.3} (base {})", d.volume)
                }
            };
            self.log(&format!(
                "[sound]   desc {} #{} type {:#04x} {}: share {share:.3}, {what}, rate {}..{} s",
                s.desc,
                s.index,
                d.sound_type,
                ac_dat::soundtable::sound_type_name(d.sound_type).unwrap_or("?"),
                d.min_rate,
                d.max_rate
            ));
        }
        for p in plays {
            self.log_ambient_play(&p, sound);
        }
    }

    fn log_ambient_play(&mut self, p: &ac_audio::ambient::AmbientPlay, sound: &SoundManager) {
        let kind = if p.continuous {
            "continuous"
        } else {
            "intermittent"
        };
        let head = format!(
            "ambient {kind} desc {} #{} type {:#04x}",
            p.desc, p.index, p.sound_type
        );
        match &p.play {
            Some(play) => {
                let off = p
                    .offset
                    .map(|o| format!(" at offset ({:.1}, {:.1})", o.x, o.y))
                    .unwrap_or_default();
                self.log_sound(
                    &format!("{head}{off}, next in {:.2} s", p.interval.unwrap_or(0.0)),
                    play,
                    sound,
                );
            }
            None if !p.can_hear => self.log(&format!("[sound] {head}: CanHear no — off the queue")),
            None => self.log(&format!(
                "[sound] {head}: PlayNow no — next try in {:.2} s",
                p.interval.unwrap_or(0.0)
            )),
        }
    }

    /// `gmSmartBoxUI::BeginTeleportAnimation` / `UseTime`'s fade-out edge (§3.7.4):
    /// `PlaySoundFromCenter(type, GetUISoundTable())`.
    pub fn play_ui_table_sound(&mut self, sound_type: u32, what: &str) {
        let Some(mut sound) = self.sound.take() else {
            return;
        };
        let play = sound.play_from_center_type(sound_type, Some(UI_SOUND_TABLE));
        self.log_sound(what, &play, &sound);
        self.sound = Some(sound);
    }

    fn log_sound(&mut self, what: &str, play: &Play, sound: &SoundManager) {
        self.log(&format!(
            "[sound] {what}: {play} (voices sounding {})",
            sound.sounding()
        ));
    }
}
