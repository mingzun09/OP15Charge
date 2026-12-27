// ============================================================================
//  journal.rs —— 持久化还原日志（绑定 boot_id，支持 0444 oplus-votable 还原）
// ============================================================================
use crate::state::{st, JournalEntry};
use crate::util::*;

const HEADER: &str = "#op15charge-journal v1";

fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\n', "\\n").replace('\t', "\\t")
}

fn unesc(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(o) => out.push(o),
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn persist() -> bool {
    let p = st().p.journal.clone();
    if st().journal.is_empty() {
        let _ = std::fs::remove_file(&p);
        return true;
    }
    let mut s = format!("{} boot={}\n", HEADER, boot_id());
    for e in st().journal.iter() {
        s.push_str(&format!("{}\t{}\n", e.path, esc(&e.orig)));
    }
    write_atomic(&p, s.as_bytes(), false)
}

fn parse(text: &str) -> Vec<JournalEntry> {
    let mut v = Vec::new();
    for line in text.lines() {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if let Some((path, orig)) = line.split_once('\t') {
            if path.starts_with('/') && !path.contains("..") {
                v.push(JournalEntry { path: path.to_string(), orig: unesc(orig) });
            }
        }
    }
    v
}

/// 逆序安全回放：若某 votable 的 force_active=0 还原失败，跳过对应的 force_val=0 写入，
/// 并将失败项保留在磁盘日志中供后续重试，绝不静默丢弃。
fn replay_entries(entries: &[JournalEntry], tag: &str) -> Vec<JournalEntry> {
    let mut failed_vot_dirs: Vec<String> = Vec::new();
    let mut remain_rev: Vec<JournalEntry> = Vec::new();
    for e in entries.iter().rev() {
        if let Some(dir) = e.path.strip_suffix("/force_val") {
            if failed_vot_dirs.iter().any(|d| d == dir) {
                logmsg(&format!("journal: 跳过写 {}<-{}（对应 force_active 还原失败）", e.path, e.orig));
                remain_rev.push(e.clone());
                continue;
            }
        }
        if !crate::cvchg::write_node_chmod(&e.path, &e.orig, false) && exists(&e.path) {
            if let Some(dir) = e.path.strip_suffix("/force_active") {
                failed_vot_dirs.push(dir.to_string());
            }
            logmsg(&format!("journal: {}失败 {} <- {}", tag, e.path, e.orig));
            remain_rev.push(e.clone());
        }
    }
    remain_rev.reverse();
    remain_rev
}

pub fn replay_leftover() -> usize {
    let p = st().p.journal.clone();
    let text = match std::fs::read_to_string(&p) {
        Ok(t) => t,
        Err(_) => return 0,
    };
    let cur_boot = boot_id();
    let header_boot = text.lines().next().and_then(|l| l.split("boot=").nth(1)).unwrap_or("").trim().to_string();
    if cur_boot.is_empty() || header_boot != cur_boot {
        let _ = std::fs::remove_file(&p);
        logmsg("journal: 丢弃上一次开机遗留的还原日志（重启后节点已是默认值）");
        return 0;
    }
    let entries = parse(&text);
    let n = entries.len();
    let remain = replay_entries(&entries, "回放还原");
    let failed = remain.len();
    if remain.is_empty() {
        let _ = std::fs::remove_file(&p);
    } else {
        let mut s = format!("{} boot={}\n", HEADER, cur_boot);
        for e in &remain {
            s.push_str(&format!("{}\t{}\n", e.path, esc(&e.orig)));
        }
        let _ = write_atomic(&p, s.as_bytes(), false);
    }
    if n > 0 {
        logmsg(&format!("journal: 回放上次遗留的 {} 项修改（成功 {} / 失败 {}）", n, n - failed, failed));
    }
    n - failed
}

pub fn has(path: &str) -> bool {
    st().journal.iter().any(|e| e.path == path)
}

pub fn orig_of(path: &str) -> Option<String> {
    st().journal.iter().find(|e| e.path == path).map(|e| e.orig.clone())
}

pub fn record(path: &str, orig: &str) -> bool {
    if has(path) {
        return true;
    }
    st().journal.push(JournalEntry { path: path.to_string(), orig: orig.to_string() });
    if !persist() {
        st().journal.pop();
        logmsg(&format!("journal: 持久化失败，放弃修改 {}", path));
        return false;
    }
    true
}

pub fn drop_where<F: Fn(&str) -> bool>(pred: F) -> usize {
    let before = st().journal.len();
    st().journal.retain(|e| !pred(&e.path));
    let removed = before - st().journal.len();
    if removed > 0 {
        persist();
    }
    removed
}

pub fn restore_where<F: Fn(&str) -> bool>(pred: F) -> usize {
    let mut keep = Vec::new();
    let mut todo = Vec::new();
    for e in st().journal.drain(..) {
        if pred(&e.path) {
            todo.push(e);
        } else {
            keep.push(e);
        }
    }
    let total = todo.len();
    let failed = replay_entries(&todo, "还原");
    let ok = total - failed.len();
    keep.extend(failed);
    st().journal = keep;
    if total > 0 {
        persist();
    }
    ok
}

pub fn restore_all() -> usize {
    restore_where(|_| true)
}
