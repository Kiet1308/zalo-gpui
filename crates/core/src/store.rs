//! Local message store. History lives on disk; the UI only ever holds the page it shows.

use crate::{Body, Contact, Conv, Kind, Media, Message, Result, Status, Thread};
use rusqlite::{Connection, OptionalExtension, Row, functions::FunctionFlags, params};
use std::path::{Path, PathBuf};

/// What a conversation is marked as.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Flag {
    Pinned,
    Muted,
    Hidden,
    Archived,
    /// Until when it is off the list, in milliseconds.
    Removed,
}

impl Flag {
    fn column(self) -> &'static str {
        match self {
            Flag::Pinned => "pinned",
            Flag::Muted => "muted",
            Flag::Hidden => "hidden",
            Flag::Archived => "archived",
            Flag::Removed => "removed",
        }
    }
}

pub struct Store(Connection);

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS contact(
  kind INTEGER, id INTEGER, name TEXT NOT NULL, avatar TEXT NOT NULL, extra INTEGER NOT NULL,
  friend INTEGER NOT NULL, PRIMARY KEY(kind, id)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS conv(
  kind INTEGER, id INTEGER, preview TEXT NOT NULL, last_ts INTEGER NOT NULL, unread INTEGER NOT NULL DEFAULT 0,
  pinned INTEGER NOT NULL DEFAULT 0, muted INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(kind, id)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS msg(
  kind INTEGER NOT NULL, conv INTEGER NOT NULL, id INTEGER NOT NULL, cli INTEGER NOT NULL, sender INTEGER NOT NULL,
  name TEXT NOT NULL, ts INTEGER NOT NULL, type TEXT NOT NULL, body TEXT NOT NULL, quote TEXT,
  status INTEGER NOT NULL);
CREATE UNIQUE INDEX IF NOT EXISTS msg_id ON msg(kind, conv, id) WHERE id > 0;
CREATE INDEX IF NOT EXISTS msg_cli ON msg(kind, conv, cli);
CREATE INDEX IF NOT EXISTS msg_ts ON msg(kind, conv, ts, id);
CREATE INDEX IF NOT EXISTS msg_sending ON msg(status) WHERE status = 0;
CREATE TABLE IF NOT EXISTS find(row INTEGER PRIMARY KEY, ts INTEGER NOT NULL, text TEXT NOT NULL);
CREATE TRIGGER IF NOT EXISTS find_add AFTER INSERT ON msg WHEN words(new.body) != '' BEGIN
  INSERT OR REPLACE INTO find VALUES(new.rowid, new.ts, words(new.body)); END;
CREATE TRIGGER IF NOT EXISTS find_change AFTER UPDATE OF body, ts ON msg BEGIN
  INSERT OR REPLACE INTO find VALUES(new.rowid, new.ts, words(new.body)); END;
CREATE TRIGGER IF NOT EXISTS find_drop AFTER DELETE ON msg BEGIN DELETE FROM find WHERE row = old.rowid; END;
CREATE TABLE IF NOT EXISTS react(
  kind INTEGER, conv INTEGER, msg INTEGER, uid INTEGER, icon TEXT NOT NULL,
  PRIMARY KEY(kind, conv, msg, uid)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS kv(k TEXT PRIMARY KEY, v TEXT NOT NULL) WITHOUT ROWID;
";

const MSG_COLS: &str = "id, cli, sender, name, ts, type, body, quote, status";

impl Store {
    /// Waits out a previous instance: one that is closing, or was just killed, holds the file for a moment.
    pub fn open(path: &Path) -> Result<Self> {
        use rusqlite::ErrorCode::*;
        let mut tries = 0;
        loop {
            match Connection::open(path).map_err(Into::into).and_then(Self::init) {
                Err(crate::Error::Db(e))
                    if tries < 25
                        && matches!(
                            e.sqlite_error_code(),
                            Some(DatabaseBusy | DatabaseLocked | SystemIoFailure | CannotOpen)
                        ) =>
                {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
                other => return other,
            }
        }
    }

    fn init(db: Connection) -> Result<Self> {
        // Exclusive: one process owns the file, so WAL needs no shared memory file next to it.
        // 1 MB page cache: the working set is one screen of rows.
        db.execute_batch(
            "PRAGMA locking_mode=EXCLUSIVE; PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA cache_size=-1024;
             PRAGMA temp_store=MEMORY; PRAGMA journal_size_limit=4194304;",
        )?;
        db.create_scalar_function("words", 1, FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC, |c| {
            Ok(words(c.get_raw(0).as_str().unwrap_or_default()))
        })?;
        db.execute_batch(SCHEMA)?;
        repair(&db)?;
        // A send cut off by exit can no longer complete.
        db.execute("UPDATE msg SET status = 4 WHERE status = 0", [])?;
        Ok(Self(db))
    }

    /// Runs `f` in one transaction: a burst of messages costs one fsync.
    pub fn batch<T>(&self, f: impl FnOnce(&Self) -> Result<T>) -> Result<T> {
        let tx = self.0.unchecked_transaction()?;
        let out = f(self)?;
        tx.commit()?;
        Ok(out)
    }

    pub fn get(&self, k: &str) -> Option<String> {
        self.0.query_row("SELECT v FROM kv WHERE k = ?", [k], |r| r.get(0)).ok()
    }

    pub fn set(&self, k: &str, v: &str) -> Result<()> {
        self.0.execute("INSERT OR REPLACE INTO kv VALUES(?, ?)", [k, v])?;
        Ok(())
    }

    /// Where a file sent from here is on disk, under the `local:` url its message has until the server's copy is
    /// known. Survives a restart, so a failed send can be shown and repeated.
    pub fn own_file(&self, url: &str) -> Option<PathBuf> {
        self.get(url).filter(|_| url.starts_with("local:")).map(PathBuf::from)
    }

    pub fn set_saved(&self, url: &str, path: &Path) -> Result<()> {
        self.set(&format!("saved:{url}"), &path.to_string_lossy())
    }

    /// Downloads made so far and where they went.
    pub fn saved(&self) -> Result<Vec<(String, PathBuf)>> {
        let mut q = self.0.prepare("SELECT substr(k, 7), v FROM kv WHERE k >= 'saved:' AND k < 'saved;'")?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, PathBuf::from(r.get::<_, String>(1)?))))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Local data belongs to one account; another one starts clean.
    pub fn wipe(&self) -> Result<()> {
        self.0.execute_batch(
            "DELETE FROM msg; DELETE FROM react; DELETE FROM conv; DELETE FROM contact; DELETE FROM kv; VACUUM;",
        )?;
        Ok(())
    }

    // ---- contacts ----

    pub fn put_contact(&self, kind: Kind, c: &Contact) -> Result<()> {
        self.0
            .prepare_cached(
                "INSERT INTO contact VALUES(?, ?, ?, ?, ?, ?) ON CONFLICT DO UPDATE SET
                 name = excluded.name, avatar = excluded.avatar, extra = excluded.extra,
                 friend = MAX(friend, excluded.friend)",
            )?
            .execute(params![kind as u8, c.id as i64, c.name, c.avatar, c.extra, c.is_friend])?;
        Ok(())
    }

    /// Replaces the membership list for `kind`, keeping names of former friends or groups for history.
    pub fn set_contacts(&self, kind: Kind, list: &[Contact]) -> Result<()> {
        self.batch(|s| {
            s.0.execute("UPDATE contact SET friend = 0 WHERE kind = ?", [kind as u8])?;
            list.iter().try_for_each(|c| s.put_contact(kind, c))
        })
    }

    pub fn contact(&self, t: Thread) -> Result<Option<Contact>> {
        Ok(self
            .0
            .prepare_cached("SELECT id, name, avatar, extra, friend FROM contact WHERE kind = ? AND id = ?")?
            .query_row(params![t.kind as u8, t.id as i64], contact_row)
            .optional()?)
    }

    pub fn contacts(&self, kind: Kind) -> Result<Vec<Contact>> {
        let mut q = self.0.prepare_cached(
            "SELECT id, name, avatar, extra, friend FROM contact c WHERE kind = ? AND friend = 1
             AND NOT EXISTS (SELECT 1 FROM conv v WHERE v.kind = c.kind AND v.id = c.id AND v.hidden)",
        )?;
        let rows = q.query_map([kind as u8], contact_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    // ---- conversations ----

    pub fn convs(&self) -> Result<Vec<Conv>> {
        // Rows without messages only carry flags, such as a muted group that never spoke here.
        let sql = format!(
            "{CONV_SELECT} WHERE v.last_ts > v.removed OR v.pinned OR v.hidden ORDER BY v.pinned DESC, v.last_ts DESC"
        );
        let mut q = self.0.prepare_cached(&sql)?;
        let rows = q.query_map([], conv_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn conv(&self, t: Thread) -> Result<Option<Conv>> {
        Ok(self
            .0
            .prepare_cached(&format!("{CONV_SELECT} WHERE v.kind = ? AND v.id = ?"))?
            .query_row(params![t.kind as u8, t.id as i64], conv_row)
            .optional()?)
    }

    pub fn ensure_conv(&self, t: Thread) -> Result<()> {
        self.0
            .prepare_cached("INSERT OR IGNORE INTO conv(kind, id, preview, last_ts) VALUES(?, ?, '', 0)")?
            .execute(params![t.kind as u8, t.id as i64])?;
        Ok(())
    }

    /// Puts a conversation without messages at the top of the list.
    pub fn start(&self, t: Thread) -> Result<()> {
        self.ensure_conv(t)?;
        let sql = "UPDATE conv SET last_ts = MAX(last_ts, ?3), preview = IIF(preview = '', ?4, preview)
             WHERE kind = ?1 AND id = ?2";
        let key = params![t.kind as u8, t.id as i64, crate::now_ms() as i64, "Nhóm mới"];
        self.0.execute(sql, key)?;
        Ok(())
    }

    /// A group we are no longer in. What was said there stays readable.
    pub fn forget_group(&self, id: u64) -> Result<()> {
        self.0.execute("UPDATE contact SET friend = 0 WHERE kind = 1 AND id = ?", [id as i64])?;
        Ok(())
    }

    pub fn read(&self, t: Thread) -> Result<()> {
        self.0.execute("UPDATE conv SET unread = 0 WHERE kind = ? AND id = ?", params![t.kind as u8, t.id as i64])?;
        Ok(())
    }

    pub fn flag(&self, t: Thread, flag: Flag, value: i64) -> Result<()> {
        self.ensure_conv(t)?;
        let sql = format!("UPDATE conv SET {} = ?3 WHERE kind = ?1 AND id = ?2", flag.column());
        self.0.prepare_cached(&sql)?.execute(params![t.kind as u8, t.id as i64, value])?;
        Ok(())
    }

    /// Replaces a flag everywhere. `muted` takes when it ends, in seconds; 1 never does.
    pub fn set_flags(&self, flag: Flag, list: &[(Thread, i64)]) -> Result<()> {
        self.batch(|s| {
            s.0.execute(&format!("UPDATE conv SET {0} = 0 WHERE {0} != 0", flag.column()), [])?;
            list.iter().try_for_each(|(t, value)| s.flag(*t, flag, *value))
        })
    }

    // ---- messages ----

    /// Stores a message once. Returns false when it was already known.
    pub fn put_msg(&self, t: Thread, m: &Message, unread: bool) -> Result<bool> {
        let body = serde_json::to_string(&m.body)?;
        if m.id > 0 && m.cli_id > 0 {
            // The echo of our own send completes the pending row, with the server's urls in the body.
            let key = params![
                t.kind as u8,
                t.id as i64,
                m.cli_id as i64,
                m.id as i64,
                m.status as u8,
                m.ts,
                body,
                m.msg_type
            ];
            let sql = "UPDATE msg SET id = ?4, status = MAX(status % 4, ?5), ts = ?6, type = ?8,
                 body = IIF(?7 ->> 't' = 'Voice' AND ?7 ->> 'ms' = 0, json_set(?7, '$.ms', COALESCE(body ->> 'ms', 0)), ?7)
                 WHERE kind = ?1 AND conv = ?2 AND cli = ?3 AND id = 0";
            match self.0.prepare_cached(sql)?.execute(key) {
                Ok(0) => {}
                Ok(_) => return self.touch(t, m, false).map(|_| false),
                // Both the HTTP reply and the socket echo stored it: drop the pending twin.
                Err(e) if e.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) => {
                    let sql = "DELETE FROM msg WHERE kind = ?1 AND conv = ?2 AND cli = ?3 AND id = 0";
                    self.0.prepare_cached(sql)?.execute(params![t.kind as u8, t.id as i64, m.cli_id as i64])?;
                    return Ok(false);
                }
                Err(e) => return Err(e.into()),
            }
        }
        if m.cli_id > 0 && self.merge_copy(t, m)? {
            return Ok(false);
        }
        let n = self.0.prepare_cached("INSERT OR IGNORE INTO msg VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")?.execute(
            params![
                t.kind as u8,
                t.id as i64,
                m.id as i64,
                m.cli_id as i64,
                m.from as i64,
                m.from_name,
                m.ts,
                m.msg_type,
                body,
                m.quote.as_ref().map(serde_json::to_string).transpose()?,
                m.status as u8,
            ],
        )?;
        if n > 0 {
            self.touch(t, m, unread)?;
        } else {
            // Our local placeholder, stored before the echo came, or a message an earlier version could not read: as
            // unknown, or as the text that came with a file.
            // Every lookup by id says `id > 0`, without which the index on it cannot be used.
            let sql = "UPDATE msg SET type = ?5, quote = COALESCE(quote, ?6),
                 body = IIF(?4 ->> 't' = 'Voice' AND ?4 ->> 'ms' = 0, json_set(?4, '$.ms', COALESCE(body ->> 'ms', 0)), ?4)
                 WHERE kind = ?1 AND conv = ?2 AND id = ?3 AND id > 0
                 AND (body ->> 'url' LIKE 'local:%' OR body ->> 't' = 'Other'
                 OR (body ->> 't' = 'Text' AND ?4 ->> 't' NOT IN ('Text', 'Other')))";
            let quote = m.quote.as_ref().map(serde_json::to_string).transpose()?;
            let key = params![t.kind as u8, t.id as i64, m.id as i64, body, m.msg_type, quote];
            if self.0.prepare_cached(sql)?.execute(key)? > 0 {
                // The newest message may also be the one the list previews.
                self.touch(t, m, false)?;
            }
        }
        Ok(n > 0)
    }

    /// Whether this message is already here under its other id: the server's, or the client's when the phone
    /// did not know the server's. The stored row ends up with the server's.
    fn merge_copy(&self, t: Thread, m: &Message) -> Result<bool> {
        let key = params![t.kind as u8, t.id as i64, m.cli_id as i64, m.from as i64, m.id as i64];
        let other: Option<i64> = self.0.prepare_cached(FIND_COPY)?.query_row(key, |r| r.get(0)).optional()?;
        if other.is_none() {
            return Ok(false);
        }
        if m.id != m.cli_id {
            let sql = "UPDATE OR IGNORE msg INDEXED BY msg_cli SET id = ?5
                 WHERE kind = ?1 AND conv = ?2 AND cli = ?3 AND sender = ?4 AND id > 0 AND id = cli";
            self.0.prepare_cached(sql)?.execute(key)?;
        }
        Ok(true)
    }

    fn touch(&self, t: Thread, m: &Message, unread: bool) -> Result<()> {
        self.ensure_conv(t)?;
        self.0
            .prepare_cached(
                "UPDATE conv SET unread = unread + ?4, preview = IIF(?3 >= last_ts, ?5, preview),
                 last_ts = MAX(last_ts, ?3) WHERE kind = ?1 AND id = ?2",
            )?
            .execute(params![t.kind as u8, t.id as i64, m.ts, unread, m.body.preview()])?;
        Ok(())
    }

    /// One page ending just before the `(ts, id)` cursor, oldest first. `None` starts at the newest.
    pub fn page(&self, t: Thread, before: Option<(i64, u64)>, limit: u32) -> Result<Vec<Message>> {
        let sql = format!(
            "SELECT {MSG_COLS} FROM msg WHERE kind = ? AND conv = ? AND (ts, id) < (?, ?)
             ORDER BY ts DESC, id DESC LIMIT ?"
        );
        let (ts, id) = before.map_or((i64::MAX, i64::MAX), |(ts, id)| (ts, id as i64));
        let mut q = self.0.prepare_cached(&sql)?;
        let rows = q.query_map(params![t.kind as u8, t.id as i64, ts, id, limit], msg_row)?;
        let mut out: Vec<Message> = rows.collect::<Result<_, _>>()?;
        out.reverse();
        for m in &mut out {
            m.reacts = self.reacts(t, m.id)?;
        }
        Ok(out)
    }

    /// Messages from the `(ts, id)` position on, oldest first.
    pub fn page_from(&self, t: Thread, from: (i64, u64), limit: u32) -> Result<Vec<Message>> {
        let sql = format!(
            "SELECT {MSG_COLS} FROM msg WHERE kind = ? AND conv = ? AND (ts, id) >= (?, ?) ORDER BY ts, id LIMIT ?"
        );
        let mut q = self.0.prepare_cached(&sql)?;
        let rows = q.query_map(params![t.kind as u8, t.id as i64, from.0, from.1 as i64, limit], msg_row)?;
        let mut out: Vec<Message> = rows.collect::<Result<_, _>>()?;
        for m in &mut out {
            m.reacts = self.reacts(t, m.id)?;
        }
        Ok(out)
    }

    /// The id the server knows the message at this position by, or the next one after it that it knows. Our own
    /// messages copied from the phone only carry the id they were sent under.
    pub fn server_id(&self, t: Thread, from: (i64, u64)) -> Result<Option<u64>> {
        let mut q = self.0.prepare_cached(
            "SELECT id FROM msg INDEXED BY msg_ts WHERE kind = ? AND conv = ? AND (ts, id) >= (?, ?) AND id > 0
             AND id != cli ORDER BY ts, id LIMIT 1",
        )?;
        let key = params![t.kind as u8, t.id as i64, from.0, from.1 as i64];
        Ok(q.query_row(key, |r| Ok(r.get::<_, i64>(0)? as u64)).optional()?)
    }

    pub fn last_incoming(&self, t: Thread, me: u64) -> Result<Option<Message>> {
        let key = params![t.kind as u8, t.id as i64, me as i64];
        Ok(self.0.prepare_cached(&last_incoming_sql())?.query_row(key, msg_row).optional()?)
    }

    pub fn pending(&self, t: Thread, cli: u64) -> Result<Option<Message>> {
        let sql = format!("SELECT {MSG_COLS} FROM msg WHERE kind = ? AND conv = ? AND cli = ? AND id = 0");
        let key = params![t.kind as u8, t.id as i64, cli as i64];
        Ok(self.0.prepare_cached(&sql)?.query_row(key, msg_row).optional()?)
    }

    pub fn msg(&self, t: Thread, id: u64) -> Result<Option<Message>> {
        let sql = by_id_sql();
        let row = self
            .0
            .prepare_cached(&sql)?
            .query_row(params![t.kind as u8, t.id as i64, id as i64], msg_row)
            .optional()?;
        let Some(mut m) = row else { return Ok(None) };
        m.reacts = self.reacts(t, id)?;
        Ok(Some(m))
    }

    /// Outcome of a send. `id` is 0 on failure.
    pub fn sent(&self, t: Thread, cli: u64, id: u64) -> Result<()> {
        let status = if id == 0 { Status::Failed } else { Status::Sent };
        let sql =
            "UPDATE OR REPLACE msg SET id = ?4, status = ?5 WHERE kind = ?1 AND conv = ?2 AND cli = ?3 AND id = 0";
        self.0.execute(sql, params![t.kind as u8, t.id as i64, cli as i64, id as i64, status as u8])?;
        Ok(())
    }

    pub fn discard(&self, t: Thread, cli: u64) -> Result<()> {
        let sql = "DELETE FROM msg WHERE kind = ? AND conv = ? AND cli = ? AND id = 0";
        self.0.execute(sql, params![t.kind as u8, t.id as i64, cli as i64])?;
        Ok(())
    }

    /// Marks our messages up to `id` as delivered or seen.
    pub fn receipt(&self, t: Thread, me: u64, id: u64, status: Status) -> Result<()> {
        self.0.prepare_cached(RECEIPT)?.execute(params![
            t.kind as u8,
            t.id as i64,
            me as i64,
            id as i64,
            status as u8
        ])?;
        Ok(())
    }

    pub fn recall(&self, t: Thread, id: u64) -> Result<()> {
        let body = serde_json::to_string(&Body::Recalled)?;
        self.0.execute(
            "UPDATE msg SET body = ?4, quote = NULL WHERE kind = ?1 AND conv = ?2 AND id = ?3 AND id > 0",
            params![t.kind as u8, t.id as i64, id as i64, body],
        )?;
        self.0.execute(
            "UPDATE conv SET preview = ?4 WHERE kind = ?1 AND id = ?2 AND last_ts =
             (SELECT ts FROM msg WHERE kind = ?1 AND conv = ?2 AND id = ?3 AND id > 0)",
            params![t.kind as u8, t.id as i64, id as i64, Body::Recalled.preview()],
        )?;
        Ok(())
    }

    /// An empty icon removes the reaction.
    pub fn react(&self, t: Thread, msg: u64, uid: u64, icon: &str) -> Result<()> {
        let key = params![t.kind as u8, t.id as i64, msg as i64, uid as i64, icon];
        let sql = if icon.is_empty() {
            "DELETE FROM react WHERE kind = ?1 AND conv = ?2 AND msg = ?3 AND uid = ?4 AND ?5 = ''"
        } else {
            "INSERT OR REPLACE INTO react VALUES(?1, ?2, ?3, ?4, ?5)"
        };
        self.0.prepare_cached(sql)?.execute(key)?;
        Ok(())
    }

    fn reacts(&self, t: Thread, msg: u64) -> Result<Vec<(u64, String)>> {
        let mut q = self.0.prepare_cached("SELECT uid, icon FROM react WHERE kind = ? AND conv = ? AND msg = ?")?;
        let rows = q.query_map(params![t.kind as u8, t.id as i64, msg as i64], |r| {
            Ok((r.get::<_, i64>(0)? as u64, r.get(1)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Newest matches first. `needle` is plain text.
    // shortcut: LIKE scan and ASCII-only case folding, switch to FTS5 past roughly a million messages.
    /// Newest first, ignoring case and marks.
    pub fn search(&self, needle: &str, limit: u32) -> Result<Vec<(Thread, Message)>> {
        let sql = format!(
            "SELECT {MSG_COLS}, kind, conv FROM (SELECT row, ts AS at FROM find WHERE instr(text, ?) ORDER BY at DESC LIMIT ?)
             JOIN msg ON msg.rowid = row
             WHERE NOT EXISTS (SELECT 1 FROM conv v WHERE v.kind = msg.kind AND v.id = msg.conv AND v.hidden)
             ORDER BY at DESC"
        );
        let mut q = self.0.prepare_cached(&sql)?;
        let rows = q.query_map(params![crate::fold(needle), limit], |r| {
            Ok((Thread { kind: r.get::<_, u8>(9)?.into(), id: r.get::<_, i64>(10)? as u64 }, msg_row(r)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Messages of one conversation that contain `needle`, newest first.
    pub fn search_in(&self, t: Thread, needle: &str, limit: u32) -> Result<Vec<u64>> {
        // The trigger keeps `row` in step with msg, so walking the conversation and looking up each text is enough.
        let mut q = self.0.prepare_cached(
            "SELECT id FROM msg INDEXED BY msg_ts JOIN find ON row = msg.rowid
             WHERE kind = ? AND conv = ? AND id > 0 AND instr(text, ?) ORDER BY msg.ts DESC, id DESC LIMIT ?",
        )?;
        let key = params![t.kind as u8, t.id as i64, crate::fold(needle), limit];
        let rows = q.query_map(key, |r| Ok(r.get::<_, i64>(0)? as u64))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// One page of what was sent in a conversation, newest first.
    pub fn media(&self, t: Thread, what: Media, before: Option<(i64, u64)>, limit: u32) -> Result<Vec<Message>> {
        let (join, wanted) = match what {
            Media::Photos => ("", "body ->> 't' IN ('Photo', 'Video')"),
            Media::Files => ("", "body ->> 't' = 'File'"),
            Media::Links => {
                ("JOIN find ON row = msg.rowid", "instr(text, 'http') AND body ->> 't' IN ('Link', 'Text')")
            }
        };
        let columns: Vec<String> = MSG_COLS.split(", ").map(|c| format!("msg.{c}")).collect();
        let sql = format!(
            "SELECT {} FROM msg INDEXED BY msg_ts {join} WHERE kind = ? AND conv = ? AND (msg.ts, id) < (?, ?) AND id > 0
             AND {wanted} ORDER BY msg.ts DESC, id DESC LIMIT ?",
            columns.join(", ")
        );
        let (ts, id) = before.map_or((i64::MAX, i64::MAX), |(ts, id)| (ts, id as i64));
        let mut q = self.0.prepare_cached(&sql)?;
        let rows = q.query_map(params![t.kind as u8, t.id as i64, ts, id, limit], msg_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

/// Corrects what earlier versions stored wrong. Each step runs once per database.
fn repair(db: &Connection) -> Result<()> {
    let done: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if done < 1 {
        // The phone does not know the server id of our own messages, so its copy is stored under the client id.
        // Where the real one is here as well, that copy is a duplicate. The index is named because the planner
        // prefers the one on `id`, which reads the whole conversation for every row.
        db.execute(
            "DELETE FROM msg WHERE id = cli AND id > 0 AND EXISTS (SELECT 1 FROM msg o INDEXED BY msg_cli
             WHERE o.kind = msg.kind AND o.conv = msg.conv AND o.cli = msg.cli AND o.sender = msg.sender
             AND o.id > 0 AND o.id != o.cli)",
            [],
        )?;
        // The phone's number for a recalled message was taken to mean a sticker.
        db.execute(
            "UPDATE msg SET body = ?1 WHERE type = 'chat.sticker' AND body ->> 't' = 'Sticker' AND body ->> 'id' = 0",
            [serde_json::to_string(&Body::Recalled)?],
        )?;
        db.execute_batch("PRAGMA user_version = 1")?;
    }
    if done < 2 {
        // Messages from before they were made searchable without marks.
        db.execute_batch(
            "BEGIN; INSERT OR REPLACE INTO find SELECT rowid, ts, words(body) FROM msg WHERE words(body) != '';
             PRAGMA user_version = 2; COMMIT",
        )?;
    }
    if done < 3 {
        db.execute_batch(
            "BEGIN; ALTER TABLE conv ADD COLUMN hidden INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE conv ADD COLUMN archived INTEGER NOT NULL DEFAULT 0; PRAGMA user_version = 3; COMMIT",
        )?;
    }
    if done < 4 {
        db.execute_batch(
            "BEGIN; ALTER TABLE conv ADD COLUMN removed INTEGER NOT NULL DEFAULT 0; PRAGMA user_version = 4; COMMIT",
        )?;
    }
    Ok(())
}

/// What of a stored body can be searched for, without case and marks.
fn words(body: &str) -> String {
    match serde_json::from_str(body) {
        Ok(Body::Text { text }) => crate::fold(&text),
        Ok(Body::Photo { caption, .. }) => crate::fold(&caption),
        Ok(Body::File { name, .. }) => crate::fold(&name),
        Ok(Body::Link { title, url, .. }) => crate::fold(&format!("{title} {url}")),
        _ => String::new(),
    }
}

/// Walks back from the newest message; the index on `id` would sort the whole conversation first.
fn last_incoming_sql() -> String {
    format!(
        "SELECT {MSG_COLS} FROM msg INDEXED BY msg_ts
         WHERE kind = ? AND conv = ? AND sender != ? AND id > 0 ORDER BY ts DESC LIMIT 1"
    )
}

fn by_id_sql() -> String {
    format!("SELECT {MSG_COLS} FROM msg WHERE kind = ? AND conv = ? AND id = ? AND id > 0")
}

/// shortcut: only the newest 300 messages, so a receipt does not walk a long conversation. Older ones keep an earlier
/// tick if nobody looked at the chat while 300 messages went by.
const RECEIPT: &str = "UPDATE msg SET status = ?5 WHERE rowid IN (SELECT rowid FROM msg INDEXED BY msg_ts
    WHERE kind = ?1 AND conv = ?2 ORDER BY ts DESC, id DESC LIMIT 300)
    AND sender = ?3 AND status IN (1, 2) AND status < ?5 AND id > 0 AND id <= ?4";

/// Finds a message's other copy. See `repair` for why the index is named.
const FIND_COPY: &str =
    "SELECT id FROM msg INDEXED BY msg_cli WHERE kind = ?1 AND conv = ?2 AND cli = ?3 AND sender = ?4
    AND id > 0 AND id != ?5 AND (id = cli OR ?5 = cli) LIMIT 1";

const CONV_SELECT: &str = "SELECT v.kind, v.id, COALESCE(c.name, ''), COALESCE(c.avatar, ''), v.preview, v.last_ts,
    v.unread, v.pinned, v.muted, v.hidden, v.archived, v.last_ts <= v.removed AND NOT v.pinned AND NOT v.hidden, (SELECT sender || ' ' || name FROM msg INDEXED BY msg_ts
    WHERE kind = v.kind AND conv = v.id ORDER BY ts DESC, id DESC LIMIT 1) FROM conv v LEFT JOIN contact c ON c.kind = v.kind AND c.id = v.id";

fn conv_row(r: &Row) -> rusqlite::Result<Conv> {
    let last: String = r.get::<_, Option<_>>(12)?.unwrap_or_default();
    let muted: i64 = r.get(8)?;
    let (from, name) = last.split_once(' ').unwrap_or_default();
    Ok(Conv {
        last_from: from.parse::<i64>().unwrap_or(0) as u64,
        last_name: name.into(),
        thread: Thread { kind: r.get::<_, u8>(0)?.into(), id: r.get::<_, i64>(1)? as u64 },
        name: r.get(2)?,
        avatar: r.get(3)?,
        preview: r.get(4)?,
        last_ts: r.get(5)?,
        unread: r.get(6)?,
        pinned: r.get(7)?,
        muted: muted == 1 || muted > crate::now_ms() as i64 / 1000,
        hidden: r.get(9)?,
        archived: r.get(10)?,
        removed: r.get(11)?,
    })
}

fn contact_row(r: &Row) -> rusqlite::Result<Contact> {
    Ok(Contact {
        id: r.get::<_, i64>(0)? as u64,
        name: r.get(1)?,
        avatar: r.get(2)?,
        extra: r.get(3)?,
        is_friend: r.get(4)?,
    })
}

fn msg_row(r: &Row) -> rusqlite::Result<Message> {
    let body: String = r.get(6)?;
    let quote: Option<String> = r.get(7)?;
    Ok(Message {
        id: r.get::<_, i64>(0)? as u64,
        cli_id: r.get::<_, i64>(1)? as u64,
        from: r.get::<_, i64>(2)? as u64,
        from_name: r.get(3)?,
        ts: r.get(4)?,
        msg_type: r.get(5)?,
        // A row written by a newer build must not make the whole page unreadable.
        body: serde_json::from_str(&body).unwrap_or_else(|_| Body::unknown(&body.clone().into())),
        quote: quote.and_then(|q| serde_json::from_str(&q).ok()),
        status: r.get::<_, u8>(8)?.into(),
        reacts: vec![],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: Thread = Thread { kind: Kind::User, id: 42 };

    fn store() -> Store {
        Store::init(Connection::open_in_memory().unwrap()).unwrap()
    }

    fn msg(id: u64, cli: u64, ts: i64, text: &str) -> Message {
        Message {
            id,
            cli_id: cli,
            from: 42,
            from_name: "An".into(),
            ts,
            msg_type: "webchat".into(),
            body: Body::Text { text: text.into() },
            quote: None,
            status: Status::Sent,
            reacts: vec![],
        }
    }

    #[test]
    fn dedupes_orders_and_counts_unread() {
        let s = store();
        assert!(s.put_msg(T, &msg(2, 0, 200, "b"), true).unwrap());
        assert!(!s.put_msg(T, &msg(2, 0, 200, "b"), true).unwrap());
        assert!(s.put_msg(T, &msg(1, 0, 100, "a"), true).unwrap());
        let c = s.conv(T).unwrap().unwrap();
        assert_eq!((c.unread, c.preview.as_str(), c.last_ts), (2, "b", 200));
        s.read(T).unwrap();
        assert_eq!(s.conv(T).unwrap().unwrap().unread, 0);
        let page = s.page(T, None, 10).unwrap();
        assert_eq!(page.iter().map(|m| m.id).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(s.page(T, Some((200, 2)), 10).unwrap().len(), 1);
    }

    #[test]
    fn own_send_then_echo_is_one_row_either_order() {
        for echo_first in [true, false] {
            let s = store();
            let mut pending = msg(0, 777, 100, "hi");
            pending.status = Status::Sending;
            s.put_msg(T, &pending, false).unwrap();
            if echo_first {
                s.put_msg(T, &msg(9, 777, 101, "hi"), false).unwrap();
                s.sent(T, 777, 9).unwrap();
            } else {
                s.sent(T, 777, 9).unwrap();
                s.put_msg(T, &msg(9, 777, 101, "hi"), false).unwrap();
            }
            let page = s.page(T, None, 10).unwrap();
            assert_eq!(page.len(), 1, "echo_first={echo_first}");
            assert_eq!((page[0].id, page[0].status), (9, Status::Sent));
        }
    }

    #[test]
    fn search_ignores_marks_and_follows_changes() {
        let s = store();
        s.put_msg(T, &msg(1, 1, 10, "Mang theo TÀI LIỆU nhé"), false).unwrap();
        s.put_msg(T, &msg(2, 2, 30, "tài liệu mới"), false).unwrap();
        s.put_msg(T, &msg(3, 3, 20, "việc khác 100%"), false).unwrap();
        let ids = |q: &str| s.search(q, 10).unwrap().iter().map(|h| h.1.id).collect::<Vec<_>>();
        assert_eq!(ids("tai lieu"), [2, 1]);
        assert_eq!(ids("Tài Liệu"), [2, 1]);
        assert_eq!((ids("0%"), ids("_")), (vec![3], vec![]));
        assert_eq!(s.search_in(T, "TAI lieu", 10).unwrap(), [2, 1]);
        let other = Thread { id: T.id + 1, ..T };
        assert!(s.search_in(other, "tai lieu", 10).unwrap().is_empty());
        s.recall(T, 2).unwrap();
        assert_eq!(ids("tai lieu"), [1]);
        s.wipe().unwrap();
        assert!(ids("tai").is_empty());
    }

    #[test]
    fn own_files_are_found_only_by_local_urls() {
        let s = store();
        s.set("local:5", "C:/a.png").unwrap();
        s.set("other", "C:/b.png").unwrap();
        assert_eq!(s.own_file("local:5"), Some("C:/a.png".into()));
        assert_eq!((s.own_file("other"), s.own_file("local:6")), (None, None));
    }

    /// The server does not repeat how long our own recording is.
    #[test]
    fn a_recording_keeps_its_length() {
        let voice = |url: &str, ms| Body::Voice { url: url.into(), ms };
        // The answer to the request and the echo race each other.
        for echo_first in [true, false] {
            let s = store();
            let mut pending = msg(0, 777, 100, "");
            pending.body = voice("local:1", 2500);
            s.put_msg(T, &pending, false).unwrap();
            if !echo_first {
                s.sent(T, 777, 9).unwrap();
            }
            let mut echo = msg(9, 777, 101, "");
            echo.body = voice("https://x.dlfl.vn/a", 0);
            s.put_msg(T, &echo, false).unwrap();
            assert_eq!(s.msg(T, 9).unwrap().unwrap().body, voice("https://x.dlfl.vn/a", 2500), "{echo_first}");
        }
    }

    #[test]
    fn hidden_conversations_are_not_found() {
        let s = store();
        s.put_contact(Kind::User, &Contact { id: T.id, name: "A".into(), is_friend: true, ..Default::default() })
            .unwrap();
        s.put_msg(T, &msg(1, 1, 1, "xin chào"), false).unwrap();
        assert_eq!((s.contacts(T.kind).unwrap().len(), s.search("chao", 5).unwrap().len()), (1, 1));
        s.flag(T, Flag::Hidden, 1).unwrap();
        assert_eq!((s.contacts(T.kind).unwrap().len(), s.search("chao", 5).unwrap().len()), (0, 0));
        assert!(s.conv(T).unwrap().unwrap().quiet());
    }

    #[test]
    fn a_removed_conversation_comes_back_with_the_next_message() {
        let s = store();
        s.put_msg(T, &msg(1, 1, 100, "a"), false).unwrap();
        s.flag(T, Flag::Removed, 150).unwrap();
        assert!(s.convs().unwrap().is_empty() && s.conv(T).unwrap().unwrap().removed);
        // Its messages are still there.
        assert_eq!(s.page(T, None, 5).unwrap().len(), 1);
        s.put_msg(T, &msg(2, 2, 200, "b"), true).unwrap();
        let back = s.convs().unwrap();
        assert_eq!((back.len(), back[0].unread, back[0].removed), (1, 1, false));
    }

    #[test]
    fn mutes_end_by_themselves() {
        let s = store();
        let now = crate::now_ms() as i64 / 1000;
        for (until, muted) in [(0, false), (1, true), (now + 60, true), (now - 60, false)] {
            s.flag(T, Flag::Muted, until).unwrap();
            assert_eq!(s.conv(T).unwrap().unwrap().muted, muted);
        }
    }

    #[test]
    fn media_are_listed_by_kind_and_page() {
        let s = store();
        let put = |id: u64, body: Body| {
            let mut m = msg(id, id, id as i64, "");
            m.body = body;
            s.put_msg(T, &m, false).unwrap();
        };
        let photo = || Body::Photo { url: "u".into(), thumb: "t".into(), w: 1, h: 1, caption: String::new() };
        (1..=5).for_each(|i| put(i, photo()));
        put(6, Body::File { url: "u".into(), name: "a".into(), size: 1 });
        put(7, Body::Text { text: "xem HTTPS://a.vn nhé".into() });
        put(8, Body::Text { text: "không có".into() });
        put(9, Body::Link { url: "https://b.vn".into(), title: "b".into(), desc: "".into(), thumb: "".into() });
        s.recall(T, 4).unwrap();
        let ids = |what, before| s.media(T, what, before, 3).unwrap().iter().map(|m| m.id).collect::<Vec<_>>();
        assert_eq!(ids(Media::Photos, None), [5, 3, 2]);
        assert_eq!(ids(Media::Photos, Some((2, 2))), [1]);
        assert_eq!(ids(Media::Files, None), [6]);
        assert_eq!(ids(Media::Links, None), [9, 7]);
        assert!(s.media(Thread { id: 1, ..T }, Media::Photos, None, 3).unwrap().is_empty());
    }

    #[test]
    fn saved_files_are_remembered() {
        let s = store();
        s.set("save", "x").unwrap();
        s.set("savedx", "x").unwrap();
        s.set_saved("https://a/b", Path::new("C:/b.pdf")).unwrap();
        assert_eq!(s.saved().unwrap(), [("https://a/b".into(), "C:/b.pdf".into())]);
    }

    #[test]
    fn echo_replaces_the_local_placeholder_either_order() {
        let photo = |url: &str| Body::Photo { url: url.into(), thumb: url.into(), w: 1, h: 1, caption: String::new() };
        for echo_first in [true, false] {
            let s = store();
            let mut pending = msg(0, 777, 100, "");
            pending.body = photo("local:777");
            pending.status = Status::Sending;
            s.put_msg(T, &pending, false).unwrap();
            let mut echo = msg(9, 777, 101, "");
            echo.body = photo("https://x.zdn.vn/1.jpg");
            if !echo_first {
                s.sent(T, 777, 9).unwrap();
            }
            s.put_msg(T, &echo, false).unwrap();
            s.sent(T, 777, 9).unwrap();
            let page = s.page(T, None, 10).unwrap();
            assert_eq!(page.len(), 1);
            assert_eq!(page[0].body, echo.body, "echo_first={echo_first}");
            // A later copy from history must not undo a recall.
            s.recall(T, 9).unwrap();
            s.put_msg(T, &echo, false).unwrap();
            assert_eq!(s.msg(T, 9).unwrap().unwrap().body, Body::Recalled);
        }
    }

    #[test]
    fn pages_around_a_message_and_flags() {
        let s = store();
        for i in 1..=20 {
            s.put_msg(T, &msg(i, 0, i as i64 * 10, "x"), false).unwrap();
        }
        let after: Vec<u64> = s.page_from(T, (100, 10), 5).unwrap().iter().map(|m| m.id).collect();
        assert_eq!(after, [10, 11, 12, 13, 14]);
        let before: Vec<u64> = s.page(T, Some((100, 10)), 3).unwrap().iter().map(|m| m.id).collect();
        assert_eq!(before, [7, 8, 9]);
        s.flag(T, Flag::Pinned, 1).unwrap();
        s.flag(T, Flag::Muted, 1).unwrap();
        let c = s.conv(T).unwrap().unwrap();
        assert!(c.pinned && c.muted);
    }

    #[test]
    fn open_waits_for_the_previous_owner() {
        let dir = std::env::temp_dir().join(format!("zalo-store-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.db");
        let first = Store::open(&path).unwrap();
        first.set("a", "1").unwrap();
        let p = path.clone();
        let second = std::thread::spawn(move || Store::open(&p).map(|s| s.get("a")));
        std::thread::sleep(std::time::Duration::from_millis(500));
        drop(first);
        assert_eq!(second.join().unwrap().unwrap().as_deref(), Some("1"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_message_that_was_unreadable_is_replaced() {
        let s = store();
        let mut old = msg(5, 0, 100, "");
        old.body = Body::unknown(&serde_json::json!({ "k": 0 }));
        s.put_msg(T, &old, false).unwrap();
        assert!(s.conv(T).unwrap().unwrap().preview.contains("chưa hỗ trợ"));
        s.put_msg(T, &msg(5, 0, 100, "chào"), false).unwrap();
        assert_eq!(s.msg(T, 5).unwrap().unwrap().body, Body::Text { text: "chào".into() });
        assert_eq!(s.conv(T).unwrap().unwrap().preview, "chào");
        // A readable one is never overwritten.
        s.put_msg(T, &msg(5, 0, 100, "khác"), false).unwrap();
        assert_eq!(s.msg(T, 5).unwrap().unwrap().body, Body::Text { text: "chào".into() });
    }

    #[test]
    fn phone_copy_and_live_copy_are_one_message() {
        for phone_first in [true, false] {
            let s = store();
            let (phone, live) = (msg(777, 777, 100, "x"), msg(9001, 777, 135, "x"));
            let (a, b) = if phone_first { (&phone, &live) } else { (&live, &phone) };
            assert!(s.put_msg(T, a, false).unwrap());
            assert!(!s.put_msg(T, b, false).unwrap(), "phone_first={phone_first}");
            let page = s.page(T, None, 10).unwrap();
            assert_eq!((page.len(), page[0].id), (1, 9001));
            // Saying the same thing again is a new message.
            assert!(s.put_msg(T, &msg(9002, 778, 200, "x"), false).unwrap());
            // Someone else may use the same client id.
            let mut theirs = msg(9003, 777, 210, "y");
            theirs.from = 5;
            assert!(s.put_msg(T, &theirs, false).unwrap());
            assert_eq!(s.page(T, None, 10).unwrap().len(), 3);
        }
    }

    #[test]
    fn duplicates_stored_earlier_are_cleaned_on_open() {
        let dir = std::env::temp_dir().join(format!("zalo-dups-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.db");
        let s = Store::open(&path).unwrap();
        s.put_msg(T, &msg(9001, 777, 100, "x"), false).unwrap();
        // As the earlier version did.
        s.0.execute(
            "INSERT INTO msg SELECT kind, conv, cli, cli, sender, name, ts, type, body, quote, status FROM msg",
            [],
        )
        .unwrap();
        s.put_msg(T, &msg(555, 555, 90, "only on the phone"), false).unwrap();
        for (id, sticker) in [(600, 0), (601, 22)] {
            let mut m = msg(id, id + 5, id as i64, "");
            m.msg_type = "chat.sticker".into();
            m.body = Body::Sticker { id: sticker, cate: 0, kind: 0 };
            s.put_msg(T, &m, false).unwrap();
        }
        s.0.execute_batch(
            "ALTER TABLE conv DROP COLUMN hidden; ALTER TABLE conv DROP COLUMN archived;
             ALTER TABLE conv DROP COLUMN removed; PRAGMA user_version = 0",
        )
        .unwrap();
        drop(s);
        let page = Store::open(&path).unwrap().page(T, None, 10).unwrap();
        assert_eq!(page.iter().map(|m| m.id).collect::<Vec<_>>(), [555, 9001, 600, 601]);
        assert_eq!(page[2].body, Body::Recalled);
        assert!(matches!(page[3].body, Body::Sticker { id: 22, .. }));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The lookups behind every stored message must not read the whole conversation.
    #[test]
    fn hot_lookups_use_a_narrow_index() {
        let s = store();
        let plan = |sql: &str| -> String {
            let mut q = s.0.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let n = q.parameter_count();
            let args = rusqlite::params_from_iter(std::iter::repeat_n(1, n));
            let rows = q.query_map(args, |r| r.get::<_, String>(3)).unwrap();
            rows.map(|r| r.unwrap()).collect::<Vec<_>>().join(" | ")
        };
        assert!(plan(FIND_COPY).contains("msg_cli (kind=? AND conv=? AND cli=?"), "{}", plan(FIND_COPY));
        let pending = "UPDATE msg SET id = 1 WHERE kind = ? AND conv = ? AND cli = ? AND id = 0";
        assert!(plan(pending).contains("msg_cli (kind=? AND conv=? AND cli=?"), "{}", plan(pending));
        let page = format!(
            "SELECT {MSG_COLS} FROM msg WHERE kind = ? AND conv = ? AND (ts, id) < (?, ?) ORDER BY ts DESC, id DESC LIMIT ?"
        );
        assert!(plan(&page).contains("msg_ts") && !plan(&page).contains("TEMP B-TREE"), "{}", plan(&page));
        let last = &last_incoming_sql();
        assert!(plan(last).contains("msg_ts") && !plan(last).contains("TEMP B-TREE"), "{}", plan(last));
        let by_id = &by_id_sql();
        assert!(plan(by_id).contains("msg_id (kind=? AND conv=? AND id=?"), "{}", plan(by_id));
        assert!(!plan(RECEIPT).contains("SCAN msg"), "{}", plan(RECEIPT));
        let sending = "UPDATE msg SET status = 4 WHERE status = 0";
        assert!(plan(sending).contains("msg_sending"), "{}", plan(sending));
    }

    #[test]
    fn failed_send_is_kept_and_discardable() {
        let s = store();
        let mut p = msg(0, 5, 1, "x");
        p.status = Status::Sending;
        s.put_msg(T, &p, false).unwrap();
        s.sent(T, 5, 0).unwrap();
        assert_eq!(s.page(T, None, 9).unwrap()[0].status, Status::Failed);
        s.discard(T, 5).unwrap();
        assert!(s.page(T, None, 9).unwrap().is_empty());
    }

    #[test]
    fn receipts_only_move_forward_and_only_ours() {
        let s = store();
        let mut mine = msg(10, 0, 1, "m");
        mine.from = 1;
        s.put_msg(T, &mine, false).unwrap();
        s.put_msg(T, &msg(9, 0, 1, "theirs"), false).unwrap();
        s.receipt(T, 1, 10, Status::Seen).unwrap();
        s.receipt(T, 1, 10, Status::Delivered).unwrap();
        assert_eq!(s.msg(T, 10).unwrap().unwrap().status, Status::Seen);
        assert_eq!(s.msg(T, 9).unwrap().unwrap().status, Status::Sent);
    }

    #[test]
    fn recall_react_search() {
        let s = store();
        s.put_msg(T, &msg(1, 0, 1, "giảm 50% hôm nay"), false).unwrap();
        s.put_msg(T, &msg(2, 0, 2, "50 nghìn"), false).unwrap();
        assert_eq!(s.search("50%", 10).unwrap().len(), 1);
        assert_eq!(s.search("50", 10).unwrap()[0].1.id, 2);
        s.react(T, 1, 7, "/-heart").unwrap();
        s.react(T, 1, 7, ":>").unwrap();
        assert_eq!(s.msg(T, 1).unwrap().unwrap().reacts, [(7, ":>".to_string())]);
        s.react(T, 1, 7, "").unwrap();
        assert!(s.msg(T, 1).unwrap().unwrap().reacts.is_empty());
        s.recall(T, 2).unwrap();
        assert_eq!(s.msg(T, 2).unwrap().unwrap().body, Body::Recalled);
        assert_eq!(s.conv(T).unwrap().unwrap().preview, Body::Recalled.preview());
    }

    #[test]
    fn contacts_replace_membership_but_keep_names() {
        let s = store();
        let c = |id, name: &str| Contact { id, name: name.into(), is_friend: true, ..Default::default() };
        s.set_contacts(Kind::User, &[c(1, "A"), c(2, "B")]).unwrap();
        s.set_contacts(Kind::User, &[c(2, "B2")]).unwrap();
        assert_eq!(s.contacts(Kind::User).unwrap().len(), 1);
        assert_eq!(s.contact(Thread { kind: Kind::User, id: 1 }).unwrap().unwrap().name, "A");
        s.set_flags(Flag::Pinned, &[(T, 1)]).unwrap();
        s.set_flags(Flag::Pinned, &[]).unwrap();
        assert!(!s.conv(T).unwrap().unwrap().pinned);
    }
}
