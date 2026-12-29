//! Append-only, hash-chained record of what was proposed and what was done.
//!
//! One JSON object per line. Each line carries the hash of the line before it,
//! so an edited or removed line is detected by `verify`.
//!
//! ponytail: a local file with no locking; one writer at a time. A replicated
//! event log is the upgrade when there is more than one controller.

use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Serialize, Deserialize)]
struct Line {
    seq: u64,
    /// Unix seconds.
    ts: u64,
    prev: String,
    entry: serde_json::Value,
    hash: String,
}

fn hash(seq: u64, ts: u64, prev: &str, entry: &serde_json::Value) -> String {
    use std::fmt::Write as _;
    let digest = Sha256::digest(format!("{seq}\n{ts}\n{prev}\n{entry}"));
    digest.iter().fold(String::new(), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    })
}

fn read(path: &Path) -> Result<Vec<Line>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    std::fs::read_to_string(path)
        .with_context(|| format!("cannot read {}", path.display()))?
        .lines()
        .enumerate()
        .map(|(i, l)| {
            serde_json::from_str(l)
                .with_context(|| format!("line {} is not a journal entry", i + 1))
        })
        .collect()
}

/// Check the whole chain. Returns the number of entries.
///
/// # Errors
/// When a line is missing, reordered or edited.
pub fn verify(path: &Path) -> Result<usize> {
    let lines = read(path)?;
    let mut prev = String::new();
    for (i, l) in lines.iter().enumerate() {
        if l.seq != i as u64 || l.prev != prev || l.hash != hash(l.seq, l.ts, &l.prev, &l.entry) {
            bail!("journal is broken at entry {i}");
        }
        prev.clone_from(&l.hash);
    }
    Ok(lines.len())
}

/// Append one entry. The existing chain is verified first: a broken journal is
/// never extended.
///
/// # Errors
/// When the journal is broken or cannot be written.
pub fn append(path: &Path, entry: &impl Serialize) -> Result<()> {
    let seq = verify(path)? as u64;
    let prev = read(path)?.pop().map(|l| l.hash).unwrap_or_default();
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let entry = serde_json::to_value(entry)?;
    let line = Line {
        hash: hash(seq, ts, &prev, &entry),
        seq,
        ts,
        prev,
        entry,
    };
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    writeln!(file, "{}", serde_json::to_string(&line)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> std::path::PathBuf {
        let p =
            std::env::temp_dir().join(format!("tokengrid-journal-{name}-{}", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    #[test]
    fn appends_chain_and_verify() {
        let p = temp("ok");
        append(&p, &serde_json::json!({"event": "proposed"})).unwrap();
        append(&p, &serde_json::json!({"event": "applied"})).unwrap();
        assert_eq!(verify(&p).unwrap(), 2);
    }

    #[test]
    fn an_edited_entry_is_detected_and_blocks_further_writes() {
        let p = temp("edited");
        append(&p, &serde_json::json!({"to": 0})).unwrap();
        append(&p, &serde_json::json!({"to": 1})).unwrap();
        let body = std::fs::read_to_string(&p)
            .unwrap()
            .replacen("\"to\":0", "\"to\":9", 1);
        std::fs::write(&p, body).unwrap();
        assert!(verify(&p).is_err());
        assert!(append(&p, &serde_json::json!({})).is_err());
    }

    #[test]
    fn a_removed_entry_is_detected() {
        let p = temp("removed");
        for i in 0..3 {
            append(&p, &serde_json::json!({"i": i})).unwrap();
        }
        let body = std::fs::read_to_string(&p).unwrap();
        let kept: Vec<&str> = body
            .lines()
            .enumerate()
            .filter(|(i, _)| *i != 1)
            .map(|(_, l)| l)
            .collect();
        std::fs::write(&p, kept.join("\n") + "\n").unwrap();
        assert!(verify(&p).is_err());
    }
}
