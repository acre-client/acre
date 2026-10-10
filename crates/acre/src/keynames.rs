//! A binding's name — `CInputManager_WIN32::GetNameFromKey` (`ui/panels.md` §6.33.4,
//! A·R308 / A·R319): the modifier names, then the key's, joined by `ID_KeyDescDelimiter`.
//!
//! **One control's name** comes, in order, from the device check, the two string tables
//! keyed by the writer's spelling (the key table `0x2300000A` holds `DIK_LMENU` *Left Alt*
//! and `DIK_LCONTROL` *Left Ctrl*; the meta table `0x2300000B` `DIK_LWIN` / `DIK_RWIN`
//! *Windows*), and otherwise **DirectInput's own** `GetObjectInfo(DIPH_BYOFFSET)` →
//! `tszName` — never `GetKeyNameText`, which differs on 26 of 127 keys (the default numpad
//! `*` / `-` / `+` among them). On Windows this module calls DirectInput 8 exactly so;
//! elsewhere there is no OS function that gives retail's text, and §6.33.15's US-English
//! table (retail's names on layout `00000409`) stands in — declared (item KB1).

use ac_dat::keymap::ControlSpec;
use ac_ui::draw::StringTables;
use ac_ui::keymap::{MasterInputMap, QualifiedControl};

/// Table enum 4 (`0x2300000A`) — the key path's names by writer spelling.
pub const KEY_TABLE: u32 = 0x2300_000A;
/// Table enum 5 (`0x2300000B`) — the meta path's.
pub const META_TABLE: u32 = 0x2300_000B;
/// Table enum 3 (`0x23000007`) — `ID_KeyDescDelimiter`.
pub const DELIMITER_TABLE: u32 = 0x2300_0007;

/// `GetNameFromKey(QualifiedControl)` (§6.33.4): the metamode's bits walked from bit 0
/// upward, each named by the FIRST meta-key row of the live map carrying that mask (the
/// meta path), then the key (the key path); an empty key name makes the whole name empty.
pub fn name_of(live: &MasterInputMap, strings: &StringTables, qc: &QualifiedControl) -> String {
    let key = control_name(live, strings, qc.control, KEY_TABLE);
    if key.is_empty() {
        return String::new();
    }
    let delimiter = strings
        .get_named(DELIMITER_TABLE, "ID_KeyDescDelimiter")
        .map(|e| e.render(|_| None))
        .unwrap_or_else(|| "+".to_string());
    let mut parts = Vec::new();
    for bit in 0..32 {
        let mask = 1u32 << bit;
        if qc.metamode & mask == 0 {
            continue;
        }
        if let Some(&(spec, _)) = live.meta_keys.iter().find(|(_, m)| *m == mask) {
            // [DERIVED — a modifier whose own name is empty is left out of the join (the
            // spec states the empty-KEY case only). Item KB1.]
            let n = control_name(live, strings, spec, META_TABLE);
            if !n.is_empty() {
                parts.push(n);
            }
        }
    }
    parts.push(key);
    parts.join(&delimiter)
}

/// `GetNameFromKey_Internal(spec, table)` (§6.33.4 steps 1–4).
pub fn control_name(
    live: &MasterInputMap,
    strings: &StringTables,
    spec: ControlSpec,
    table: u32,
) -> String {
    // 1. The device must be in the live device list.
    let Some(device) = live.devices.get(usize::from(spec.device())) else {
        return String::new();
    };
    let device_type = device.device_type;
    // The virtual device (no interface) names only control 1, `DIV_MOUSELOOK`.
    if device_type == DEVICE_VIRTUAL {
        return if spec.key() == 1 {
            "Mouse-Look".to_string()
        } else {
            String::new()
        };
    }
    // 2. The writer's spelling, looked up in the table.
    let base = ac_ui::keymap::controls::name_by_semantic(device_type, spec.key())
        .and_then(|spelling| strings.get_named(table, spelling))
        .map(|e| e.render(|_| None))
        // 3. Otherwise DirectInput's own name.
        .or_else(|| object_name(device_type, spec.key()))
        .unwrap_or_default();
    if base.is_empty() {
        return base;
    }
    // 4. A sub-control 1–6 appends its word: `ID_KeyNameWithSubControl` = "{KEY} {SUBCONTROL}".
    // [DERIVED — the six words and the "{KEY} {SUBCONTROL}" join are the spec's quoted English,
    // not read from their string table (the tokens are not named). Item KB1.]
    let word = match spec.sub() {
        1 => "Up",
        2 => "Down",
        3 => "Up",
        4 => "Right",
        5 => "Down",
        6 => "Left",
        _ => return base,
    };
    format!("{base} {word}")
}

/// `DeviceType` (`types/enums.md` §11.7): keyboard 1, mouse 2, virtual 4.
pub const DEVICE_KEYBOARD: u8 = 1;
pub const DEVICE_MOUSE: u8 = 2;
pub const DEVICE_VIRTUAL: u8 = 4;

/// DirectInput's name of the object at `offset` of the keyboard (`c_dfDIKeyboard`: the
/// offset IS the DIK code) or the mouse (`c_dfDIMouse2`) — `IDirectInputDevice8A::
/// GetObjectInfo(DIPH_BYOFFSET)` → `tszName`. `None` = no such device or object.
#[cfg(windows)]
pub fn object_name(device_type: u8, offset: u16) -> Option<String> {
    di::object_name(device_type, offset)
}

/// Off Windows: §6.33.15's table — what retail shows on a US-English layout — keyed by
/// DIK / mouse offset. [DERIVED — no DirectInput here; a non-US layout's names are
/// UNKNOWN on this platform (§6.33.4 "What a client does"). Item KB1.]
#[cfg(not(windows))]
pub fn object_name(device_type: u8, offset: u16) -> Option<String> {
    us_table_name(device_type, offset).map(str::to_string)
}

/// §6.33.15's third block — the whole DirectInput name table of the capture machine
/// (US English `00000409`, a 5-button mouse).
pub fn us_table_name(device_type: u8, offset: u16) -> Option<&'static str> {
    match device_type {
        DEVICE_KEYBOARD => US_KEYS.iter().find(|(k, _)| *k == offset).map(|(_, n)| *n),
        DEVICE_MOUSE => US_MOUSE.iter().find(|(k, _)| *k == offset).map(|(_, n)| *n),
        _ => None,
    }
}

const US_MOUSE: [(u16, &str); 8] = [
    (0x00, "X-axis"),
    (0x04, "Y-axis"),
    (0x08, "Wheel"),
    (0x0C, "Button 0"),
    (0x0D, "Button 1"),
    (0x0E, "Button 2"),
    (0x0F, "Button 3"),
    (0x10, "Button 4"),
];

const US_KEYS: [(u16, &str); 127] = [
    (0x01, "Esc"),
    (0x02, "1"),
    (0x03, "2"),
    (0x04, "3"),
    (0x05, "4"),
    (0x06, "5"),
    (0x07, "6"),
    (0x08, "7"),
    (0x09, "8"),
    (0x0A, "9"),
    (0x0B, "0"),
    (0x0C, "-"),
    (0x0D, "="),
    (0x0E, "Backspace"),
    (0x0F, "Tab"),
    (0x10, "Q"),
    (0x11, "W"),
    (0x12, "E"),
    (0x13, "R"),
    (0x14, "T"),
    (0x15, "Y"),
    (0x16, "U"),
    (0x17, "I"),
    (0x18, "O"),
    (0x19, "P"),
    (0x1A, "["),
    (0x1B, "]"),
    (0x1C, "Enter"),
    (0x1D, "Ctrl"),
    (0x1E, "A"),
    (0x1F, "S"),
    (0x20, "D"),
    (0x21, "F"),
    (0x22, "G"),
    (0x23, "H"),
    (0x24, "J"),
    (0x25, "K"),
    (0x26, "L"),
    (0x27, ";"),
    (0x28, "'"),
    (0x29, "`"),
    (0x2A, "Shift"),
    (0x2B, "\\"),
    (0x2C, "Z"),
    (0x2D, "X"),
    (0x2E, "C"),
    (0x2F, "V"),
    (0x30, "B"),
    (0x31, "N"),
    (0x32, "M"),
    (0x33, ","),
    (0x34, "."),
    (0x35, "/"),
    (0x36, "Right Shift"),
    (0x37, "*"),
    (0x38, "Alt"),
    (0x39, "Space"),
    (0x3A, "Caps Lock"),
    (0x3B, "F1"),
    (0x3C, "F2"),
    (0x3D, "F3"),
    (0x3E, "F4"),
    (0x3F, "F5"),
    (0x40, "F6"),
    (0x41, "F7"),
    (0x42, "F8"),
    (0x43, "F9"),
    (0x44, "F10"),
    (0x45, "Num Lock"),
    (0x46, "Scroll Lock"),
    (0x47, "Num 7"),
    (0x48, "Num 8"),
    (0x49, "Num 9"),
    (0x4A, "-"),
    (0x4B, "Num 4"),
    (0x4C, "Num 5"),
    (0x4D, "Num 6"),
    (0x4E, "+"),
    (0x4F, "Num 1"),
    (0x50, "Num 2"),
    (0x51, "Num 3"),
    (0x52, "Num 0"),
    (0x53, "Num Del"),
    (0x56, "\\"),
    (0x57, "F11"),
    (0x58, "F12"),
    (0x7E, "F15"),
    (0x90, "Prev Track"),
    (0x99, "Next Track"),
    (0x9C, "Num Enter"),
    (0x9D, "Right Ctrl"),
    (0xA0, "Mute"),
    (0xA1, "Calculator"),
    (0xA2, "Play/Pause"),
    (0xA4, "Media Stop"),
    (0xAE, "Volume -"),
    (0xB0, "Volume +"),
    (0xB2, "Web/Home"),
    (0xB5, "Num /"),
    (0xB7, "Prnt Scrn"),
    (0xB8, "Right Alt"),
    (0xC5, "Pause"),
    (0xC7, "Home"),
    (0xC8, "Up"),
    (0xC9, "Page Up"),
    (0xCB, "Left"),
    (0xCD, "Right"),
    (0xCF, "End"),
    (0xD0, "Down"),
    (0xD1, "Page Down"),
    (0xD2, "Insert"),
    (0xD3, "Delete"),
    (0xDB, "Left Windows"),
    (0xDC, "Right Windows"),
    (0xDD, "Application"),
    (0xDE, "Power"),
    (0xDF, "Sleep"),
    (0xE3, "Wake"),
    (0xE5, "Search"),
    (0xE6, "Favorites"),
    (0xE7, "Refresh"),
    (0xE8, "Web Stop"),
    (0xE9, "Forward"),
    (0xEA, "Back"),
    (0xEB, "My Computer"),
    (0xEC, "Mail"),
    (0xED, "Media"),
];

/// DirectInput 8 behind `cfg(windows)` — `DirectInput8Create`, `CreateDevice(GUID_SysKeyboard
/// / GUID_SysMouse)`, `SetDataFormat(c_dfDIKeyboard / c_dfDIMouse2)` and `GetObjectInfo`
/// (vtable +0x38), as `CInputManager_WIN32::AddDevice` / `GetNameFromKey_Internal` do.
#[cfg(windows)]
mod di {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use windows_sys::core::{GUID, HRESULT};
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{
        DirectInput8Create, GUID_Key, GUID_SysKeyboard, GUID_SysMouse, GUID_XAxis, GUID_YAxis,
        GUID_ZAxis, DIDATAFORMAT, DIDEVICEOBJECTINSTANCEA, DIDFT_ANYINSTANCE, DIDFT_AXIS,
        DIDFT_BUTTON, DIDF_RELAXIS, DIOBJECTDATAFORMAT, DIPH_BYOFFSET, DIRECTINPUT_VERSION,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

    /// `IID_IDirectInput8A` {BF798030-483A-4DA2-AA99-5D64ED369700}.
    const IID_IDIRECTINPUT8A: GUID = GUID::from_u128(0xbf798030_483a_4da2_aa99_5d64ed369700);
    /// `DIDFT_OPTIONAL`.
    const DIDFT_OPTIONAL: u32 = 0x8000_0000;

    /// The slots of `IDirectInput8A` this module calls (COM vtable order).
    #[repr(C)]
    struct DirectInput8Vtbl {
        query_interface: usize,
        add_ref: usize,
        release: usize,
        create_device: unsafe extern "system" fn(
            *mut c_void,
            *const GUID,
            *mut *mut c_void,
            *mut c_void,
        ) -> HRESULT,
    }

    /// The slots of `IDirectInputDevice8A` this module calls: `SetDataFormat` (11) and
    /// `GetObjectInfo` (14, +0x38 on the 32-bit vtable — §6.33.4).
    #[repr(C)]
    struct Device8Vtbl {
        slots_0_10: [usize; 11],
        set_data_format: unsafe extern "system" fn(*mut c_void, *const DIDATAFORMAT) -> HRESULT,
        slots_12_13: [usize; 2],
        get_object_info: unsafe extern "system" fn(
            *mut c_void,
            *mut DIDEVICEOBJECTINSTANCEA,
            u32,
            u32,
        ) -> HRESULT,
    }

    struct Devices {
        keyboard: *mut c_void,
        mouse: *mut c_void,
    }

    thread_local! {
        /// The two device interfaces, made once like `AddDevice`'s (the process keeps
        /// them; COM objects are not `Send`, so one set per thread).
        static DEVICES: RefCell<Option<Devices>> = const { RefCell::new(None) };
    }

    /// [DERIVED — `c_dfDIKeyboard` / `c_dfDIMouse2` are rebuilt from their DirectInput definitions:
    /// windows-sys does not carry `dinput8.lib`'s data objects. The offsets are §6.33.4's. Item KB1.]
    ///
    /// `c_dfDIKeyboard`: 256 objects, object `i` = `GUID_Key` at offset `i`
    /// (`DIDFT_BUTTON | DIDFT_OPTIONAL | DIDFT_MAKEINSTANCE(i)`), 256 bytes.
    fn keyboard_format(objs: &mut Vec<DIOBJECTDATAFORMAT>) -> DIDATAFORMAT {
        objs.clear();
        for i in 0..256u32 {
            objs.push(DIOBJECTDATAFORMAT {
                pguid: &GUID_Key,
                dwOfs: i,
                dwType: DIDFT_BUTTON | DIDFT_OPTIONAL | (i << 8),
                dwFlags: 0,
            });
        }
        data_format(objs, 256)
    }

    /// `c_dfDIMouse2`: X 0, Y 4, Z 8 (axes), buttons 0–7 at 0x0C–0x13; 20 bytes.
    fn mouse_format(objs: &mut Vec<DIOBJECTDATAFORMAT>) -> DIDATAFORMAT {
        objs.clear();
        let axis = |g: &'static GUID, ofs: u32, optional: bool| DIOBJECTDATAFORMAT {
            pguid: g,
            dwOfs: ofs,
            dwType: DIDFT_AXIS | DIDFT_ANYINSTANCE | if optional { DIDFT_OPTIONAL } else { 0 },
            dwFlags: 0,
        };
        objs.push(axis(&GUID_XAxis, 0, false));
        objs.push(axis(&GUID_YAxis, 4, false));
        objs.push(axis(&GUID_ZAxis, 8, true));
        for b in 0..8u32 {
            objs.push(DIOBJECTDATAFORMAT {
                pguid: std::ptr::null(),
                dwOfs: 12 + b,
                dwType: DIDFT_BUTTON | DIDFT_ANYINSTANCE | if b > 0 { DIDFT_OPTIONAL } else { 0 },
                dwFlags: 0,
            });
        }
        data_format(objs, 20)
    }

    fn data_format(objs: &mut [DIOBJECTDATAFORMAT], size: u32) -> DIDATAFORMAT {
        DIDATAFORMAT {
            dwSize: std::mem::size_of::<DIDATAFORMAT>() as u32,
            dwObjSize: std::mem::size_of::<DIOBJECTDATAFORMAT>() as u32,
            dwFlags: DIDF_RELAXIS,
            dwDataSize: size,
            dwNumObjs: objs.len() as u32,
            rgodf: objs.as_mut_ptr(),
        }
    }

    fn open() -> Option<Devices> {
        let mut di: *mut c_void = std::ptr::null_mut();
        // SAFETY: `DirectInput8Create` is called with this module's handle, the version
        // constant, a valid IID and a valid out pointer; a failure leaves `di` null, which
        // is checked before any use.
        let hr = unsafe {
            DirectInput8Create(
                GetModuleHandleW(std::ptr::null()),
                DIRECTINPUT_VERSION,
                &IID_IDIRECTINPUT8A,
                &mut di,
                std::ptr::null_mut(),
            )
        };
        if hr < 0 || di.is_null() {
            return None;
        }
        // SAFETY: `di` is a live `IDirectInput8A`; its first word is the vtable, whose
        // leading slots have the layout of `DirectInput8Vtbl` (COM ABI).
        let vtbl = unsafe { &**(di as *const *const DirectInput8Vtbl) };
        let create = |guid: &GUID| -> *mut c_void {
            let mut dev: *mut c_void = std::ptr::null_mut();
            // SAFETY: `di` is live, `guid` and `dev` are valid for the call.
            let hr = unsafe { (vtbl.create_device)(di, guid, &mut dev, std::ptr::null_mut()) };
            if hr < 0 {
                std::ptr::null_mut()
            } else {
                dev
            }
        };
        let keyboard = create(&GUID_SysKeyboard);
        let mouse = create(&GUID_SysMouse);
        let mut objs = Vec::new();
        for (dev, kb) in [(keyboard, true), (mouse, false)] {
            if dev.is_null() {
                continue;
            }
            let fmt = if kb {
                keyboard_format(&mut objs)
            } else {
                mouse_format(&mut objs)
            };
            // SAFETY: `dev` is a live `IDirectInputDevice8A`; `fmt` and the object array
            // it points into (`objs`) outlive the call, which copies the format.
            unsafe {
                let v = &**(dev as *const *const Device8Vtbl);
                (v.set_data_format)(dev, &fmt);
            }
        }
        Some(Devices { keyboard, mouse })
    }

    pub fn object_name(device_type: u8, offset: u16) -> Option<String> {
        DEVICES.with(|d| {
            let mut d = d.borrow_mut();
            if d.is_none() {
                *d = open();
            }
            let devs = d.as_ref()?;
            let dev = match device_type {
                super::DEVICE_KEYBOARD => devs.keyboard,
                super::DEVICE_MOUSE => devs.mouse,
                _ => return None,
            };
            if dev.is_null() {
                return None;
            }
            // SAFETY: zeroed POD with `dwSize` set, as retail's 0x13C-byte struct.
            let mut inst: DIDEVICEOBJECTINSTANCEA = unsafe { std::mem::zeroed() };
            inst.dwSize = std::mem::size_of::<DIDEVICEOBJECTINSTANCEA>() as u32;
            // SAFETY: `dev` is a live device with its data format set; `inst` is valid.
            let hr = unsafe {
                let v = &**(dev as *const *const Device8Vtbl);
                (v.get_object_info)(dev, &mut inst, u32::from(offset), DIPH_BYOFFSET)
            };
            if hr < 0 {
                return None;
            }
            // `tszName`, an ANSI string taken as-is (each byte read as Latin-1).
            let bytes: Vec<u8> = inst
                .tszName
                .iter()
                .map(|&c| c as u8)
                .take_while(|&b| b != 0)
                .collect();
            Some(bytes.iter().map(|&b| char::from(b)).collect())
        })
    }
}
