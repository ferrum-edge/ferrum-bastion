//! Small shared helpers: hashing, canonical serialization, UTC time, file writes.

use crate::error::{BastionError, Result};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Rebuild a JSON value with every object's keys in sorted order (independent of the
/// `serde_json` map implementation).
pub fn sorted(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for k in keys {
                if let Some(inner) = m.get(k) {
                    out.insert(k.clone(), sorted(inner));
                }
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

/// Canonical compact JSON (sorted keys), used for digests.
pub fn canonical_json(v: &Value) -> String {
    serde_json::to_string(&sorted(v)).unwrap_or_default()
}

/// Pretty JSON with sorted keys and a trailing newline (files written to disk).
pub fn pretty_json(v: &Value) -> String {
    let mut s = serde_json::to_string_pretty(&sorted(v)).unwrap_or_default();
    s.push('\n');
    s
}

/// YAML with sorted keys; strings that YAML 1.1 reads as another type are quoted.
pub fn to_yaml(v: &Value) -> Result<String> {
    crate::yaml::to_string(&sorted(v))
        .map_err(|e| BastionError::failure("BST-9002", format!("cannot serialize YAML: {e}")))
}

/// Parse YAML text into a JSON value.
pub fn parse_yaml(text: &str, what: &str) -> Result<Value> {
    let v: Value = serde_norway::from_str(text)
        .map_err(|e| BastionError::usage("BST-1003", format!("{what} is not valid YAML: {e}")))?;
    Ok(v)
}

/// Recursive merge: maps merge, everything else (arrays, scalars) replaces.
/// `atomic` reports JSON pointers (of `base`) whose values replace as a unit.
pub fn deep_merge(base: &mut Value, overlay: &Value, path: &str, atomic: &dyn Fn(&str) -> bool) {
    match (base, overlay) {
        (Value::Object(b), Value::Object(o)) if !atomic(path) => {
            for (k, ov) in o {
                let child = format!("{path}/{}", escape_pointer(k));
                match b.get_mut(k) {
                    Some(bv) => deep_merge(bv, ov, &child, atomic),
                    None => {
                        b.insert(k.clone(), ov.clone());
                    }
                }
            }
        }
        (b, o) => *b = o.clone(),
    }
}

pub fn escape_pointer(s: &str) -> String {
    s.replace('~', "~0").replace('/', "~1")
}

// ---------------------------------------------------------------------------------------
// Time (UTC only; Bastion never writes local time).
// ---------------------------------------------------------------------------------------

/// Broken-down UTC time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Utc {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub micros: u32,
    /// 0 = Monday .. 6 = Sunday
    pub weekday: u32,
    pub epoch_seconds: i64,
}

impl Utc {
    pub fn from_system(t: SystemTime) -> Utc {
        let d = t.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO);
        Self::from_epoch(d.as_secs() as i64, d.subsec_micros())
    }

    pub fn now() -> Utc {
        Self::from_system(SystemTime::now())
    }

    pub fn from_epoch(secs: i64, micros: u32) -> Utc {
        let days = secs.div_euclid(86_400);
        let rem = secs.rem_euclid(86_400);
        let (year, month, day) = civil_from_days(days);
        // 1970-01-01 was a Thursday (weekday 3 with Monday = 0).
        let weekday = (days + 3).rem_euclid(7) as u32;
        Utc {
            year,
            month,
            day,
            hour: (rem / 3600) as u32,
            minute: ((rem % 3600) / 60) as u32,
            second: (rem % 60) as u32,
            micros,
            weekday,
            epoch_seconds: secs,
        }
    }

    /// RFC 3339 with second precision, e.g. `2026-12-06T18:00:00Z`.
    pub fn rfc3339(&self) -> String {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }

    /// Kubernetes MicroTime, e.g. `2026-12-06T18:00:00.000000Z`.
    pub fn micro_time(&self) -> String {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:06}Z",
            self.year, self.month, self.day, self.hour, self.minute, self.second, self.micros
        )
    }

    /// Compact form usable in file names, e.g. `20261206T180000Z`.
    pub fn compact(&self) -> String {
        format!(
            "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

/// Days since 1970-01-01 to (year, month, day) — Howard Hinnant's algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Parse `YYYY-MM-DDTHH:MM:SS[.ffffff]Z` into epoch seconds.
pub fn parse_rfc3339(s: &str) -> Option<i64> {
    let s = s.trim().strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let mut dp = date.split('-');
    let y: i64 = dp.next()?.parse().ok()?;
    let mo: i64 = dp.next()?.parse().ok()?;
    let d: i64 = dp.next()?.parse().ok()?;
    let time = time.split('.').next()?;
    let mut tp = time.split(':');
    let h: i64 = tp.next()?.parse().ok()?;
    let mi: i64 = tp.next()?.parse().ok()?;
    let se: i64 = tp.next()?.parse().ok()?;
    // days_from_civil
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + mi * 60 + se)
}

// ---------------------------------------------------------------------------------------
// Randomness
// ---------------------------------------------------------------------------------------

const ALPHANUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

/// Random alphanumeric string from the OS CSPRNG (rejection sampling, no modulo bias).
pub fn random_alphanumeric(len: usize) -> Result<String> {
    let mut out = String::with_capacity(len);
    let mut buf = [0u8; 64];
    while out.len() < len {
        getrandom::fill(&mut buf).map_err(|e| {
            BastionError::failure(
                "BST-9003",
                format!("OS random number generator failed: {e}"),
            )
        })?;
        for b in buf {
            // 62 * 4 = 248: accept bytes < 248 for a uniform distribution.
            if b < 248 {
                if let Some(c) = ALPHANUM.get((b % 62) as usize) {
                    out.push(*c as char);
                }
                if out.len() == len {
                    break;
                }
            }
        }
    }
    Ok(out)
}

/// Random lowercase hex identifier (run IDs).
pub fn random_hex(bytes: usize) -> Result<String> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|e| {
        BastionError::failure(
            "BST-9003",
            format!("OS random number generator failed: {e}"),
        )
    })?;
    Ok(hex::encode(buf))
}

// ---------------------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------------------

/// Write a file atomically (temp file + rename) creating parent directories.
pub fn write_atomic(path: &Path, data: &[u8], mode: Option<u32>) -> Result<()> {
    let parent = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    fs::create_dir_all(&parent).map_err(|e| BastionError::io(parent.display(), e))?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    // A temp name of its own per call (process id plus a per-process sequence number), created
    // exclusively: targets of one wave write concurrently from threads of one process, possibly
    // into the same directory.
    let (tmp, mut f) = {
        let mut attempt = 0u32;
        loop {
            let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let tmp = parent.join(format!(".{name}.tmp-{}-{seq}", std::process::id()));
            match open_new_with_mode(&tmp, mode) {
                Ok(f) => break (tmp, f),
                // A leftover of a crashed process that had the same id: take the next name.
                Err(_) if tmp.exists() && attempt < 16 => attempt += 1,
                Err(e) => return Err(e),
            }
        }
    };
    let written = f
        .write_all(data)
        .and_then(|()| f.sync_all())
        .map_err(|e| BastionError::io(tmp.display(), e));
    drop(f);
    if let Err(e) = written
        .and_then(|()| fs::rename(&tmp, path).map_err(|e| BastionError::io(path.display(), e)))
    {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// [`write_atomic`], unless `path` already is that file ([`is_file_with`]). Returns whether it
/// was written.
pub fn write_if_changed(path: &Path, data: &[u8], mode: u32) -> Result<bool> {
    if is_file_with(path, data, mode) {
        return Ok(false);
    }
    write_atomic(path, data, Some(mode)).map(|()| true)
}

/// Whether `path` is what [`write_atomic`] would leave there: a regular file (symlinks are not
/// followed) with exactly this content and mode, owned by the current user and without another
/// link, through which it could be changed. What cannot be read is not.
pub fn is_file_with(path: &Path, data: &[u8], mode: u32) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|m| m.is_file() && m.len() == data.len() as u64 && is_own(&m, mode))
        && fs::read(path).is_ok_and(|b| b == data)
}

#[cfg(unix)]
fn is_own(m: &fs::Metadata, mode: u32) -> bool {
    is_own_of(m, mode, rustix::process::geteuid().as_raw())
}

#[cfg(unix)]
fn is_own_of(m: &fs::Metadata, mode: u32, user: u32) -> bool {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    m.permissions().mode() & 0o7777 == mode && m.uid() == user && m.nlink() == 1
}

#[cfg(not(unix))]
fn is_own(_m: &fs::Metadata, _mode: u32) -> bool {
    // Neither owner nor links can be told: write the file anew.
    false
}

/// Sequence number of [`write_atomic`]'s temp files within this process.
static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(unix)]
fn open_new_with_mode(path: &Path, mode: Option<u32>) -> Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut o = fs::OpenOptions::new();
    o.write(true).create_new(true);
    if let Some(m) = mode {
        o.mode(m);
    }
    let f = o
        .open(path)
        .map_err(|e| BastionError::io(path.display(), e))?;
    if let Some(m) = mode {
        set_mode(path, m)?;
    }
    Ok(f)
}

#[cfg(not(unix))]
fn open_new_with_mode(path: &Path, _mode: Option<u32>) -> Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| BastionError::io(path.display(), e))
}

#[cfg(unix)]
pub fn set_mode(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(|e| BastionError::io(path.display(), e))
}

#[cfg(not(unix))]
pub fn set_mode(_path: &Path, _mode: u32) -> Result<()> {
    Ok(())
}

/// Create a directory (and parents) if it does not exist. An existing directory keeps its mode, and
/// a new one gets the process's default (umask): for directories the operator chooses or may have
/// restricted, such as the stack's own directory and the render output.
pub fn create_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).map_err(|e| BastionError::io(path.display(), e))
}

/// Create a directory (and parents) and force its mode, also on an existing one. Only for the state
/// directory and what is below it, which must stay private to its owner; elsewhere use
/// [`create_dir`].
pub fn create_dir_mode(path: &Path, mode: u32) -> Result<()> {
    fs::create_dir_all(path).map_err(|e| BastionError::io(path.display(), e))?;
    set_mode(path, mode)
}

/// `s` with its percent escapes decoded; a `%` that starts none stays as written.
pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let digit = |i: usize| bytes.get(i).and_then(|b| char::from(*b).to_digit(16));
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        match (b, digit(i + 1), digit(i + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                i += 3;
            }
            _ => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Percent-encode a URL userinfo component (RFC 3986 unreserved characters kept).
pub fn percent_encode_userinfo(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Lexically normalize a path (resolve `.` and `..` without touching the file system).
pub fn normalize_path(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Absolute form of a path (relative to the current directory), lexically normalized.
pub fn absolute(p: &Path) -> PathBuf {
    if p.is_absolute() {
        normalize_path(p)
    } else {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        normalize_path(&cwd.join(p))
    }
}

/// Compare dotted numeric versions (`1.29.3`, `v3.14.0+g...`). Missing parts count as 0.
pub fn version_at_least(actual: &str, minimum: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> {
        s.trim()
            .trim_start_matches('v')
            .split(['.', '-', '+'])
            .take(3)
            .map(|p| {
                p.chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
                    .parse::<u64>()
                    .unwrap_or(0)
            })
            .collect()
    };
    let a = parse(actual);
    let m = parse(minimum);
    for i in 0..3 {
        let x = a.get(i).copied().unwrap_or(0);
        let y = m.get(i).copied().unwrap_or(0);
        if x != y {
            return x > y;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn concurrent_atomic_writes_of_one_process_never_collide() {
        // Targets of one wave write from threads of one process, often into one directory and
        // sometimes the same file (each environment's Compose secret files).
        let dir = tempfile::tempdir().unwrap();
        let same = dir.path().join("edge.env");
        std::thread::scope(|s| {
            for i in 0..16 {
                let same = &same;
                let own = dir.path().join(format!("t{i}.env"));
                s.spawn(move || {
                    for _ in 0..25 {
                        write_atomic(same, b"KEY=value\n", Some(0o600)).unwrap();
                        write_atomic(&own, format!("T={i}\n").as_bytes(), Some(0o600)).unwrap();
                    }
                });
            }
        });
        assert_eq!(fs::read_to_string(&same).unwrap(), "KEY=value\n");
        let mut names: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        assert_eq!(names.len(), 17, "temp files left behind: {names:?}");
        assert!(names.iter().all(|n| !n.contains(".tmp-")), "{names:?}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = fs::metadata(&same).unwrap().permissions().mode();
            assert_eq!(m & 0o777, 0o600);
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_an_own_file_with_one_link_is_left_in_place() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f");
        assert!(write_if_changed(&p, b"x", 0o644).unwrap());
        assert!(!write_if_changed(&p, b"x", 0o644).unwrap());
        // Another user's file (no test can create one: judge this one as another user would).
        let m = fs::symlink_metadata(&p).unwrap();
        assert!(is_own_of(&m, 0o644, m.uid()));
        assert!(!is_own_of(&m, 0o644, m.uid() + 1));
        // Another link: the file is replaced, and a change through the link no longer reaches it.
        let link = dir.path().join("link");
        fs::hard_link(&p, &link).unwrap();
        assert!(write_if_changed(&p, b"x", 0o644).unwrap());
        fs::write(&link, b"changed").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"x");
    }

    #[test]
    fn merge_maps_merge_arrays_replace() {
        let mut base = json!({"a": {"b": 1, "c": [1, 2]}, "d": "x"});
        deep_merge(
            &mut base,
            &json!({"a": {"c": [3], "e": true}, "d": "y"}),
            "",
            &|_| false,
        );
        assert_eq!(base, json!({"a": {"b": 1, "c": [3], "e": true}, "d": "y"}));
    }

    #[test]
    fn merge_atomic_replaces_whole_object() {
        let mut base = json!({"s": {"generate": {}}});
        deep_merge(&mut base, &json!({"s": {"env": "X"}}), "", &|p| p == "/s");
        assert_eq!(base, json!({"s": {"env": "X"}}));
    }

    #[test]
    fn utc_conversion_roundtrip() {
        // 2026-12-06T18:30:15Z is a Sunday.
        let t = Utc::from_epoch(1_796_581_815, 0);
        assert_eq!(t.rfc3339(), "2026-12-06T18:30:15Z");
        assert_eq!(t.weekday, 6);
        assert_eq!(parse_rfc3339("2026-12-06T18:30:15Z"), Some(1_796_581_815));
        assert_eq!(
            parse_rfc3339("2026-12-06T18:30:15.123456Z"),
            Some(1_796_581_815)
        );
        assert_eq!(Utc::from_epoch(0, 0).rfc3339(), "1970-01-01T00:00:00Z");
        assert_eq!(Utc::from_epoch(0, 0).weekday, 3);
    }

    #[test]
    fn random_is_alphanumeric_and_sized() {
        let a = random_alphanumeric(48).unwrap();
        let b = random_alphanumeric(48).unwrap();
        assert_eq!(a.len(), 48);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric()));
        assert_ne!(a, b);
    }

    #[test]
    fn versions_compare_numerically() {
        assert!(version_at_least("v3.14.0+g1234", "3.14"));
        assert!(version_at_least("1.30.2", "1.29"));
        assert!(!version_at_least("1.28.9", "1.29"));
        assert!(version_at_least("2.17.1", "2.17"));
        assert!(!version_at_least("24.0", "24.0.1"));
        assert!(version_at_least("28.1.1", "24.0"));
    }

    #[test]
    fn userinfo_is_percent_encoded() {
        assert_eq!(percent_encode_userinfo("a b@c/d"), "a%20b%40c%2Fd");
        assert_eq!(percent_encode_userinfo("Abc-._~9"), "Abc-._~9");
    }

    #[test]
    fn sorted_orders_keys() {
        let v = json!({"b": 1, "a": {"d": 1, "c": 2}});
        assert_eq!(canonical_json(&v), r#"{"a":{"c":2,"d":1},"b":1}"#);
    }
}
