//! panel-view — build a panel (`panels.md` §6) from the real DATs and
//! write the composed frame as a PNG. The manual eyeball tool behind the
//! per-panel screenshot gates:
//!
//! ```text
//! cargo run -p ac-ui --bin panel-view -- [out.png]
//! ```
//!
//! Needs `$AC_INSTALL`. Sample vitals values are fixed here (the live
//! binding to the M9 sheet is acre's; the gate builds real fixture
//! state) — the point is the pipe: DAT -> desc resolution -> widget tree
//! -> binding read-through -> text/media raster -> composed pixels.

use ac_dat::font::Font;
use ac_dat::texture::{DecodedImage, Palette, RenderSurface};
use ac_dat::Container;
use ac_types::DataId;
use ac_ui::binding::{Bindings, MeterValue};
use ac_ui::draw::{build_draw_list, compose, DrawCtx, TextProps};
use ac_ui::panels;
use ac_ui::text::FontAtlas;
use ac_ui::tree::UiManager;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

struct SampleVitals;

impl Bindings for SampleVitals {
    fn meter(&self, element_id: u32) -> Option<MeterValue> {
        match element_id {
            panels::vitals::HEALTH_METER => Some(MeterValue::new(75, 100)),
            panels::vitals::STAMINA_METER => Some(MeterValue::new(50, 120)),
            panels::vitals::MANA_METER => Some(MeterValue::new(10, 200)),
            _ => None,
        }
    }
    fn text(&self, element_id: u32) -> Option<String> {
        let meter_of = |label: u32| match label {
            panels::vitals::HEALTH_LABEL => Some(panels::vitals::HEALTH_METER),
            panels::vitals::STAMINA_LABEL => Some(panels::vitals::STAMINA_METER),
            panels::vitals::MANA_LABEL => Some(panels::vitals::MANA_METER),
            _ => None,
        };
        self.meter(meter_of(element_id)?)
            .map(|m| m.current.to_string())
    }
}

fn main() -> Result<(), String> {
    let out_path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "vitals.png".into());
    let install = std::env::var("AC_INSTALL").map_err(|_| "AC_INSTALL is not set".to_string())?;
    let install = Path::new(&install);
    let mut portal = Container::open(&install.join("client_portal.dat"))
        .map_err(|e| format!("client_portal.dat: {e}"))?;
    let mut local = Container::open(&install.join("client_local_English.dat"))
        .map_err(|e| format!("client_local_English.dat: {e}"))?;

    // The master table first (uilayout.md §4: a parse dependency), then
    // every layout — base references reach across records.
    let ac_ui::resolve::UiDats { mp, set, strings } =
        ac_ui::resolve::UiDats::load(&mut portal, &mut local)?;

    let mut mgr = UiManager::new();
    mgr.register_engine_widgets();
    panels::register_game_widgets(&mut mgr);
    let root = panels::build(&mut mgr, &set, &panels::vitals::DEF).map_err(|e| e.to_string())?;
    panels::require(&mgr, panels::vitals::FETCHED)?;

    let ctx = DrawCtx {
        origin: (0, 0),
        text_props: TextProps::from_master(&mp),
        strings: Some(&strings),
        cell_chrome: None,
        scopes: &[],
        alpha_of: None,
    };
    let items = build_draw_list(&mgr, root, &SampleVitals, &ctx);
    // Pre-load the fonts the list names (one &mut Container at a time).
    let mut fonts: HashMap<u32, Option<Arc<FontAtlas>>> = HashMap::new();
    for it in &items {
        if let ac_ui::draw::DrawItem::Text { style, .. } = it {
            if let Some(did) = style.font {
                fonts
                    .entry(did)
                    .or_insert_with(|| load_font(&mut portal, did));
            }
        }
    }
    // The resolver hands out borrows (item INVUI1): one pass names the surfaces the list
    // reads, they are decoded, and the second pass composes from them.
    let mut wanted: Vec<u32> = Vec::new();
    let _ = compose(
        &items,
        800,
        600,
        &mut |did| {
            wanted.push(did);
            None
        },
        &mut |did| fonts.get(&did).cloned().flatten(),
    );
    let mut cache: HashMap<u32, Option<DecodedImage>> = HashMap::new();
    for did in wanted {
        cache
            .entry(did)
            .or_insert_with(|| decode_surface(&mut portal, did));
    }
    let frame = compose(
        &items,
        800,
        600,
        &mut |did| cache.get(&did).and_then(Option::as_ref),
        &mut |did| fonts.get(&did).cloned().flatten(),
    );
    let png = ac_render::png::encode_rgba(800, 600, &frame);
    std::fs::write(&out_path, png).map_err(|e| format!("{out_path}: {e}"))?;
    println!(
        "wrote {out_path}: {} draw items, {} lit pixels",
        items.len(),
        frame.iter().skip(3).step_by(4).filter(|&&a| a != 0).count()
    );
    Ok(())
}

fn decode_surface(
    portal: &mut Container<ac_dat::container::DatFile>,
    did: u32,
) -> Option<DecodedImage> {
    let e = portal.lookup(DataId(did)).ok()??;
    let bytes = portal.read(&e).ok()?;
    let rs = RenderSurface::parse(&bytes).ok()?;
    let pal = match rs.palette_did {
        Some(p) => {
            let pe = portal.lookup(p).ok()??;
            Some(Palette::parse(&portal.read(&pe).ok()?).ok()?)
        }
        None => None,
    };
    // `decode_rgba`, not `decode`: a RAW_JPEG record stores an undecoded JFIF
    // stream (`texture.md` §3.6) and the UI draws real pixels — the
    // character-selection background is one (`ui/frontend.md` §5.1.1).
    rs.decode_rgba(pal.as_ref(), false).ok()
}

fn load_font(
    portal: &mut Container<ac_dat::container::DatFile>,
    did: u32,
) -> Option<Arc<FontAtlas>> {
    let e = portal.lookup(DataId(did)).ok()??;
    let font = Font::parse(&portal.read(&e).ok()?).ok()?;
    // Item UM3: the layer is the surface's A8 texels as stored (`world/memory.md` S12.1).
    let e = portal.lookup(DataId(font.fg_surface)).ok()??;
    let rs = RenderSurface::parse(&portal.read(&e).ok()?).ok()?;
    if rs.format.id != 0x1C {
        return None;
    }
    let fg = Arc::new(ac_ui::text::A8Image {
        width: rs.width,
        height: rs.height,
        data: rs.data,
    });
    FontAtlas::with_layers(font, ac_ui::text::FontLayers { fg, bg: None }).map(Arc::new)
}
