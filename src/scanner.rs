//! Background indexer: walks a source with a pool of threads and upserts files into SQLite.
//!
//! `std::fs::read_dir` on Windows returns size/mtime straight from `FindNextFileW`, so the
//! walk never opens individual files — this matters a lot over SMB.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, Sender, unbounded};
use rusqlite::{Connection, params};

use crate::db;

pub enum ScanMsg {
    Progress { source: i64, files: u64 },
    Done { source: i64, files: u64, error: Option<String> },
}

pub struct Job {
    pub source: i64,
    pub path: String,
}

const SKIP_DIRS: [&str; 6] = [
    "$RECYCLE.BIN",
    "System Volume Information",
    ".git",
    "node_modules",
    "__pycache__",
    ".Trash-1000",
];

struct FileInfo {
    path: String,
    name: String,
    ext: String,
    size: u64,
    mtime: i64,
}

pub fn spawn(db_path: PathBuf, ctx: egui::Context, out: Sender<ScanMsg>) -> Sender<Job> {
    let (tx, rx) = unbounded::<Job>();
    thread::Builder::new()
        .name("scanner".into())
        .spawn(move || {
            let mut conn = match db::open(&db_path) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("scanner: cannot open db: {e}");
                    return;
                }
            };
            while let Ok(job) = rx.recv() {
                let res = scan(&mut conn, &job, &out, &ctx);
                let (files, error) = match res {
                    Ok(n) => (n, None),
                    Err(e) => (0, Some(e)),
                };
                let _ = out.send(ScanMsg::Done { source: job.source, files, error });
                ctx.request_repaint();
            }
        })
        .expect("spawn scanner");
    tx
}

fn now_millis() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn scan(conn: &mut Connection, job: &Job, out: &Sender<ScanMsg>, ctx: &egui::Context) -> Result<u64, String> {
    let root = PathBuf::from(&job.path);
    match std::fs::metadata(&root) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Err("not a folder".into()),
        // Offline share or unplugged drive: keep the index untouched.
        Err(e) => return Err(format!("unreachable: {e}")),
    }

    let network = job.path.starts_with("\\\\");
    let threads = if network { 24 } else { 8 };
    let (files_rx, failed_dirs) = walk(root, threads);

    // What the index already knows about this source. Files whose path, size and mtime are
    // unchanged need no write at all, so a rescan of an unchanged library touches nothing on disk.
    let known = load_known(conn, job.source).map_err(|e| e.to_string())?;
    let mut seen_ids: HashSet<i64> = HashSet::with_capacity(known.len());

    let seen = now_millis();
    let mut count: u64 = 0;
    let mut batch: Vec<FileInfo> = Vec::with_capacity(4096);
    let mut last_report = std::time::Instant::now();

    let flush = |conn: &mut Connection, batch: &mut Vec<FileInfo>, seen_ids: &mut HashSet<i64>| -> Result<(), String> {
        if batch.is_empty() {
            return Ok(());
        }
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        {
            let mut st = tx
                .prepare_cached(
                    "INSERT INTO files(source_id, path, name, ext, size, mtime, seen, missing)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0)
                     ON CONFLICT(path) DO UPDATE SET
                        source_id = excluded.source_id, name = excluded.name, ext = excluded.ext,
                        size = excluded.size, mtime = excluded.mtime, seen = excluded.seen, missing = 0
                     RETURNING id",
                )
                .map_err(|e| e.to_string())?;
            for f in batch.drain(..) {
                let id: i64 = st
                    .query_row(params![job.source, f.path, f.name, f.ext, f.size as i64, f.mtime, seen], |r| r.get(0))
                    .map_err(|e| e.to_string())?;
                seen_ids.insert(id);
            }
        }
        tx.commit().map_err(|e| e.to_string())
    };

    for chunk in files_rx {
        count += chunk.len() as u64;
        for f in chunk {
            match known.get(&f.path) {
                Some(k) if k.size == f.size as i64 && k.mtime == f.mtime => {
                    seen_ids.insert(k.id);
                }
                _ => batch.push(f),
            }
        }
        if batch.len() >= 4000 {
            flush(conn, &mut batch, &mut seen_ids)?;
        }
        if last_report.elapsed() > Duration::from_millis(250) {
            let _ = out.send(ScanMsg::Progress { source: job.source, files: count });
            ctx.request_repaint();
            last_report = std::time::Instant::now();
        }
    }
    flush(conn, &mut batch, &mut seen_ids)?;

    let failed: Vec<String> = std::mem::take(&mut *failed_dirs.lock().unwrap());
    // Known files not found this time, except under folders that failed to list (a flaky share
    // must not wipe tags).
    let failed_prefixes: Vec<String> = failed.iter().map(|d| format!("{}\\", d.to_lowercase())).collect();
    let gone: Vec<i64> = known
        .iter()
        .filter(|(path, k)| !seen_ids.contains(&k.id) && !under_any(path, &failed_prefixes))
        .map(|(_, k)| k.id)
        .collect();
    finish(conn, &gone).map_err(|e| e.to_string())?;
    Ok(count)
}

struct Known {
    id: i64,
    size: i64,
    mtime: i64,
}

/// Present (not missing) files of a source, keyed by their exact path.
fn load_known(conn: &Connection, source: i64) -> rusqlite::Result<HashMap<String, Known>> {
    let mut st = conn.prepare("SELECT id, path, size, mtime FROM files WHERE source_id = ?1 AND missing = 0")?;
    let mut rows = st.query([source])?;
    let mut out = HashMap::new();
    while let Some(r) = rows.next()? {
        out.insert(r.get(1)?, Known { id: r.get(0)?, size: r.get(2)?, mtime: r.get(3)? });
    }
    Ok(out)
}

fn under_any(path: &str, prefixes_lc: &[String]) -> bool {
    if prefixes_lc.is_empty() {
        return false;
    }
    let p = path.to_lowercase();
    prefixes_lc.iter().any(|d| p.starts_with(d.as_str()))
}

/// Marks `gone` files as missing, re-links tags of moved/renamed files and drops untagged
/// missing rows.
fn finish(conn: &mut Connection, gone: &[i64]) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    {
        let mut st = tx.prepare("UPDATE files SET missing = 1 WHERE id = ?1")?;
        for id in gone {
            st.execute([id])?;
        }
    }
    // A missing tagged file with an identical twin (same name, size, mtime) was moved: carry tags over.
    tx.execute_batch(
        "INSERT OR IGNORE INTO file_tags(file_id, tag_id)
            SELECT n.id, ft.tag_id FROM file_tags ft
            JOIN files o ON o.id = ft.file_id AND o.missing = 1
            JOIN files n ON n.name = o.name AND n.size = o.size AND n.mtime = o.mtime
                        AND n.missing = 0 AND n.id <> o.id;
         DELETE FROM files WHERE missing = 1 AND id IN (
            SELECT o.id FROM files o JOIN files n
              ON n.name = o.name AND n.size = o.size AND n.mtime = o.mtime AND n.missing = 0 AND n.id <> o.id
            WHERE o.missing = 1);
         DELETE FROM files WHERE missing = 1 AND id NOT IN (SELECT file_id FROM file_tags);",
    )?;
    tx.commit()
}

type FailedDirs = Arc<std::sync::Mutex<Vec<String>>>;

/// Parallel directory walk. Returns a channel of file batches (closed when the walk ends).
fn walk(root: PathBuf, threads: usize) -> (Receiver<Vec<FileInfo>>, FailedDirs) {
    let (dir_tx, dir_rx) = unbounded::<PathBuf>();
    let (file_tx, file_rx) = unbounded::<Vec<FileInfo>>();
    let pending = Arc::new(AtomicUsize::new(1));
    let failed: FailedDirs = Arc::default();
    let _visited = Arc::new(AtomicU64::new(0));
    dir_tx.send(root).unwrap();

    for i in 0..threads {
        let dir_tx = dir_tx.clone();
        let dir_rx = dir_rx.clone();
        let file_tx = file_tx.clone();
        let pending = pending.clone();
        let failed = failed.clone();
        thread::Builder::new()
            .name(format!("walk-{i}"))
            .spawn(move || {
                loop {
                    let dir = match dir_rx.recv_timeout(Duration::from_millis(20)) {
                        Ok(d) => d,
                        Err(_) => {
                            if pending.load(Ordering::Acquire) == 0 {
                                break;
                            }
                            continue;
                        }
                    };
                    let files = read_one(&dir, &dir_tx, &pending, &failed);
                    if !files.is_empty() {
                        let _ = file_tx.send(files);
                    }
                    pending.fetch_sub(1, Ordering::AcqRel);
                }
            })
            .expect("spawn walker");
    }
    (file_rx, failed)
}

fn read_one(dir: &Path, dir_tx: &Sender<PathBuf>, pending: &AtomicUsize, failed: &FailedDirs) -> Vec<FileInfo> {
    let mut out = Vec::new();
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(_) => {
            failed.lock().unwrap().push(dir.to_string_lossy().into_owned());
            return out;
        }
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        if ft.is_dir() {
            if SKIP_DIRS.iter().any(|s| s.eq_ignore_ascii_case(&name)) {
                continue;
            }
            pending.fetch_add(1, Ordering::AcqRel);
            let _ = dir_tx.send(entry.path());
        } else if ft.is_file() {
            let Ok(meta) = entry.metadata() else { continue };
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let ext = match name.rfind('.') {
                Some(i) if i > 0 => name[i + 1..].to_lowercase(),
                _ => String::new(),
            };
            out.push(FileInfo {
                path: entry.path().to_string_lossy().into_owned(),
                name,
                ext,
                size: meta.len(),
                mtime,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tagex-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn run(conn: &mut Connection, source: i64, path: &Path) -> u64 {
        let (tx, _rx) = unbounded();
        let job = Job { source, path: path.to_string_lossy().into_owned() };
        scan(conn, &job, &tx, &egui::Context::default()).unwrap()
    }

    fn live_paths(conn: &Connection) -> Vec<String> {
        let mut v: Vec<String> = db::load_snapshot(conn, 0).unwrap().files.into_iter().map(|f| f.path).collect();
        v.sort();
        v
    }

    #[test]
    fn rescan_tracks_changes_and_keeps_tags_of_moved_files() {
        let root = temp_dir("rescan");
        let lib = root.join("lib");
        std::fs::create_dir_all(lib.join("sub")).unwrap();
        std::fs::write(lib.join("a.txt"), b"aaa").unwrap();
        std::fs::write(lib.join("sub").join("b.jpg"), b"bb").unwrap();
        std::fs::write(lib.join("c.rs"), b"c").unwrap();
        let mut conn = db::open(&root.join("t.db")).unwrap();
        let src = db::add_source(&conn, &lib.to_string_lossy()).unwrap();

        assert_eq!(run(&mut conn, src, &lib), 3);
        assert_eq!(live_paths(&conn).len(), 3);
        // Unchanged rescan keeps the same rows.
        let ids_before: Vec<i64> = db::load_snapshot(&conn, 0).unwrap().files.iter().map(|f| f.id).collect();
        assert_eq!(run(&mut conn, src, &lib), 3);
        let ids_after: Vec<i64> = db::load_snapshot(&conn, 0).unwrap().files.iter().map(|f| f.id).collect();
        assert_eq!(ids_before, ids_after);

        // Tag b.jpg, then move it; delete untagged c.rs; modify a.txt.
        let snap = db::load_snapshot(&conn, 0).unwrap();
        let b = snap.files.iter().find(|f| f.name == "b.jpg").unwrap().id;
        let tag = db::create_tag(&conn, "t", 0).unwrap();
        db::tag_files(&mut conn, tag, &[b], true).unwrap();
        std::fs::rename(lib.join("sub").join("b.jpg"), lib.join("b.jpg")).unwrap();
        std::fs::remove_file(lib.join("c.rs")).unwrap();
        std::fs::write(lib.join("a.txt"), b"aaaaaa").unwrap();

        assert_eq!(run(&mut conn, src, &lib), 2);
        let snap = db::load_snapshot(&conn, 0).unwrap();
        assert_eq!(snap.files.len(), 2);
        let moved = snap.files.iter().find(|f| f.name == "b.jpg").unwrap();
        assert!(moved.path.ends_with("lib\\b.jpg"), "{}", moved.path);
        assert_eq!(moved.tags, vec![tag]);
        assert_eq!(snap.files.iter().find(|f| f.name == "a.txt").unwrap().size, 6);
        // The old row of the moved file is gone, not just hidden.
        let rows: i64 = conn.query_row("SELECT COUNT(*) FROM files", [], |r| r.get(0)).unwrap();
        assert_eq!(rows, 2);

        // A case-only rename updates the same row (paths are case-insensitive) and keeps its tags.
        std::fs::rename(lib.join("b.jpg"), lib.join("B.jpg")).unwrap();
        assert_eq!(run(&mut conn, src, &lib), 2);
        let snap = db::load_snapshot(&conn, 0).unwrap();
        let renamed = snap.files.iter().find(|f| f.name == "B.jpg").expect("renamed row");
        assert_eq!((renamed.id, renamed.tags.clone()), (moved.id, vec![tag]));
        assert_eq!(snap.files.len(), 2);

        drop(conn);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Timing of a first scan and an unchanged rescan of `TAGEX_BENCH_DIR`.
    /// `cargo test --release scan_bench -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn scan_bench() {
        let dir = PathBuf::from(std::env::var("TAGEX_BENCH_DIR").expect("set TAGEX_BENCH_DIR"));
        let root = temp_dir("bench");
        let db_path = root.join("t.db");
        let mut conn = db::open(&db_path).unwrap();
        let src = db::add_source(&conn, &dir.to_string_lossy()).unwrap();
        for label in ["first scan", "rescan", "rescan"] {
            let t = Instant::now();
            let n = run(&mut conn, src, &dir);
            let wal = std::fs::metadata(root.join("t.db-wal")).map(|m| m.len()).unwrap_or(0);
            eprintln!("{label}: {n} files in {:?} (wal {} KiB)", t.elapsed(), wal / 1024);
        }
        let t = Instant::now();
        let (rx, _) = walk(dir.clone(), 8);
        let n: usize = rx.iter().map(|c| c.len()).sum();
        eprintln!("walk only: {n} files in {:?}", t.elapsed());
        let t = Instant::now();
        let snap = db::load_snapshot(&conn, 0).unwrap();
        eprintln!("load_snapshot: {} files in {:?}", snap.files.len(), t.elapsed());
        drop(conn);
        let _ = std::fs::remove_dir_all(&root);
    }
}
