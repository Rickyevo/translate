//! Standalone local Vocabulary & Bookmarks store backed by built-in Windows SQLite
//! (`C:\Windows\System32\winsqlite3.dll`, zero external crates, zero extra DLLs).
//!
//! Each entry carries TWO independent marks:
//! - `in_vocab` (生词本) with `mastery`: `new` | `learning` | `mastered`
//! - `starred` (收藏星标): independent boolean

use crate::dict::RichDictEntry;
use once_cell::sync::OnceCell;
use serde::{Deserialize, Serialize};
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::Path;
use std::ptr;
use std::time::{SystemTime, UNIX_EPOCH};
use windows::core::{PCSTR, PCWSTR};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
const SQLITE_OPEN_READWRITE: c_int = 0x0000_0002;
const SQLITE_OPEN_CREATE: c_int = 0x0000_0004;
const SQLITE_OPEN_FULLMUTEX: c_int = 0x0001_0000;

fn sqlite_transient() -> *const c_void {
    (-1isize) as *const c_void
}

type Sqlite3OpenV2 = unsafe extern "C" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int;
type Sqlite3CloseV2 = unsafe extern "C" fn(*mut c_void) -> c_int;
type Sqlite3Exec = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    Option<unsafe extern "C" fn(*mut c_void, c_int, *mut *mut c_char, *mut *mut c_char) -> c_int>,
    *mut c_void,
    *mut *mut c_char,
) -> c_int;
type Sqlite3Free = unsafe extern "C" fn(*mut c_void);
type Sqlite3PrepareV2 =
    unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut *mut c_void, *mut *const c_char) -> c_int;
type Sqlite3Step = unsafe extern "C" fn(*mut c_void) -> c_int;
type Sqlite3Finalize = unsafe extern "C" fn(*mut c_void) -> c_int;
type Sqlite3BindText =
    unsafe extern "C" fn(*mut c_void, c_int, *const c_char, c_int, *const c_void) -> c_int;
type Sqlite3BindInt64 = unsafe extern "C" fn(*mut c_void, c_int, i64) -> c_int;
type Sqlite3ColumnInt64 = unsafe extern "C" fn(*mut c_void, c_int) -> i64;
type Sqlite3ColumnText = unsafe extern "C" fn(*mut c_void, c_int) -> *const u8;
type Sqlite3ColumnBytes = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type Sqlite3LastInsertRowid = unsafe extern "C" fn(*mut c_void) -> i64;
type Sqlite3Errmsg = unsafe extern "C" fn(*mut c_void) -> *const c_char;

struct SqliteApi {
    open_v2: Sqlite3OpenV2,
    close_v2: Sqlite3CloseV2,
    exec: Sqlite3Exec,
    free: Sqlite3Free,
    prepare_v2: Sqlite3PrepareV2,
    step: Sqlite3Step,
    finalize: Sqlite3Finalize,
    bind_text: Sqlite3BindText,
    bind_int64: Sqlite3BindInt64,
    column_int64: Sqlite3ColumnInt64,
    column_text: Sqlite3ColumnText,
    column_bytes: Sqlite3ColumnBytes,
    last_insert_rowid: Sqlite3LastInsertRowid,
    errmsg: Sqlite3Errmsg,
}

static API: OnceCell<Result<SqliteApi, String>> = OnceCell::new();

fn api() -> Result<&'static SqliteApi, String> {
    API.get_or_init(|| unsafe {
        let dll: Vec<u16> = "winsqlite3.dll"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let hmod = LoadLibraryW(PCWSTR(dll.as_ptr()))
            .map_err(|e| format!("LoadLibraryW(winsqlite3.dll) failed: {e}"))?;
        macro_rules! sym {
            ($name:literal, $ty:ty) => {{
                let cname = CString::new($name).unwrap();
                let p = GetProcAddress(hmod, PCSTR(cname.as_ptr() as *const u8))
                    .ok_or_else(|| format!("missing symbol {}", $name))?;
                std::mem::transmute::<_, $ty>(p)
            }};
        }
        Ok(SqliteApi {
            open_v2: sym!("sqlite3_open_v2", Sqlite3OpenV2),
            close_v2: sym!("sqlite3_close_v2", Sqlite3CloseV2),
            exec: sym!("sqlite3_exec", Sqlite3Exec),
            free: sym!("sqlite3_free", Sqlite3Free),
            prepare_v2: sym!("sqlite3_prepare_v2", Sqlite3PrepareV2),
            step: sym!("sqlite3_step", Sqlite3Step),
            finalize: sym!("sqlite3_finalize", Sqlite3Finalize),
            bind_text: sym!("sqlite3_bind_text", Sqlite3BindText),
            bind_int64: sym!("sqlite3_bind_int64", Sqlite3BindInt64),
            column_int64: sym!("sqlite3_column_int64", Sqlite3ColumnInt64),
            column_text: sym!("sqlite3_column_text", Sqlite3ColumnText),
            column_bytes: sym!("sqlite3_column_bytes", Sqlite3ColumnBytes),
            last_insert_rowid: sym!("sqlite3_last_insert_rowid", Sqlite3LastInsertRowid),
            errmsg: sym!("sqlite3_errmsg", Sqlite3Errmsg),
        })
    })
    .as_ref()
    .map_err(Clone::clone)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VocabEntry {
    pub id: i64,
    pub kind: String, // word | phrase | sentence
    pub source: String,
    pub phonetic: String,
    pub translation: String,
    pub english_def: String,
    pub pos: String,
    pub exchange: String,
    pub tags: String,
    pub collins: i64,
    pub bnc: i64,
    pub examples: String,
    pub context: String,
    pub note: String,
    pub source_tag: String,
    pub in_vocab: bool,
    pub mastery: String, // new | learning | mastered
    pub starred: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VocabStats {
    pub total: i64,
    pub in_vocab: i64,
    pub starred: i64,
    pub words: i64,
    pub phrases: i64,
    pub sentences: i64,
    pub mastery_new: i64,
    pub mastery_learning: i64,
    pub mastery_mastered: i64,
    pub file_bytes: u64,
}

#[derive(Debug, Clone, Default)]
pub struct CachedDictRow {
    pub entry: RichDictEntry,
    pub examples: String,
}

#[derive(Debug, Clone, Default)]
pub struct VocabFilter {
    pub scope: String,   // all | vocab | starred | word | phrase | sentence
    pub mastery: String, // all | new | learning | mastered
    pub query: String,
}

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn infer_kind(text: &str) -> &'static str {
    let t = text.trim();
    let has_cjk = t.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c));
    if has_cjk {
        let len = t.chars().count();
        if len <= 4 {
            "word"
        } else if len <= 10 && !t.contains(['。', '，', '！', '？', '.', '!', '?']) {
            "phrase"
        } else {
            "sentence"
        }
    } else {
        let words = t.split_whitespace().count();
        if words <= 1 && !t.contains(['.', '!', '?', ',', ';']) {
            "word"
        } else if words <= 5 && !t.contains(['.', '!', '?']) {
            "phrase"
        } else {
            "sentence"
        }
    }
}

pub fn next_mastery(m: &str) -> &'static str {
    match m {
        "new" => "learning",
        "learning" => "mastered",
        _ => "new",
    }
}

pub fn db_path(user_data: &Path) -> std::path::PathBuf {
    user_data.join("vocab.db")
}

pub struct VocabDb {
    raw: *mut c_void,
    path: std::path::PathBuf,
}

unsafe impl Send for VocabDb {}

impl Drop for VocabDb {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            if let Ok(a) = api() {
                unsafe {
                    let _ = (a.close_v2)(self.raw);
                }
            }
            self.raw = ptr::null_mut();
        }
    }
}

impl VocabDb {
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let a = api()?;
        let cpath = CString::new(path.to_string_lossy().as_bytes())
            .map_err(|_| "invalid db path".to_string())?;
        let mut raw = ptr::null_mut();
        let rc = unsafe {
            (a.open_v2)(
                cpath.as_ptr(),
                &mut raw,
                SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE | SQLITE_OPEN_FULLMUTEX,
                ptr::null(),
            )
        };
        if rc != SQLITE_OK || raw.is_null() {
            let msg = if !raw.is_null() {
                let s = unsafe { CStr::from_ptr((a.errmsg)(raw)).to_string_lossy().into_owned() };
                unsafe {
                    let _ = (a.close_v2)(raw);
                }
                s
            } else {
                format!("sqlite3_open_v2 rc={rc}")
            };
            return Err(msg);
        }
        let db = VocabDb {
            raw,
            path: path.to_path_buf(),
        };
        db.init_schema()?;
        Ok(db)
    }

    fn errmsg(&self) -> String {
        api()
            .map(|a| unsafe { CStr::from_ptr((a.errmsg)(self.raw)).to_string_lossy().into_owned() })
            .unwrap_or_default()
    }

    fn exec(&self, sql: &str) -> Result<(), String> {
        let a = api()?;
        let csql = CString::new(sql).map_err(|_| "invalid sql".to_string())?;
        let mut err: *mut c_char = ptr::null_mut();
        let rc = unsafe { (a.exec)(self.raw, csql.as_ptr(), None, ptr::null_mut(), &mut err) };
        if rc != SQLITE_OK {
            let msg = if !err.is_null() {
                let s = unsafe { CStr::from_ptr(err).to_string_lossy().into_owned() };
                unsafe { (a.free)(err as *mut c_void) };
                s
            } else {
                self.errmsg()
            };
            return Err(msg);
        }
        Ok(())
    }

    fn init_schema(&self) -> Result<(), String> {
        self.exec(
            "PRAGMA journal_mode=WAL;
             PRAGMA busy_timeout=3000;
             CREATE TABLE IF NOT EXISTS entries (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 kind TEXT NOT NULL DEFAULT 'word',
                 source TEXT NOT NULL,
                 phonetic TEXT NOT NULL DEFAULT '',
                 translation TEXT NOT NULL DEFAULT '',
                 context TEXT NOT NULL DEFAULT '',
                 note TEXT NOT NULL DEFAULT '',
                 source_tag TEXT NOT NULL DEFAULT '',
                 in_vocab INTEGER NOT NULL DEFAULT 1,
                 mastery TEXT NOT NULL DEFAULT 'new',
                 starred INTEGER NOT NULL DEFAULT 0,
                 created_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL
             );
             CREATE UNIQUE INDEX IF NOT EXISTS idx_entries_source_ci ON entries(LOWER(TRIM(source)));
             CREATE INDEX IF NOT EXISTS idx_entries_kind ON entries(kind);
             CREATE INDEX IF NOT EXISTS idx_entries_flags ON entries(in_vocab, starred, mastery);",
        )?;
        // Safe non-destructive schema migrations for rich dictionary metadata
        for col_sql in [
            "ALTER TABLE entries ADD COLUMN english_def TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE entries ADD COLUMN pos TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE entries ADD COLUMN exchange TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE entries ADD COLUMN tags TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE entries ADD COLUMN collins INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE entries ADD COLUMN bnc INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE entries ADD COLUMN examples TEXT NOT NULL DEFAULT ''",
        ] {
            let _ = self.exec(col_sql);
        }
        self.exec(
            "CREATE TABLE IF NOT EXISTS dict_cache (
                 word TEXT NOT NULL,
                 phonetic TEXT NOT NULL DEFAULT '',
                 translation TEXT NOT NULL DEFAULT '',
                 english_def TEXT NOT NULL DEFAULT '',
                 pos TEXT NOT NULL DEFAULT '',
                 exchange TEXT NOT NULL DEFAULT '',
                 tags TEXT NOT NULL DEFAULT '',
                 collins INTEGER NOT NULL DEFAULT 0,
                 bnc INTEGER NOT NULL DEFAULT 0,
                 examples TEXT NOT NULL DEFAULT '',
                 source_tag TEXT NOT NULL DEFAULT '',
                 is_zh INTEGER NOT NULL DEFAULT 0,
                 updated_at INTEGER NOT NULL,
                 PRIMARY KEY (word, source_tag)
             );
             CREATE INDEX IF NOT EXISTS idx_dict_cache_word_ci ON dict_cache(LOWER(TRIM(word)));",
        )?;
        Ok(())
    }

    fn bind_str(stmt: *mut c_void, idx: c_int, s: &str) -> Result<(), String> {
        let a = api()?;
        let rc = unsafe {
            (a.bind_text)(
                stmt,
                idx,
                s.as_ptr() as *const c_char,
                s.len() as c_int,
                sqlite_transient(),
            )
        };
        if rc == SQLITE_OK {
            Ok(())
        } else {
            Err(format!("bind_text failed rc={rc}"))
        }
    }

    fn col_str(stmt: *mut c_void, idx: c_int) -> String {
        let Ok(a) = api() else { return String::new() };
        unsafe {
            let p = (a.column_text)(stmt, idx);
            if p.is_null() {
                return String::new();
            }
            let n = (a.column_bytes)(stmt, idx).max(0) as usize;
            let bytes = std::slice::from_raw_parts(p, n);
            String::from_utf8_lossy(bytes).into_owned()
        }
    }

    const SELECT_COLS: &'static str = "id,kind,source,phonetic,translation,context,note,source_tag,in_vocab,mastery,starred,created_at,updated_at,english_def,pos,exchange,tags,collins,bnc,examples";

    fn row_to_entry(stmt: *mut c_void) -> VocabEntry {
        let a = api().unwrap();
        unsafe {
            VocabEntry {
                id: (a.column_int64)(stmt, 0),
                kind: Self::col_str(stmt, 1),
                source: Self::col_str(stmt, 2),
                phonetic: Self::col_str(stmt, 3),
                translation: Self::col_str(stmt, 4),
                context: Self::col_str(stmt, 5),
                note: Self::col_str(stmt, 6),
                source_tag: Self::col_str(stmt, 7),
                in_vocab: (a.column_int64)(stmt, 8) != 0,
                mastery: Self::col_str(stmt, 9),
                starred: (a.column_int64)(stmt, 10) != 0,
                created_at: (a.column_int64)(stmt, 11),
                updated_at: (a.column_int64)(stmt, 12),
                english_def: Self::col_str(stmt, 13),
                pos: Self::col_str(stmt, 14),
                exchange: Self::col_str(stmt, 15),
                tags: Self::col_str(stmt, 16),
                collins: (a.column_int64)(stmt, 17),
                bnc: (a.column_int64)(stmt, 18),
                examples: Self::col_str(stmt, 19),
            }
        }
    }

    fn prepare(&self, sql: &str) -> Result<Stmt, String> {
        let a = api()?;
        let csql = CString::new(sql).map_err(|_| "invalid sql".to_string())?;
        let mut raw = ptr::null_mut();
        let rc = unsafe { (a.prepare_v2)(self.raw, csql.as_ptr(), -1, &mut raw, ptr::null_mut()) };
        if rc != SQLITE_OK || raw.is_null() {
            return Err(self.errmsg());
        }
        Ok(Stmt(raw))
    }

    pub fn find_by_source(&self, source: &str) -> Result<Option<VocabEntry>, String> {
        let a = api()?;
        let sql = format!(
            "SELECT {} FROM entries WHERE LOWER(TRIM(source)) = LOWER(TRIM(?1)) LIMIT 1",
            Self::SELECT_COLS
        );
        let stmt = self.prepare(&sql)?;
        Self::bind_str(stmt.0, 1, source)?;
        let rc = unsafe { (a.step)(stmt.0) };
        if rc == SQLITE_ROW {
            Ok(Some(Self::row_to_entry(stmt.0)))
        } else if rc == SQLITE_DONE {
            Ok(None)
        } else {
            Err(self.errmsg())
        }
    }

    pub fn get(&self, id: i64) -> Result<Option<VocabEntry>, String> {
        let a = api()?;
        let sql = format!("SELECT {} FROM entries WHERE id = ?1 LIMIT 1", Self::SELECT_COLS);
        let stmt = self.prepare(&sql)?;
        unsafe {
            (a.bind_int64)(stmt.0, 1, id);
        }
        let rc = unsafe { (a.step)(stmt.0) };
        if rc == SQLITE_ROW {
            Ok(Some(Self::row_to_entry(stmt.0)))
        } else if rc == SQLITE_DONE {
            Ok(None)
        } else {
            Err(self.errmsg())
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert(
        &self,
        kind: &str,
        source: &str,
        phonetic: &str,
        translation: &str,
        context: &str,
        note: &str,
        source_tag: &str,
        add_vocab: Option<bool>,
        add_star: Option<bool>,
    ) -> Result<VocabEntry, String> {
        let src = source.trim();
        if src.is_empty() {
            return Err("source is empty".into());
        }
        let kind = match kind {
            "word" | "phrase" | "sentence" => kind,
            _ => infer_kind(src),
        };
        let ts = now_secs();
        let a = api()?;

        if let Some(existing) = self.find_by_source(src)? {
            let new_ph = if !phonetic.trim().is_empty() {
                phonetic.trim()
            } else {
                existing.phonetic.as_str()
            };
            let new_tr = if !translation.trim().is_empty() {
                translation.trim()
            } else {
                existing.translation.as_str()
            };
            let new_ctx = if !context.trim().is_empty() {
                context.trim()
            } else {
                existing.context.as_str()
            };
            let new_note = if !note.trim().is_empty() {
                note.trim()
            } else {
                existing.note.as_str()
            };
            let new_tag = if !source_tag.trim().is_empty() {
                source_tag.trim()
            } else {
                existing.source_tag.as_str()
            };
            let in_vocab = add_vocab.unwrap_or(existing.in_vocab);
            let starred = add_star.unwrap_or(existing.starred);
            let stmt = self.prepare(
                "UPDATE entries SET kind=?1, phonetic=?2, translation=?3, context=?4, note=?5, source_tag=?6,
                 in_vocab=?7, starred=?8, updated_at=?9 WHERE id=?10",
            )?;
            Self::bind_str(stmt.0, 1, kind)?;
            Self::bind_str(stmt.0, 2, new_ph)?;
            Self::bind_str(stmt.0, 3, new_tr)?;
            Self::bind_str(stmt.0, 4, new_ctx)?;
            Self::bind_str(stmt.0, 5, new_note)?;
            Self::bind_str(stmt.0, 6, new_tag)?;
            unsafe {
                (a.bind_int64)(stmt.0, 7, if in_vocab { 1 } else { 0 });
                (a.bind_int64)(stmt.0, 8, if starred { 1 } else { 0 });
                (a.bind_int64)(stmt.0, 9, ts);
                (a.bind_int64)(stmt.0, 10, existing.id);
                if (a.step)(stmt.0) != SQLITE_DONE {
                    return Err(self.errmsg());
                }
            }
            return self.get(existing.id)?.ok_or_else(|| "missing updated row".into());
        }

        let in_vocab = add_vocab.unwrap_or(true);
        let starred = add_star.unwrap_or(false);
        let stmt = self.prepare(
            "INSERT INTO entries (kind,source,phonetic,translation,context,note,source_tag,in_vocab,mastery,starred,created_at,updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'new',?9,?10,?11)",
        )?;
        Self::bind_str(stmt.0, 1, kind)?;
        Self::bind_str(stmt.0, 2, src)?;
        Self::bind_str(stmt.0, 3, phonetic.trim())?;
        Self::bind_str(stmt.0, 4, translation.trim())?;
        Self::bind_str(stmt.0, 5, context.trim())?;
        Self::bind_str(stmt.0, 6, note.trim())?;
        Self::bind_str(stmt.0, 7, source_tag.trim())?;
        unsafe {
            (a.bind_int64)(stmt.0, 8, if in_vocab { 1 } else { 0 });
            (a.bind_int64)(stmt.0, 9, if starred { 1 } else { 0 });
            (a.bind_int64)(stmt.0, 10, ts);
            (a.bind_int64)(stmt.0, 11, ts);
            if (a.step)(stmt.0) != SQLITE_DONE {
                return Err(self.errmsg());
            }
            let id = (a.last_insert_rowid)(self.raw);
            self.get(id)?.ok_or_else(|| "missing inserted row".into())
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_rich(
        &self,
        entry: &VocabEntry,
        add_vocab: Option<bool>,
        add_star: Option<bool>,
    ) -> Result<VocabEntry, String> {
        let saved = self.upsert(
            &entry.kind,
            &entry.source,
            &entry.phonetic,
            &entry.translation,
            &entry.context,
            &entry.note,
            &entry.source_tag,
            add_vocab,
            add_star,
        )?;
        let a = api()?;
        let en_def = if !entry.english_def.trim().is_empty() { entry.english_def.trim() } else { saved.english_def.as_str() };
        let pos = if !entry.pos.trim().is_empty() { entry.pos.trim() } else { saved.pos.as_str() };
        let exch = if !entry.exchange.trim().is_empty() { entry.exchange.trim() } else { saved.exchange.as_str() };
        let tags = if !entry.tags.trim().is_empty() { entry.tags.trim() } else { saved.tags.as_str() };
        let collins = if entry.collins > 0 { entry.collins } else { saved.collins };
        let bnc = if entry.bnc > 0 { entry.bnc } else { saved.bnc };
        let ex = if !entry.examples.trim().is_empty() { entry.examples.trim() } else { saved.examples.as_str() };
        let stmt = self.prepare(
            "UPDATE entries SET english_def=?1, pos=?2, exchange=?3, tags=?4, collins=?5, bnc=?6, examples=?7 WHERE id=?8",
        )?;
        Self::bind_str(stmt.0, 1, en_def)?;
        Self::bind_str(stmt.0, 2, pos)?;
        Self::bind_str(stmt.0, 3, exch)?;
        Self::bind_str(stmt.0, 4, tags)?;
        unsafe {
            (a.bind_int64)(stmt.0, 5, collins);
            (a.bind_int64)(stmt.0, 6, bnc);
            Self::bind_str(stmt.0, 7, ex)?;
            (a.bind_int64)(stmt.0, 8, saved.id);
            if (a.step)(stmt.0) != SQLITE_DONE {
                return Err(self.errmsg());
            }
        }
        self.get(saved.id)?.ok_or_else(|| "missing enriched row".into())
    }

    pub fn update_entry(&self, entry: &VocabEntry) -> Result<VocabEntry, String> {
        let a = api()?;
        let mastery = match entry.mastery.as_str() {
            "new" | "learning" | "mastered" => entry.mastery.as_str(),
            _ => "new",
        };
        let kind = match entry.kind.as_str() {
            "word" | "phrase" | "sentence" => entry.kind.as_str(),
            _ => infer_kind(&entry.source),
        };
        let stmt = self.prepare(
            "UPDATE entries SET kind=?1, source=?2, phonetic=?3, translation=?4, context=?5, note=?6,
             source_tag=?7, in_vocab=?8, mastery=?9, starred=?10, updated_at=?11 WHERE id=?12",
        )?;
        Self::bind_str(stmt.0, 1, kind)?;
        Self::bind_str(stmt.0, 2, entry.source.trim())?;
        Self::bind_str(stmt.0, 3, entry.phonetic.trim())?;
        Self::bind_str(stmt.0, 4, entry.translation.trim())?;
        Self::bind_str(stmt.0, 5, entry.context.trim())?;
        Self::bind_str(stmt.0, 6, entry.note.trim())?;
        Self::bind_str(stmt.0, 7, entry.source_tag.trim())?;
        unsafe {
            (a.bind_int64)(stmt.0, 8, if entry.in_vocab { 1 } else { 0 });
            Self::bind_str(stmt.0, 9, mastery)?;
            (a.bind_int64)(stmt.0, 10, if entry.starred { 1 } else { 0 });
            (a.bind_int64)(stmt.0, 11, now_secs());
            (a.bind_int64)(stmt.0, 12, entry.id);
            if (a.step)(stmt.0) != SQLITE_DONE {
                return Err(self.errmsg());
            }
        }
        self.get(entry.id)?.ok_or_else(|| "missing updated row".into())
    }

    pub fn set_flags(
        &self,
        id: i64,
        in_vocab: Option<bool>,
        mastery: Option<&str>,
        starred: Option<bool>,
    ) -> Result<Option<VocabEntry>, String> {
        let Some(mut e) = self.get(id)? else {
            return Ok(None);
        };
        if let Some(v) = in_vocab {
            e.in_vocab = v;
        }
        if let Some(m) = mastery {
            e.mastery = m.to_string();
        }
        if let Some(s) = starred {
            e.starred = s;
        }
        self.update_entry(&e).map(Some)
    }

    pub fn delete(&self, id: i64) -> Result<(), String> {
        let a = api()?;
        let stmt = self.prepare("DELETE FROM entries WHERE id = ?1")?;
        unsafe {
            (a.bind_int64)(stmt.0, 1, id);
            if (a.step)(stmt.0) != SQLITE_DONE {
                return Err(self.errmsg());
            }
        }
        Ok(())
    }

    pub fn list(&self, f: &VocabFilter, limit: i64) -> Result<Vec<VocabEntry>, String> {
        let a = api()?;
        let mut clauses: Vec<String> = Vec::new();
        match f.scope.as_str() {
            "vocab" => clauses.push("in_vocab = 1".into()),
            "starred" => clauses.push("starred = 1".into()),
            "word" => clauses.push("kind = 'word'".into()),
            "phrase" => clauses.push("kind = 'phrase'".into()),
            "sentence" => clauses.push("kind = 'sentence'".into()),
            _ => {}
        }
        match f.mastery.as_str() {
            "new" => clauses.push("in_vocab = 1 AND mastery = 'new'".into()),
            "learning" => clauses.push("in_vocab = 1 AND mastery = 'learning'".into()),
            "mastered" => clauses.push("in_vocab = 1 AND mastery = 'mastered'".into()),
            _ => {}
        }
        let has_q = !f.query.trim().is_empty();
        if has_q {
            clauses.push(
                "(source LIKE ?1 OR translation LIKE ?1 OR note LIKE ?1 OR context LIKE ?1 OR source_tag LIKE ?1)"
                    .into(),
            );
        }
        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        let sql = format!(
            "SELECT {} FROM entries {where_sql} ORDER BY updated_at DESC, id DESC LIMIT {}",
            Self::SELECT_COLS,
            limit.clamp(1, 5000)
        );
        let stmt = self.prepare(&sql)?;
        if has_q {
            let pat = format!("%{}%", f.query.trim());
            Self::bind_str(stmt.0, 1, &pat)?;
        }
        let mut out = Vec::new();
        loop {
            let rc = unsafe { (a.step)(stmt.0) };
            if rc == SQLITE_ROW {
                out.push(Self::row_to_entry(stmt.0));
            } else if rc == SQLITE_DONE {
                break;
            } else {
                return Err(self.errmsg());
            }
        }
        Ok(out)
    }

    pub fn stats(&self) -> Result<VocabStats, String> {
        let a = api()?;
        let stmt = self.prepare(
            "SELECT
                COUNT(*),
                COALESCE(SUM(CASE WHEN in_vocab=1 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN starred=1 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN kind='word' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN kind='phrase' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN kind='sentence' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN in_vocab=1 AND mastery='new' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN in_vocab=1 AND mastery='learning' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN in_vocab=1 AND mastery='mastered' THEN 1 ELSE 0 END), 0)
             FROM entries",
        )?;
        let rc = unsafe { (a.step)(stmt.0) };
        if rc != SQLITE_ROW {
            return Err(self.errmsg());
        }
        let bytes = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        unsafe {
            Ok(VocabStats {
                total: (a.column_int64)(stmt.0, 0),
                in_vocab: (a.column_int64)(stmt.0, 1),
                starred: (a.column_int64)(stmt.0, 2),
                words: (a.column_int64)(stmt.0, 3),
                phrases: (a.column_int64)(stmt.0, 4),
                sentences: (a.column_int64)(stmt.0, 5),
                mastery_new: (a.column_int64)(stmt.0, 6),
                mastery_learning: (a.column_int64)(stmt.0, 7),
                mastery_mastered: (a.column_int64)(stmt.0, 8),
                file_bytes: bytes,
            })
        }
    }

    pub fn export_csv(&self, out_path: &Path) -> Result<usize, String> {
        let rows = self.list(&VocabFilter::default(), 5000)?;
        let mut s = String::from("\u{feff}kind,source,phonetic,translation,context,note,source_tag,in_vocab,mastery,starred\r\n");
        for r in &rows {
            let fields = [
                r.kind.as_str(),
                r.source.as_str(),
                r.phonetic.as_str(),
                r.translation.as_str(),
                r.context.as_str(),
                r.note.as_str(),
                r.source_tag.as_str(),
                if r.in_vocab { "1" } else { "0" },
                r.mastery.as_str(),
                if r.starred { "1" } else { "0" },
            ];
            let line: Vec<String> = fields.iter().map(|f| csv_cell(f)).collect();
            s.push_str(&line.join(","));
            s.push_str("\r\n");
        }
        std::fs::write(out_path, s).map_err(|e| e.to_string())?;
        Ok(rows.len())
    }

    pub fn upsert_dict_cache(&self, h: &RichDictEntry, examples: &str) -> Result<(), String> {
        let word = h.word.trim();
        if word.is_empty() || h.translation.trim().is_empty() {
            return Ok(());
        }
        let a = api()?;
        let sql = CString::new(
            "INSERT INTO dict_cache(word,phonetic,translation,english_def,pos,exchange,tags,collins,bnc,examples,source_tag,is_zh,updated_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)
             ON CONFLICT(word, source_tag) DO UPDATE SET
               phonetic=excluded.phonetic,
               translation=excluded.translation,
               english_def=excluded.english_def,
               pos=excluded.pos,
               exchange=excluded.exchange,
               tags=excluded.tags,
               collins=excluded.collins,
               bnc=excluded.bnc,
               examples=excluded.examples,
               is_zh=excluded.is_zh,
               updated_at=excluded.updated_at",
        )
        .unwrap();
        let mut stmt = ptr::null_mut();
        let rc = unsafe { (a.prepare_v2)(self.raw, sql.as_ptr(), -1, &mut stmt, ptr::null_mut()) };
        if rc != SQLITE_OK || stmt.is_null() {
            return Err(self.errmsg());
        }
        let _s = Stmt(stmt);
        Self::bind_str(stmt, 1, word)?;
        Self::bind_str(stmt, 2, &h.phonetic)?;
        Self::bind_str(stmt, 3, &h.translation)?;
        Self::bind_str(stmt, 4, &h.definition)?;
        Self::bind_str(stmt, 5, &h.pos)?;
        Self::bind_str(stmt, 6, &h.exchange)?;
        Self::bind_str(stmt, 7, &h.tags)?;
        unsafe {
            (a.bind_int64)(stmt, 8, h.collins as i64);
            (a.bind_int64)(stmt, 9, h.bnc as i64);
        }
        Self::bind_str(stmt, 10, examples)?;
        Self::bind_str(stmt, 11, &h.source_tag)?;
        unsafe {
            (a.bind_int64)(stmt, 12, if h.is_zh { 1 } else { 0 });
            (a.bind_int64)(stmt, 13, now_secs());
            let step = (a.step)(stmt);
            if step != SQLITE_DONE {
                return Err(self.errmsg());
            }
        }
        Ok(())
    }

    pub fn search_dict_cache(&self, query: &str, limit: usize) -> Vec<CachedDictRow> {
        let q = query.trim();
        if q.is_empty() || limit == 0 {
            return Vec::new();
        }
        let Ok(a) = api() else { return Vec::new() };
        let sql = CString::new(
            "SELECT word,phonetic,translation,english_def,pos,exchange,tags,collins,bnc,examples,source_tag,is_zh
             FROM dict_cache
             WHERE LOWER(word) = LOWER(?1) OR LOWER(word) LIKE LOWER(?2) OR LOWER(translation) LIKE LOWER(?2)
             ORDER BY CASE WHEN LOWER(word) = LOWER(?1) THEN 0 WHEN LOWER(word) LIKE LOWER(?3) THEN 1 ELSE 2 END, updated_at DESC
             LIMIT ?4",
        )
        .unwrap();
        let mut stmt = ptr::null_mut();
        let rc = unsafe { (a.prepare_v2)(self.raw, sql.as_ptr(), -1, &mut stmt, ptr::null_mut()) };
        if rc != SQLITE_OK || stmt.is_null() {
            return Vec::new();
        }
        let _s = Stmt(stmt);
        let like_any = format!("%{q}%");
        let like_prefix = format!("{q}%");
        if Self::bind_str(stmt, 1, q).is_err()
            || Self::bind_str(stmt, 2, &like_any).is_err()
            || Self::bind_str(stmt, 3, &like_prefix).is_err()
        {
            return Vec::new();
        }
        unsafe {
            (a.bind_int64)(stmt, 4, limit as i64);
        }
        let mut out = Vec::new();
        loop {
            let step = unsafe { (a.step)(stmt) };
            if step != SQLITE_ROW {
                break;
            }
            out.push(CachedDictRow {
                entry: RichDictEntry {
                    word: Self::col_str(stmt, 0),
                    phonetic: Self::col_str(stmt, 1),
                    translation: Self::col_str(stmt, 2),
                    definition: Self::col_str(stmt, 3),
                    pos: Self::col_str(stmt, 4),
                    exchange: Self::col_str(stmt, 5),
                    tags: Self::col_str(stmt, 6),
                    collins: unsafe { (a.column_int64)(stmt, 7) } as i32,
                    bnc: unsafe { (a.column_int64)(stmt, 8) } as i32,
                    frq: 0,
                    source_tag: Self::col_str(stmt, 10),
                    is_zh: unsafe { (a.column_int64)(stmt, 11) } != 0,
                    oxford: false,
                },
                examples: Self::col_str(stmt, 9),
            });
        }
        out
    }

    pub fn export_markdown(&self, out_path: &Path) -> Result<usize, String> {
        let rows = self.list(&VocabFilter::default(), 5000)?;
        let mut s = String::from("# Translate 词库导出\n\n");
        for r in &rows {
            let kind = match r.kind.as_str() {
                "word" => "单词",
                "phrase" => "短语",
                _ => "例句",
            };
            let star = if r.starred { " ★" } else { "" };
            let vocab = if r.in_vocab {
                let m = match r.mastery.as_str() {
                    "learning" => "模糊",
                    "mastered" => "已掌握",
                    _ => "未掌握",
                };
                format!(" [生词本 · {m}]")
            } else {
                String::new()
            };
            s.push_str(&format!("## {}{star}{vocab}\n\n", r.source));
            s.push_str(&format!("- **类型**：{kind}"));
            if !r.source_tag.is_empty() {
                s.push_str(&format!(" · **来源**：{}", r.source_tag));
            }
            s.push('\n');
            if !r.phonetic.is_empty() {
                s.push_str(&format!("- **音标**：{}\n", r.phonetic));
            }
            if !r.translation.is_empty() {
                s.push_str(&format!("- **译文**：{}\n", r.translation));
            }
            if !r.context.is_empty() {
                s.push_str(&format!("- **例句**：{}\n", r.context));
            }
            if !r.note.is_empty() {
                s.push_str(&format!("- **备注**：{}\n", r.note));
            }
            s.push('\n');
        }
        std::fs::write(out_path, s).map_err(|e| e.to_string())?;
        Ok(rows.len())
    }
}

fn csv_cell(s: &str) -> String {
    if s.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

struct Stmt(*mut c_void);

impl Drop for Stmt {
    fn drop(&mut self) {
        if !self.0.is_null() {
            if let Ok(a) = api() {
                unsafe {
                    let _ = (a.finalize)(self.0);
                }
            }
            self.0 = ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_vocab_crud_dual_flags_and_export() {
        let dir = std::env::temp_dir().join(format!("translate_vocab_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = VocabDb::open(&dir.join("vocab.db")).expect("open winsqlite3 db");

        let e1 = db
            .upsert(
                "word",
                "empirical",
                "[ɪmˈpɪrɪkl]",
                "实证的",
                "empirical evidence",
                "论文高频",
                "文献翻译",
                Some(true),
                Some(false),
            )
            .expect("insert");
        assert!(e1.in_vocab && !e1.starred && e1.mastery == "new");

        let e1b = db
            .upsert("word", "Empirical", "", "", "", "", "", None, Some(true))
            .expect("merge upsert");
        assert_eq!(e1.id, e1b.id);
        assert!(e1b.in_vocab && e1b.starred);
        assert_eq!(e1b.translation, "实证的");

        let e2 = db
            .upsert(
                "sentence",
                "Memory overhead stays negligible.",
                "",
                "内存开销保持可忽略。",
                "",
                "",
                "截图 OCR",
                Some(false),
                Some(true),
            )
            .expect("insert sentence");
        assert!(!e2.in_vocab && e2.starred);

        let st = db.stats().expect("stats");
        assert_eq!(st.total, 2);
        assert_eq!(st.in_vocab, 1);
        assert_eq!(st.starred, 2);
        assert_eq!(st.sentences, 1);

        let filtered = db
            .list(
                &VocabFilter {
                    scope: "starred".into(),
                    mastery: "all".into(),
                    query: "内存".into(),
                },
                50,
            )
            .expect("filter");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, e2.id);

        db.set_flags(e1.id, None, Some("mastered"), None).expect("flag");
        assert_eq!(db.get(e1.id).unwrap().unwrap().mastery, "mastered");

        let csv_p = dir.join("out.csv");
        let md_p = dir.join("out.md");
        assert_eq!(db.export_csv(&csv_p).unwrap(), 2);
        assert_eq!(db.export_markdown(&md_p).unwrap(), 2);
        assert!(std::fs::read_to_string(&csv_p).unwrap().contains("empirical"));
        assert!(std::fs::read_to_string(&md_p).unwrap().contains("★"));

        db.delete(e2.id).unwrap();
        assert_eq!(db.stats().unwrap().total, 1);

        // dict_cache stores unseen online nouns locally without polluting vocab/starred stats
        let cached = RichDictEntry {
            word: "Shenzhen Technology University".into(),
            translation: "深圳技术大学".into(),
            source_tag: "Google".into(),
            ..Default::default()
        };
        db.upsert_dict_cache(&cached, "SZTU example").expect("cache upsert");
        let hits_en = db.search_dict_cache("shenzhen technology", 5);
        assert_eq!(hits_en.len(), 1);
        assert_eq!(hits_en[0].entry.translation, "深圳技术大学");
        assert_eq!(hits_en[0].examples, "SZTU example");
        let hits_zh = db.search_dict_cache("深圳技术", 5);
        assert_eq!(hits_zh.len(), 1);
        assert_eq!(db.stats().unwrap().total, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
