//! The world's atmosphere clock — `SmartBox::UseTime`'s tail as `render/lighting.md`
//! §3.9 orders it: `CPhysics::UseTime`'s texture scroll (`render/sky.md` §3.6.2), then
//! `GameTime::UseTime` and `LScape::UseTime` (the sky objects every frame, the fog
//! block every 0.8 s with the light tick nested inside, §3.6–§3.8), then
//! `SmartBox::DisableFogging` on a map-mode edge (`render/camera.md` §3.6).
//!
//! It lives in a lib crate, not in `play::app`, so that an offline replay of world
//! entry (`cargo xtask sky-entry`) runs the window's own body, frame for frame.

use crate::scene::Dats;
use crate::worldframe::Atmosphere;
use ac_types::DataId;
use std::collections::{HashMap, HashSet};

/// The state `App` carries for the sky, the light and the fog.
#[derive(Debug, Clone, Default)]
pub struct AtmosphereClock {
    /// `GameTime` + `LScape::UseTime`'s ticks and `LScape::sky`.
    pub lscape_time: ac_world::sky::LScapeTime,
    /// `RenderDeviceD3D`'s fog cache (`render/lighting.md` §3.8.2).
    pub fog: ac_render::fog::FogDevice,
    /// The map-mode state `SmartBox::DisableFogging` last saw.
    pub fog_map_mode: bool,
    /// `Render::world_lights` (`render/lighting.md` §3.6.7).
    pub world_lights: ac_render::lighting::WorldLights,
    /// `LScape`'s four stored lighting values from the last light tick.
    pub landscape_lighting: Option<ac_world::sky::Lighting>,
    /// `CPhysics::texture_velocity_gids` (`render/sky.md` §3.6.2).
    pub gfx_velocities: ac_world::sky::GfxVelocities,
    /// The sky objects whose `SetTextureVelocity` has run, by serial — once, at
    /// `GameSky::MakeObject`; a re-made object registers again.
    pub sky_registered: HashSet<u64>,
    /// A sky Setup's part GfxObjs, read once per DataId (`part->gfxobj[0]`).
    pub sky_part_cache: HashMap<DataId, Vec<DataId>>,
    /// `LScape::weather_enabled` (`render/sky.md` §3.10) — on at load; its one
    /// writer is `App::enable_weather_from_option` (option `0x04`, §3.10.1).
    pub weather_enabled: ac_world::sky::WeatherEnabled,
    /// The last count of live `properties & 4` sky objects the log printed.
    pub weather_live_seen: Option<usize>,
}

impl AtmosphereClock {
    /// One frame, after the physics sweep: `sweep_delta` is its `delta` (`None`
    /// when the 30 Hz gate held), `loaded` is `LScape::loaded_cell_id != 0`,
    /// `fog_enabled` is `m_fFogEnabled` (`worldframe::distance_fog_enabled`),
    /// `map_mode` is `CameraSet::in_map_mode`, `held` answers whether a world or viewport
    /// renderer holds a live device mesh of a GfxObj (item TEXV1, `WorldGpu::holds_gfx`).
    #[allow(clippy::too_many_arguments)]
    pub fn tick(
        &mut self,
        dats: &mut Dats,
        now: f64,
        sweep_delta: Option<f64>,
        loaded: bool,
        fog_enabled: bool,
        map_mode: bool,
        held: &dyn Fn(DataId) -> bool,
    ) {
        // `CPhysics::UseTime`'s tail (`render/sky.md` §3.6.2): the texture
        // velocities advance by the sweep's own delta, only on a frame the
        // 30 Hz gate opened (`physics/frame.md` §3.4); an entry whose GfxObj
        // `GetIfUsing` does not answer drops out. [DERIVED — item TEXV1:
        // `DBCache::GetDBOCache(6)->GetIfUsing(id)` is the GfxObj record cache's
        // "link count > 1" (§3.12 (c)); this client keeps no such cache, so "in
        // use" = a live sky object's part holds it, or `held(id)` — a live device
        // mesh of it on a world or viewport renderer. An object whose parts are on
        // no device (parked, never uploaded) does not hold its GfxObjs here.]
        if let Some(dt) = sweep_delta {
            let live: HashSet<DataId> = self.sky_parts_live(dats).into_iter().collect();
            self.gfx_velocities
                .update(dt as f32, |id| live.contains(&id) || held(id));
        }
        // `GameTime::UseTime`, then `LScape::UseTime` — nothing until the table
        // has a viewer cell; the sky objects every frame; the fog block every
        // 0.8 s with the light tick nested inside (`render/lighting.md` §3.9).
        let region = dats.region();
        let tick = self.lscape_time.use_time(
            &region.game_time,
            region.sky.as_ref(),
            now,
            loaded,
            self.weather_enabled.0,
            fog_enabled,
        );
        self.register_sky_velocities(dats);
        // The admin override's blend, one line per blended tick (`render/sky.md` §3.10.2,
        // item SN4) — `t` as it stands AFTER this tick's `+0.04f`s.
        let o = self.lscape_time.admin;
        if o.enabled && (tick.lighting.is_some() || tick.fog.is_some()) {
            println!(
                "[environ] tick t={:.8}: light {:?} fog {:?}",
                o.transition,
                tick.lighting.map(|l| (l.amb_level, l.amb_color)),
                tick.fog.flatten().map(|f| (f.start, f.end, f.color))
            );
        }
        if let Some(l) = tick.lighting {
            // `set_landscape_lighting` → `world_lights`; `SmartBox::creature_mode`
            // is 0 in the world.
            self.world_lights.set_landscape_lighting(&l, false);
            self.landscape_lighting = Some(l);
        }
        if let Some(fog) = tick.fog {
            self.fog.apply_fog_tick(fog_enabled, fog);
        }
        if map_mode != self.fog_map_mode {
            self.fog_map_mode = map_mode;
            self.fog.set_system_disabled(map_mode);
        }
    }

    /// `SmartBox::Reset(1)` at Exit to Character, as the atmosphere sees it
    /// (`render/sky.md` §3.12, `render/lighting.md` §3.10). KEPT: `GameTime`,
    /// LScape's four lit statics (`landscape_lighting`), the two tick clocks and
    /// `m_fAlwaysDaylight` (inside `lscape_time`), `Render::world_lights`, the
    /// texture registry (its entries drop at the next sweep, [`Self::tick_idle`]).
    /// DESTROYED: the sky objects (`GameSky::SetInactive`). RESET: the device's
    /// fog cache — the 800×600 display-mode change runs `SetDefaultDeviceStates`
    /// (§3.10 (e)) — and with it the map-mode latch.
    pub fn reset_for_relogin(&mut self) {
        self.lscape_time.sky.set_inactive();
        self.sky_registered.clear();
        self.fog = ac_render::fog::FogDevice::default();
        self.fog_map_mode = false;
    }

    /// `LScape::release_all`'s sky half on a move into a SEALED cell
    /// (`render/sky.md` §3.12 (b): `CellManager::ChangePosition` releases the
    /// landscape on entering a cell that does not see outside) —
    /// `GameSky::SetInactive`, every sky object destroyed. Nothing else of the
    /// relogin reset runs here. Answers how many objects went.
    pub fn release_sky(&mut self) -> usize {
        let n = self.lscape_time.sky.objects.iter().flatten().count();
        self.lscape_time.sky.set_inactive();
        n
    }

    /// A main-loop pass with no world loaded — character selection
    /// (`render/sky.md` §3.12): `CPhysics::UseTime`'s texture pass on the
    /// sweep's delta with no live sky object, so every entry drops (§3.12 (c)) —
    /// unless a front-end viewport still holds the GfxObj (`held`, item TEXV1: the
    /// creator's preview model); then `GameTime::UseTime` (§3.12 (d)).
    /// `LScape::UseTime` returns at its first test while `loaded_cell_id` is 0,
    /// so nothing else runs — the two tick clocks are not advanced
    /// (`lighting.md` §3.10 (d)).
    pub fn tick_idle(
        &mut self,
        gt: Option<&ac_dat::region::GameTime>,
        now: f64,
        sweep_delta: Option<f64>,
        held: &dyn Fn(DataId) -> bool,
    ) {
        if let Some(dt) = sweep_delta {
            self.gfx_velocities.update(dt as f32, held);
        }
        if let Some(gt) = gt {
            self.lscape_time.clock.use_time(gt, now);
        }
    }

    /// A sky object's part GfxObjs — the GfxObj itself, or a Setup's parts.
    pub(crate) fn sky_part_gfx(&mut self, dats: &mut Dats, did: DataId) -> Vec<DataId> {
        if ac_dat::did::divine_type(did) != ac_dat::did::DB_TYPE_SETUP {
            return vec![did];
        }
        if let Some(v) = self.sky_part_cache.get(&did) {
            return v.clone();
        }
        let v = match ac_world::block::PortalSource::setup(&mut dats.portal(), did) {
            Ok(Some(s)) => s.parts.clone(),
            _ => Vec::new(),
        };
        self.sky_part_cache.insert(did, v.clone());
        v
    }

    /// Every GfxObj a live sky object's parts hold.
    fn sky_parts_live(&mut self, dats: &mut Dats) -> Vec<DataId> {
        let dids: Vec<DataId> = self
            .lscape_time
            .sky
            .objects
            .iter()
            .flatten()
            .map(|o| o.gfx)
            .collect();
        dids.into_iter()
            .flat_map(|d| self.sky_part_gfx(dats, d))
            .collect()
    }

    /// `GameSky::MakeObject`'s `SetTextureVelocity(x, y)` when either is
    /// non-zero — once per materialised object, into every part's GfxObj
    /// (`CPhysics::AddGfxVelocity`, `render/sky.md` §3.6.2).
    fn register_sky_velocities(&mut self, dats: &mut Dats) {
        let made: Vec<(u64, DataId, [f32; 2])> = self
            .lscape_time
            .sky
            .objects
            .iter()
            .flatten()
            .map(|o| (o.serial, o.gfx, o.tex_velocity))
            .collect();
        for (serial, gfx, [u, v]) in &made {
            if self.sky_registered.contains(serial) {
                continue;
            }
            if *u != 0.0 || *v != 0.0 {
                for part in self.sky_part_gfx(dats, *gfx) {
                    self.gfx_velocities.add(part, *u, *v);
                }
            }
        }
        self.sky_registered = made.iter().map(|(s, _, _)| *s).collect();
    }

    /// This frame's [`Atmosphere`]: the fog device's states, the landscape
    /// lighting and `world_lights`, `GameSky::Draw(0)`'s objects, `Draw(1)`'s
    /// — only while `weather_enabled` and `player_outside`
    /// (`SmartBox::is_player_outside`, the PLAYER's cell word `& 0xFFFF <
    /// 0x100`: `render/sky.md` §3.2's body test with `pass == 1`) — and each
    /// registered GfxObj's texture translation.
    pub fn atmosphere(&self, player_outside: bool) -> Atmosphere {
        let weather = self.weather_enabled.0;
        // `GameSky::Draw`: `SetFFFogEnable(m_override_enabled)` for both passes, and pass
        // 0 skips the cloud dish when the device then reports fog on (§3.2 / §3.10.2).
        let sky_fog = self.fog.enable_for(self.lscape_time.admin.enabled);
        Atmosphere {
            fog: self.fog.state(),
            sky_fog,
            lighting: self.landscape_lighting,
            lights: self.world_lights,
            sky: self
                .lscape_time
                .sky
                .pass0(weather, sky_fog)
                .cloned()
                .collect(),
            sky_after: if player_outside {
                self.lscape_time.sky.pass1(weather).cloned().collect()
            } else {
                Vec::new()
            },
            sky_particles: crate::worldframe::SkyParticles::default(),
            uv: self.uv_deltas(),
        }
    }

    /// **Item TEXV1** — `m_vUVDelta` per registered GfxObj as `UpdateTexVelocity` left it
    /// (`render/sky.md` §3.6.2): what every renderer's per-subset read answers this frame
    /// (`StaticsRenderer::set_uv_deltas`).
    pub fn uv_deltas(&self) -> Vec<(DataId, [f32; 2])> {
        self.gfx_velocities
            .descs
            .iter()
            .map(|d| (d.id, d.total))
            .collect()
    }
}
