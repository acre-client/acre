//! The book panel's wire (`ui/book.md` §1, A·R402; item BK1): the four `0xF7B0` answers the
//! client routes — `0x00B4 BookDataResponse`, `0x00B6 BookAddPageResponse`,
//! `0x00B7 BookDeletePageResponse`, `0x00B8 BookPageDataResponse` — and the `PageData`
//! record they carry. **`0x00B5 BookModifyPageResponse` is not routed** (it is not one of the
//! opcodes `UIQueueManager::ProcessNetBlobData` reaches), so no decoder answers it. The five
//! sends `0x00AA`–`0x00AE` are [`crate::outbound::ActionPayload`] variants.

use crate::inbound::GAME_EVENT_MAGIC;
use crate::wire::{CodecError, PString, Reader};

pub const BOOK_DATA_RESPONSE: u32 = 0x00B4;
pub const BOOK_MODIFY_PAGE_RESPONSE: u32 = 0x00B5;
pub const BOOK_ADD_PAGE_RESPONSE: u32 = 0x00B6;
pub const BOOK_DELETE_PAGE_RESPONSE: u32 = 0x00B7;
pub const BOOK_PAGE_DATA_RESPONSE: u32 = 0x00B8;

/// `PageData` (`PageData::UnPack`, §1): `{u32 authorID, String authorName, String
/// authorAccount, u32 word, …}` — `word >> 16 == 0xFFFF` is a versioned record (version 2 reads
/// `{u32 textIncluded, u32 ignoreAuthor}`; any other version reads neither and keeps
/// `textIncluded` 1, `ignoreAuthor` 0); otherwise `word` IS `textIncluded` and `ignoreAuthor`
/// is 0; then `String pageText` iff `textIncluded ≠ 0` (else the text is "").
#[derive(Debug, Clone, PartialEq)]
pub struct PageData {
    pub author_id: u32,
    pub author_name: PString,
    pub author_account: PString,
    pub text_included: bool,
    pub ignore_author: bool,
    pub text: PString,
}

impl PageData {
    pub fn read(r: &mut Reader) -> Result<PageData, CodecError> {
        let author_id = r.u32()?;
        let author_name = r.pstring()?;
        let author_account = r.pstring()?;
        let word = r.u32()?;
        let (text_included, ignore_author) = if word >> 16 == 0xFFFF {
            if word & 0xFFFF == 2 {
                (r.u32()?, r.u32()?)
            } else {
                (1, 0)
            }
        } else {
            (word, 0)
        };
        let text = if text_included != 0 {
            r.pstring()?
        } else {
            PString(Vec::new())
        };
        Ok(PageData {
            author_id,
            author_name,
            author_account,
            text_included: text_included != 0,
            ignore_author: ignore_author != 0,
            text,
        })
    }
}

/// `PageDataList` (`PageDataList::UnPack`, §1): `{i32 maxNumPages, i32 maxNumCharsPerPage,
/// i32 count, count × PageData}`.
#[derive(Debug, Clone, PartialEq)]
pub struct PageDataList {
    pub max_num_pages: i32,
    pub max_num_chars_per_page: i32,
    pub pages: Vec<PageData>,
}

impl PageDataList {
    pub fn read(r: &mut Reader) -> Result<PageDataList, CodecError> {
        let max_num_pages = r.i32()?;
        let max_num_chars_per_page = r.i32()?;
        let count = r.i32()?;
        let mut pages = Vec::new();
        for _ in 0..count.max(0) {
            pages.push(PageData::read(r)?);
        }
        Ok(PageDataList {
            max_num_pages,
            max_num_chars_per_page,
            pages,
        })
    }
}

/// One routed book answer (§1's second table).
#[derive(Debug, Clone, PartialEq)]
pub enum BookEvent {
    /// `0x00B4 {u32 book, i32 maxNumPages, PageDataList, String inscription, u32 scribeID,
    /// String scribeName}` — opens the panel (§3).
    Data {
        book: u32,
        max_num_pages: i32,
        list: PageDataList,
        inscription: PString,
        scribe_id: u32,
        scribe_name: PString,
    },
    /// `0x00B6 {u32 book, i32 page, u32 success}` (§4.4).
    AddPageResponse { book: u32, page: i32, success: bool },
    /// `0x00B7 {u32 book, i32 page, u32 success}` — routed to an empty body (§4.4).
    DeletePageResponse { book: u32, page: i32, success: bool },
    /// `0x00B8 {u32 book, i32 page, PageData}` (§4.2 / §4.4).
    PageDataResponse {
        book: u32,
        page: i32,
        data: PageData,
    },
}

impl BookEvent {
    /// `None` when the blob is not a wrapped `0x00B4` / `0x00B6` / `0x00B7` / `0x00B8` (a
    /// `0x00B5` included — it is not routed); otherwise the exact-consumption read.
    pub fn decode(blob: &[u8]) -> Option<Result<BookEvent, CodecError>> {
        if blob.len() < 16 {
            return None;
        }
        let lead = u32::from_le_bytes(blob[0..4].try_into().expect("len >= 16"));
        let op = u32::from_le_bytes(blob[12..16].try_into().expect("len >= 16"));
        if lead != GAME_EVENT_MAGIC
            || !matches!(
                op,
                BOOK_DATA_RESPONSE
                    | BOOK_ADD_PAGE_RESPONSE
                    | BOOK_DELETE_PAGE_RESPONSE
                    | BOOK_PAGE_DATA_RESPONSE
            )
        {
            return None;
        }
        let read = |mut r: Reader| -> Result<BookEvent, CodecError> {
            let _magic = r.u32()?;
            let _iid = r.u32()?;
            let _seq = r.u32()?;
            let _op = r.u32()?;
            let m = match op {
                BOOK_DATA_RESPONSE => BookEvent::Data {
                    book: r.u32()?,
                    max_num_pages: r.i32()?,
                    list: PageDataList::read(&mut r)?,
                    inscription: r.pstring()?,
                    scribe_id: r.u32()?,
                    scribe_name: r.pstring()?,
                },
                BOOK_ADD_PAGE_RESPONSE => BookEvent::AddPageResponse {
                    book: r.u32()?,
                    page: r.i32()?,
                    success: r.u32()? != 0,
                },
                BOOK_DELETE_PAGE_RESPONSE => BookEvent::DeletePageResponse {
                    book: r.u32()?,
                    page: r.i32()?,
                    success: r.u32()? != 0,
                },
                _ => BookEvent::PageDataResponse {
                    book: r.u32()?,
                    page: r.i32()?,
                    data: PageData::read(&mut r)?,
                },
            };
            r.finish()?;
            Ok(m)
        };
        Some(read(Reader::new(blob)))
    }
}
