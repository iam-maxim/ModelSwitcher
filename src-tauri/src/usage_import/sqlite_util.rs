//! 只读 SQLite 辅助工具：统一供 OpenCode / MiMo Code / ZCode 使用。

use rusqlite::{Connection, OpenFlags};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// 以严格只读模式打开 SQLite 数据库（绝不修改目标库 journal mode 或写文件）。
pub fn open_readonly_sqlite(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.execute_batch("PRAGMA query_only = ON; PRAGMA busy_timeout = 3000;")?;
    Ok(conn)
}

/// 返回 SQLite DB 文件与其 `-wal` 侧车文件的联合指纹 `(max_mtime_ms, total_size)`。
pub fn wal_combined_fingerprint(db_path: &Path) -> Option<(i64, i64)> {
    let (mut max_mtime, mut total_size) = crate::usage_import::jsonl::path_mtime_size(db_path)?;
    let mut wal_os = db_path.as_os_str().to_os_string();
    wal_os.push("-wal");
    let wal_path = PathBuf::from(wal_os);
    if let Some((wal_mtime, wal_size)) = crate::usage_import::jsonl::path_mtime_size(&wal_path) {
        if wal_mtime > max_mtime {
            max_mtime = wal_mtime;
        }
        total_size = total_size.saturating_add(wal_size);
    }
    Some((max_mtime, total_size))
}

/// 检查指定表是否存在于 `sqlite_master` 中。
pub fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1 LIMIT 1",
        rusqlite::params![name],
        |_| Ok(()),
    )
    .is_ok()
}

/// 读取指定表的全部列名（小写集合），用于跨版本 schema 防御性探测。
pub fn table_columns(conn: &Connection, table: &str) -> HashSet<String> {
    let mut cols = HashSet::new();
    let sql = format!("PRAGMA table_info(\"{}\")", table.replace('"', ""));
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return cols;
    };
    let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(1)) else {
        return cols;
    };
    for name in rows.flatten() {
        cols.insert(name.to_ascii_lowercase());
    }
    cols
}
