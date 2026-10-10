//! The World panel's House page — `gmHouseUI`, `ui/house.md` (A·R361), item HT1.
//!
//! A read-only report (§1): a ListBox `0x100001E6` of text rows, rewritten ONLY when one of the
//! four house notices arrives — never by a gesture, never when the page is shown. `0x0225`
//! copies the `HouseData` and redraws; ANY `0x0226` / `0x0259` drops it and redraws the no-house
//! page; `0x0227` / `0x0228` patch the held data and redraw, only while one is held (§3.2). A
//! redraw is `Flush` then the row writers in order (§3.3). The login `0x021E` that asks for the
//! answer is the session's (`Session`'s `InitializePlayer` tail); the page exists from the `0xF657`
//! frame, so the answer reaches it on arrival (`ui/frontend.md` §3.6.5.3, item LF4).

use ac_proto::interactevents::{HouseData, HousePayment};
use ac_ui::binding::TextSpan;
use ac_ui::draw::{DrawCtx, TextProps};

use super::app::App;
use super::slumlord::{compose_text, PaymentLine};

/// §2: the page's ListBox `m_pTextBox` (`GetChildRecursive(0x100001E6)`), inside page
/// `0x100001F7` of `classic_world`.
pub const LIST: u32 = 0x1000_01E6;
/// `HousePanelTextColor` (`types/enums.md` §10.7) — the row template's `0x1B` index (§3.2):
/// white, green, yellow.
pub const NORMAL: u32 = 0;
pub const RENT_PAID: u32 = 1;
pub const RENT_NOT_PAID: u32 = 2;
/// The `HouseType` whose page has no location row and a 90-day period (§3.3).
pub const HOUSE_TYPE_APARTMENT: i32 = 4;
/// PropertyInt 199 `HOUSE_PURCHASE_TIMESTAMP` (§3.3 row 8).
pub const PURCHASE_TIMESTAMP: u32 = 199;
/// `HouseSystem::GetRentPeriod` (`types/enums.md` §10.3.5): 30 days, 90 for type 4 — also the
/// purchase wait (`HasPurchaseWaitPeriodExpired`, 2,592,000 s).
pub const PERIOD: i64 = 2_592_000;
pub const PERIOD_APARTMENT: i64 = 7_776_000;

/// `gmHouseUI`'s one member that matters: `m_pHouseData` `+0x5FC` — the page's OWN copy of the
/// last `HouseData`, `None` before a `0x0225` and after any `0x0226` / `0x0259` (§3.1–§3.2).
#[derive(Debug, Clone, Default)]
pub struct HousePage {
    pub data: Option<HouseData>,
}

/// `GetRentPeriod(type)`.
pub fn rent_period(house_type: i32) -> i64 {
    if house_type == HOUSE_TYPE_APARTMENT {
        PERIOD_APARTMENT
    } else {
        PERIOD
    }
}

/// §3.3's **paid**: `m_maintenance_free ≠ 0` or `IsPaidInFull(m_rent)` (every line `paid ≥ num`).
pub fn is_paid(d: &HouseData) -> bool {
    d.maintenance_free != 0 || d.rent.iter().all(|l| l.paid >= l.num)
}

/// `HouseSystem::ConvertTime(t)`: `N/A` for 0, else `strftime("%c", localtime(t))` (`fmt`).
fn convert_time(t: i64, fmt: &dyn Fn(i64) -> String) -> String {
    if t == 0 {
        "N/A".to_string()
    } else {
        fmt(t)
    }
}

fn lines(p: &[HousePayment]) -> Vec<PaymentLine> {
    p.iter().map(PaymentLine::from_wire).collect()
}

/// `GetHouseLocation` + `DisplayLocation`'s text (§3.3): apartment → none; `m_pos` not valid →
/// none; else the outside cell → `gid_to_lcoord` → `Location: %.1f%s, %.1f%s`, north–south
/// first, each `|(l − 1024) × 0.1 + 0.5|` and the letter by `l ≥ 1024` (N / E), else S / W.
/// [DERIVED — `Position::IsValid` is not stated; read as the map's: a non-zero cell id]
pub fn location_text(d: &HouseData) -> Option<String> {
    if d.house_type == HOUSE_TYPE_APARTMENT {
        return None;
    }
    let cell = d.position.objcell.raw();
    if cell == 0 {
        return None;
    }
    let o = d.position.origin;
    let (lx, ly) =
        ac_types::position::Position::unpack(cell, [o[0], o[1], o[2], 1.0, 0.0, 0.0, 0.0])
            .and_then(|p| p.outside_cell_id())
            .and_then(ac_types::position::gid_to_lcoord)?;
    let ns = crate::worldmap::axis(ly).abs();
    let ew = crate::worldmap::axis(lx).abs();
    Some(format!(
        "Location: {ns:.1}{}, {ew:.1}{}",
        if ly >= 1024 { "N" } else { "S" },
        if lx >= 1024 { "E" } else { "W" }
    ))
}

/// `DisplayHouseData`'s rows after the `Flush`, in order (§3.3), as `(text, colour index)`.
///
/// `purchase_ts`: the local `PlayerDesc`'s PropertyInt 199 (0 when absent), `None` when the
/// `PlayerDesc` cannot be fetched (then no row 8). `now` = `Timer::get_real_time` =
/// `time(NULL)`; `fmt` = `strftime("%c", localtime(t))`.
pub fn page_rows(
    data: Option<&HouseData>,
    purchase_ts: Option<i64>,
    now: i64,
    fmt: &dyn Fn(i64) -> String,
) -> Vec<(String, u32)> {
    let mut rows = Vec::new();
    match data {
        None => rows.push(("You do not currently own a house.".to_string(), NORMAL)),
        Some(d) => {
            // 1 `DisplayBuyPayment`, 2 `DisplayRentPayment` — the slumlord's `ComposeText` /
            // `ComposeText2` (`ui/slumlord.md` §4).
            rows.push((
                format!(
                    "The purchase price for this dwelling is:\n{}",
                    compose_text(&lines(&d.buy), false)
                ),
                NORMAL,
            ));
            rows.push((
                format!("Rent:\n{}", compose_text(&lines(&d.rent), true)),
                NORMAL,
            ));
            // 3 `DisplayBuyTime`.
            rows.push((
                format!(
                    "Bought: {}",
                    convert_time(i64::from(d.buy_time as i32), fmt)
                ),
                NORMAL,
            ));
            // 4–5 `DisplayRentTimes`: the FPU sums, `_ftol`-truncated (whole seconds here).
            let p = rent_period(d.house_type);
            let rent_time = i64::from(d.rent_time as i32);
            let paid = is_paid(d);
            rows.push((
                format!(
                    "This maintenance period ends: {}",
                    convert_time(p + rent_time, fmt)
                ),
                NORMAL,
            ));
            let due = if paid {
                p + p + rent_time
            } else {
                p + rent_time
            };
            rows.push((
                format!("Maintenance is next due: {}", convert_time(due, fmt)),
                NORMAL,
            ));
            // 6 `DisplayLocation`.
            if let Some(t) = location_text(d) {
                rows.push((t, NORMAL));
            }
            // 7 `DisplayWarningText`.
            if paid {
                rows.push((
                    "The maintenance has already been paid for this period. You may not prepay next period's maintenance.".to_string(),
                    RENT_PAID,
                ));
            } else {
                let days = p / 86_400;
                rows.push((
                    format!(
                        "Warning!  You have not paid your maintenance costs for the last {days} day maintenance period.  Please pay these costs by this deadline or you will lose your house, and all your items within it."
                    ),
                    RENT_NOT_PAID,
                ));
            }
        }
    }
    // 8 `DisplayPurchaseTimeText`: always written, unless the `PlayerDesc` cannot be fetched.
    if let Some(ts) = purchase_ts {
        let text = if now - ts > PERIOD {
            if data.is_some() {
                "You may buy another house immediately after you abandon this one.".to_string()
            } else {
                "You may buy another house immediately.".to_string()
            }
        } else {
            format!(
                "You may buy another landscape house at {}. This restriction does not apply to apartments.",
                fmt(ts + PERIOD)
            )
        };
        rows.push((text, NORMAL));
    }
    rows
}

impl App {
    /// `RecvNotice_UpdateHouseData` → `Update(const HouseData&)` (§3.2): copy, redraw.
    pub fn house_recv_update_house_data(&mut self, d: &HouseData) {
        self.house.data = Some(d.clone());
        self.house_display();
    }

    /// `RecvNotice_FailedHouseTransaction` → `Update(code)` (§3.2): ANY `0x0226` / `0x0259`,
    /// the code never read — drop the copy, redraw (the no-house page).
    pub fn house_recv_failed_house_transaction(&mut self) {
        self.house.data = None;
        self.house_display();
    }

    /// `RecvNotice_UpdateRentTime(t)` (§3.2): only while a `HouseData` is held — `rent_time`,
    /// every rent line's `paid` 0 (`ClearPayment`), redraw.
    pub fn house_recv_update_rent_time(&mut self, t: i32) {
        let Some(d) = self.house.data.as_mut() else {
            return;
        };
        d.rent_time = t as u32;
        for l in &mut d.rent {
            l.paid = 0;
        }
        self.house_display();
    }

    /// `RecvNotice_UpdateRentPayment(list)` (§3.2): only while held — the rent list replaced,
    /// redraw.
    pub fn house_recv_update_rent_payment(&mut self, list: &[HousePayment]) {
        let Some(d) = self.house.data.as_mut() else {
            return;
        };
        d.rent = list.to_vec();
        self.house_display();
    }

    /// `DisplayHouseData` (§3.2 / §3.3): only if `m_pTextBox` exists — `Flush`, then one
    /// template row per text (`AddHousePanelText`: `AddItemFromTemplateList(0)`, `fit_to_text`
    /// true, `SetTextWithFont(text, 0, colour)`). A row fitted to its text is as tall as its
    /// wrapped lines plus its margins (§2: 280 wide, 8 px bottom margin), and the rows stack
    /// down the list.
    pub fn house_display(&mut self) {
        let Some(list) = self.ui.index_of(LIST) else {
            return;
        };
        let Some(wp) = self.ui.wprops else { return };
        let ts = self
            .session
            .player_properties()
            .map(|p| i64::from(p.ints.get(&PURCHASE_TIMESTAMP).copied().unwrap_or(0)));
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let rows = page_rows(self.house.data.as_ref(), ts, now, &|t| {
            crate::panels::launched::format_local_datetime(t)
        });
        // `ListBox::Flush` + the appends.
        let items = match self
            .ui
            .gameplay
            .listbox_set_items(&self.ui.set, &wp, list, rows.len())
        {
            Ok(items) => items,
            Err(e) => {
                self.log(&format!("house page: rows not made: {e:?}"));
                return;
            }
        };
        for (&row, (text, colour)) in items.iter().zip(&rows) {
            self.ui
                .gameplay
                .set_text_spans(row, Some(vec![TextSpan::new(text.clone(), *colour)]));
            // The fitted row's size change re-lays the list (`widgets.md` §4.3.4 item 3, item
            // LIST1).
            self.house_fit_row(row, text, *colour);
        }
        self.log(&format!(
            "house page: {} rows ({})",
            rows.len(),
            if self.house.data.is_some() {
                "owner"
            } else {
                "no house"
            }
        ));
    }

    /// `UICore_Text_fit_to_text` on one row (§2): the row's height becomes its wrapped text's
    /// (lines × the font's line height) plus its top and bottom margins — `widgets.md` §4.5.1's
    /// extent, `MAX(content + margins, font height)` — its width stays the template's 280.
    /// [DERIVED — `widgets.md` states no `fit_to_text` law; §2 states the row's outcome]
    fn house_fit_row(&mut self, row: usize, text: &str, colour: u32) {
        let style = {
            let ctx = DrawCtx {
                origin: (0, 0),
                text_props: TextProps::from_master(&self.ui.mp),
                strings: Some(&self.ui.strings),
                cell_chrome: None,
                scopes: &self.ui.scope_hosts,
                alpha_of: None,
            };
            ac_ui::draw::resolve_text_style(&ctx, &self.ui.gameplay.elements[row])
        };
        let Some(did) = style.font else { return };
        let Some(atlas) = self.ui.font(did) else {
            return;
        };
        let r = self.ui.gameplay.elements[row].rect;
        let [ml, mr, mt, mb] = style.margins;
        let fb = ac_ui::text::fallback_for(&atlas, text, |d| self.ui.font(d));
        let pitch = (atlas.font.max_char_height as i32).max(1);
        let n = ac_ui::text::span_lines(
            ac_ui::text::GlyphFonts::new(&atlas, fb.as_deref()),
            &[(text.to_string(), colour)],
            (r.w - ml - mr).max(1),
            !style.one_line,
        )
        .len() as i32;
        let h = (pitch * n + mt + mb).max(pitch);
        let bounds = self.ui.input.bounds;
        self.ui.gameplay.resize_to(row, r.w, h, bounds);
    }
}
