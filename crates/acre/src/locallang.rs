//! **Item LF2 — the local language** (`ui/prefs.md` §2.3.8 (c), `dat/dataid.md` §3.1, A·R421).
//!
//! `Client::GetLanguage`: the `-language` string (`Client+0x88`), empty unless given, mapped
//! **case-insensitively** through `EnumMapper::GetEnum(0xC, name)` — master-map row 1 (EMAPPER)
//! → row `0xC` → `0x22000005` *Languages*, whose base `0x22000008` holds `0 Invalid`, `1 English`
//! — falling back to `Client+0xA4`, which the constructor sets to **1**. `InitDatabase` hands the
//! id to `DBCache::SetLocalLanguage` → `CLCache::SetLanguageInternal`: `GetString(0xC, id)` → the
//! name, `client_local_<Name>.dat`, the file opened — and **only then** `m_LocalLanguage` := the
//! id, which `GetLocalLanguage` returns as the `0xF7E6` `clientLanguage`. A failed lookup or open
//! is the `0xCA` error box, and the client does not start.

use std::path::Path;
use std::sync::OnceLock;

use ac_dat::enummapper::{EnumMapper, EnumMapperChain};
use ac_dat::Container;
use ac_types::DataId;

/// `Client+0xA4`'s constructor value: the id used for an empty or unknown `-language`.
pub const DEFAULT_LANGUAGE_ID: u32 = 1;
/// Master-map row 1 = EMAPPER (`dat/didmapper.md` §3.3).
const MAP_EMAPPER: u32 = 0x1;
/// EMAPPER row `0xC` → the *Languages* mapper (`0x22000005`).
const EMAPPER_ROW_LANGUAGES: u32 = 0xC;

/// The language `SetLanguageInternal` opened: `m_LocalLanguage` and the local DAT's file name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalLanguage {
    /// `DBCache::m_LocalLanguage` (`+0x124`) — the `0xF7E6` `clientLanguage`.
    pub id: u32,
    /// `client_local_<Name>.dat`.
    pub file: String,
}

static CURRENT: OnceLock<LocalLanguage> = OnceLock::new();

/// The language `InitDatabase` set. A process that never ran [`init_database`] (the
/// headless tools) has the constructor default's: id 1, `client_local_English.dat`.
/// [DERIVED — item FX6: a headless run's language is the ctor's id without the open; the
/// windowed client always runs `InitDatabase` first.]
pub fn current() -> LocalLanguage {
    CURRENT.get().cloned().unwrap_or_else(|| LocalLanguage {
        id: DEFAULT_LANGUAGE_ID,
        file: "client_local_English.dat".into(),
    })
}

/// `InitDatabase`'s language half: resolve `-language`, check the local file opens, record it.
/// `Err` is the text of the `0xCA` box — the caller shows it and does not start.
pub fn init_database(install: &Path, language: &str) -> Result<LocalLanguage, String> {
    let lang = resolve(install, language)?;
    let _ = CURRENT.set(lang.clone());
    Ok(lang)
}

fn resolve(install: &Path, language: &str) -> Result<LocalLanguage, String> {
    let mut portal = Container::open(&install.join("client_portal.dat"))
        .map_err(|e| format!("client_portal.dat: {e}"))?;
    let chain = languages(&mut portal);
    // `GetLanguage`: an empty string, or one the map does not know, is `Client+0xA4`.
    let id = if language.is_empty() {
        DEFAULT_LANGUAGE_ID
    } else {
        chain.id_for(language).unwrap_or(DEFAULT_LANGUAGE_ID)
    };
    // `SetLanguageInternal` (1): the name, else the `0xCA` box.
    let name = chain
        .name_for(id)
        .map(|n| String::from_utf8_lossy(n).into_owned())
        .ok_or_else(|| format!("no language name for id {id} (EnumMapper 0xC)"))?;
    // (2)–(3): the file found and opened; (4) only then `m_LocalLanguage`.
    let file = format!("client_local_{name}.dat");
    Container::open(&install.join(&file)).map_err(|e| format!("{file}: {e}"))?;
    Ok(LocalLanguage { id, file })
}

/// Map `0xC`: master-map row 1 → EMAPPER row `0xC` → the mapper, then its base chain.
fn languages(portal: &mut Container<ac_dat::container::DatFile>) -> EnumMapperChain {
    let read_mapper = |portal: &mut Container<ac_dat::container::DatFile>, did: u32| {
        let e = portal.lookup(DataId(did)).ok()??;
        EnumMapper::parse(&portal.read(&e).ok()?).ok()
    };
    let mut tables = Vec::new();
    let first = ac_dat::didmapper::did_by_enum(portal, MAP_EMAPPER, EMAPPER_ROW_LANGUAGES);
    let mut did = first;
    while let Some(d) = did.filter(|d| *d != 0) {
        let Some(m) = read_mapper(portal, d) else {
            break;
        };
        // Item FX6: the base chain walked to its root (`m_base_emp_did` 0, `types/enums.md`
        // §11.4) — no table cap.
        did = Some(m.base);
        tables.push(m);
    }
    EnumMapperChain { tables }
}
