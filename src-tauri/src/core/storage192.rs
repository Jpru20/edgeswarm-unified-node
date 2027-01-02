// Public provisioning, including optional engine packs. The caller retains
// the volume lock until all the files in the recommendation have been staged.
use super::*;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
const G: u64 = 1 << 30;
const PAD: u64 = 1 << 20;
const LOCK: &str = ".swarm-storage-v192.lock";
const IO: &str = "storage192_inventory_unavailable";
const INVALID: &str = "storage192_invalid_entry";
const SPACE: &str = "storage192_keep_free";
const COST: &str = "storage192_cache_limit";
const COUNT: &str = "storage192_model_limit";
fn add(a: u64, b: u64) -> Result<u64, String> {
    a.checked_add(b).ok_or_else(|| "storage192_overflow".into())
}

#[derive(Debug, PartialEq)]
struct Limits {
    slots: usize,
    cache: u64,
    reserve: u64,
}
fn limits(total: u64) -> Limits {
    let (slots, cache) = match total / G {
        0..=127 => (1, (8 * G).min(total / 10)),
        128..=255 => (2, (32 * G).min(total / 5)),
        256..=511 => (2, 48 * G),
        _ => (2, 64 * G),
    };
    Limits {
        slots,
        cache,
        reserve: ((total / 100) * 15 + (total % 100) * 15 / 100).clamp(15 * G, 64 * G),
    }
}
fn capacity(path: &Path) -> Result<(Limits, u64), String> {
    let total = fs2::total_space(path).map_err(|_| IO)?;
    let free = fs2::available_space(path).map_err(|_| IO)?;
    if total == 0 || free > total {
        return Err(IO.into());
    }
    Ok((limits(total), free))
}
pub(super) fn check_write(root: &Path, bytes: u64) -> Result<(), String> {
    let (l, free) = capacity(root)?;
    if add(l.reserve, add(bytes, PAD)?)? > free {
        return Err(SPACE.into());
    }
    Ok(())
}
fn clean(meta: &fs::Metadata) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(INVALID.into());
        }
    }
    if !meta.is_dir() && !meta.is_file() {
        return Err(INVALID.into());
    }
    Ok(())
}
fn lock(root: &Path) -> Result<File, String> {
    fs::create_dir_all(root).map_err(|_| IO)?;
    clean(&fs::symlink_metadata(root).map_err(|_| IO)?)?;
    let path = root.join(LOCK);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() && meta.len() == 0 => clean(&meta)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Err(INVALID.into()),
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|_| IO)?;
    fs2::FileExt::try_lock_exclusive(&file).map_err(|_| "storage192_busy")?;
    Ok(file)
}

#[derive(Default)]
struct Inventory {
    bytes: u64,
    keys: BTreeSet<PathBuf>,
    entries: usize,
    // Partial downloads share the eventual file's slot. Only the exact
    // checkpoint paths scheduled for assembly can offset its planned bytes.
    parts: BTreeMap<PathBuf, u64>,
}
impl Inventory {
    fn scan(root: &Path) -> Result<Self, String> {
        let mut s = Self::default();
        s.walk(root, root, 0)?;
        Ok(s)
    }
    fn walk(&mut self, root: &Path, dir: &Path, depth: usize) -> Result<(), String> {
        if depth > 20 {
            return Err(INVALID.into());
        }
        let meta = fs::symlink_metadata(dir).map_err(|_| IO)?;
        clean(&meta)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.dev() != fs::metadata(root).map_err(|_| IO)?.dev() {
                return Err(INVALID.into());
            }
        }
        for item in fs::read_dir(dir).map_err(|_| IO)? {
            self.entries += 1;
            if self.entries > 16384 {
                return Err(INVALID.into());
            }
            let path = item.map_err(|_| IO)?.path();
            let meta = fs::symlink_metadata(&path).map_err(|_| IO)?;
            clean(&meta)?;
            if meta.is_dir() {
                self.walk(root, &path, depth + 1)?;
                continue;
            }
            self.bytes = add(self.bytes, meta.len())?;
            let relative = path.strip_prefix(root).map_err(|_| INVALID)?;
            let mut pieces = relative.iter();
            let name = path.file_name().and_then(|n| n.to_str()).ok_or(INVALID)?;
            if pieces.next() == Some(std::ffi::OsStr::new("_engine_packs_v190")) {
                if name != "download.lock" {
                    let pack = pieces.next().ok_or(INVALID)?;
                    self.keys.insert(root.join("_engine_packs_v190").join(pack));
                }
                continue;
            }
            let (base, part) = match name.rsplit_once(".download") {
                Some((n, s))
                    if matches!(
                        s,
                        "" | ".assembled" | ".part-0" | ".part-1" | ".part-2" | ".part-3"
                    ) =>
                {
                    (n, true)
                }
                _ => (name, false),
            };
            let key = path.with_file_name(base);
            if part {
                self.parts.insert(path.clone(), meta.len());
            }
            let lower = base.to_ascii_lowercase();
            if lower.ends_with(".gguf") && !lower.starts_with("mmproj-") {
                self.keys.insert(key);
            }
        }
        Ok(())
    }
    fn plan(
        &self,
        l: &Limits,
        free: u64,
        keys: &BTreeSet<PathBuf>,
        added: u64,
        largest: u64,
        credit: u64,
    ) -> Result<(), String> {
        if self.keys.union(keys).count() > l.slots {
            return Err(COUNT.into());
        }
        if add(self.bytes.checked_sub(credit).ok_or(INVALID)?, added)? > l.cache {
            return Err(COST.into());
        }
        // All missing files plus one extra copy of the largest file, since
        // assembly runs sequentially. Never rely on reclaiming existing space.
        if add(l.reserve, add(PAD, add(added, largest)?)?)? > free {
            return Err(SPACE.into());
        }
        Ok(())
    }
    fn left(&self, l: &Limits, free: u64) -> (bool, u64) {
        let healthy = self.keys.len() <= l.slots && self.bytes <= l.cache && free >= l.reserve;
        let space = if healthy && self.keys.len() < l.slots {
            (l.cache - self.bytes).min(free.saturating_sub(l.reserve + PAD) / 2)
        } else {
            0
        };
        (healthy, space)
    }
}
pub(crate) fn report() -> Result<Value, String> {
    let root = model_root_v1();
    let mut existing = root.as_path();
    while !existing.try_exists().map_err(|_| IO)? {
        existing = existing.parent().ok_or(IO)?;
    }
    let (l, free) = capacity(existing)?;
    let inv = if root == existing {
        Inventory::scan(&root)?
    } else {
        Inventory::default()
    };
    let (ok, room) = inv.left(&l, free);
    let mut cached = Vec::new();
    let mut partial = Vec::new();
    if ok && !inv.keys.is_empty() {
        if let Some(reg) =
            crate::core::signed_model_registry::active_or_cached_model_registry_v171()
        {
            for m in &reg.payload.models {
                if let [a] = m.artifacts.as_slice() {
                    let path = root.join(&a.filename);
                    if inv.keys.contains(&path) && path.is_file() {
                        cached.push(a.sha256.clone());
                    } else if inv.keys.contains(&path)
                        || inv
                            .keys
                            .contains(&root.join("_downloads").join(&a.sha256).join(&a.filename))
                    {
                        partial.push(a.sha256.clone());
                    }
                }
            }
        }
    }
    // A name match is only a hint. The signed artifact hash is rechecked
    // locally before the model may be used. No local paths leave the host.
    Ok(json!({"ok":ok,"room":room,"cached":cached,"partial":partial}))
}
pub(super) struct Batch {
    _guard: File,
    sizes: BTreeMap<String, u64>,
}
impl Batch {
    pub(super) fn expected(&self, a: &ModelArtifactV1) -> Result<u64, String> {
        self.sizes
            .get(&a.filename)
            .copied()
            .ok_or_else(|| INVALID.into())
    }
}
pub(super) fn batch(
    root: &Path,
    http: &Client,
    files: &[ModelArtifactV1],
    idle: bool,
    allow: bool,
    guard: &DownloadGuardV1,
) -> Result<Batch, String> {
    let mut batch = Batch {
        _guard: lock(root)?,
        sizes: BTreeMap::new(),
    };
    let inv = Inventory::scan(root)?;
    let mut keys = BTreeSet::new();
    let mut missing = Vec::new();
    let mut seen = BTreeSet::new();
    for a in files {
        guard.check()?;
        let n = &a.filename;
        if n.is_empty()
            || n.contains(['/', '\\', ':'])
            || matches!(n.as_str(), "." | "..")
            || !seen.insert(n.to_ascii_lowercase())
        {
            return Err(INVALID.into());
        }
        let base = root.join(n);
        let path = if idle && !base.try_exists().map_err(|_| IO)? {
            if a.sha256.len() != 64 || !a.sha256.bytes().all(|c| c.is_ascii_hexdigit()) {
                return Err(INVALID.into());
            }
            root.join("_downloads")
                .join(a.sha256.to_ascii_lowercase())
                .join(n)
        } else {
            base
        };
        if path.try_exists().map_err(|_| IO)? {
            let meta = fs::symlink_metadata(&path).map_err(|_| IO)?;
            if !meta.is_file() || meta.len() == 0 {
                return Err(INVALID.into());
            }
            batch.sizes.insert(n.clone(), meta.len());
            continue;
        }
        if !allow {
            return Err("storage192_download_disabled".into());
        }
        let lower = n.to_ascii_lowercase();
        if !lower.ends_with(".gguf") {
            return Err(INVALID.into());
        }
        if lower.starts_with("mmproj-") {
            if a.artifact_role != "vision_projector" {
                return Err(INVALID.into());
            }
        } else {
            keys.insert(path.clone());
        }
        missing.push((a, path));
    }
    if missing.is_empty() {
        return Ok(batch);
    }
    let (l, free) = capacity(root)?;
    if inv.keys.union(&keys).count() > l.slots {
        return Err(COUNT.into());
    }
    let (mut added, mut largest, mut credit) = (0, 0, 0);
    for (a, path) in missing {
        guard.check()?;
        let size = remote_artifact_size_v1(http, a)?;
        if size > l.cache {
            return Err(COST.into());
        }
        added = add(added, size)?;
        largest = largest.max(size);
        batch.sizes.insert(a.filename.clone(), size);
        let part = |suffix: &str| {
            inv.parts
                .get(&path.with_file_name(format!("{}.download{}", a.filename, suffix)))
                .copied()
                .unwrap_or(0)
        };
        let prefix = part("");
        let workers = 4.min(size.saturating_sub(prefix));
        let chunk = (size.saturating_sub(prefix)).div_ceil(workers.max(1));
        let mut reclaimed = add(prefix, part(".assembled"))?;
        for i in 0..workers {
            if i * chunk < size - prefix {
                reclaimed = add(reclaimed, part(&format!(".part-{i}")))?;
            }
        }
        credit = add(credit, reclaimed.min(size))?;
    }
    inv.plan(&l, free, &keys, added, largest, credit)?;
    Ok(batch)
}
#[cfg(any(windows, target_os = "linux"))]
pub(super) fn engine(pack: &Path, missing: u64, largest: u64) -> Result<File, String> {
    let root = pack.parent().and_then(Path::parent).ok_or(INVALID)?;
    let guard = lock(root)?;
    if missing > 0 {
        let inv = Inventory::scan(root)?;
        let (l, free) = capacity(root)?;
        inv.plan(
            &l,
            free,
            &BTreeSet::from([pack.to_path_buf()]),
            missing,
            largest,
            0,
        )?;
    }
    Ok(guard)
}

#[cfg(test)]
mod storage192_tests {
    use super::*;
    fn dir() -> PathBuf {
        let p = std::env::temp_dir().join(format!("storage192-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&p).unwrap();
        p
    }
    fn key(x: &str) -> BTreeSet<PathBuf> {
        BTreeSet::from([x.into()])
    }
    #[test]
    fn thresholds() {
        let g = G;
        for (total, slots, cache) in [
            (50 * g, 1, 5 * g),
            (128 * g - 1, 1, 8 * g),
            (128 * g, 2, 128 * g / 5),
            (180 * g, 2, 32 * g),
            (256 * g - 1, 2, 32 * g),
            (256 * g, 2, 48 * g),
            (512 * g - 1, 2, 48 * g),
            (512 * g, 2, 64 * g),
        ] {
            let l = limits(total);
            assert_eq!((l.slots, l.cache), (slots, cache));
        }
        assert_eq!(limits(64 * g).reserve, 15 * g);
        assert_eq!(limits(180 * g).reserve, 27 * g);
        assert_eq!(limits(2048 * g).reserve, 64 * g);
    }
    #[test]
    fn both_l40s_individually_fit_but_pair_is_too_large() {
        let l = limits(180 * G);
        let mut inv = Inventory::default();
        for n in [20419565568, 32897838240] {
            inv.plan(&l, 96 * G, &key("fresh"), n, n, 0).unwrap();
        }
        inv.keys = key("general");
        inv.bytes = 20419565568;
        assert_eq!(
            inv.plan(&l, 130 * G, &key("code"), 32897838240, 32897838240, 0)
                .unwrap_err(),
            COST
        );
        assert_eq!(
            Inventory::default()
                .plan(&l, 54 * G, &key("code"), 32897838240, 32897838240, 0)
                .unwrap_err(),
            SPACE
        );
    }
    #[test]
    fn cached_second_can_run_third_deferred() {
        let mut s = Inventory::default();
        s.keys = key("live");
        let l = limits(512 * G);
        s.keys.insert("rollback".into());
        assert_eq!(s.left(&l, 200 * G), (true, 0));
        s.plan(&l, 200 * G, &key("rollback"), 0, 0, 0).unwrap();
        assert_eq!(
            s.plan(&l, 200 * G, &key("third"), G, G, 0).unwrap_err(),
            COUNT
        );
        assert_eq!(s.left(&limits(100 * G), 50 * G), (false, 0));
    }
    #[test]
    fn stage_peak_and_free_space_boundaries() {
        let l = limits(180 * G);
        let s = Inventory::default();
        let k = BTreeSet::from(["a".into(), "b".into()]);
        let free = l.reserve + PAD + 18 * G + 12 * G;
        assert_eq!(
            s.plan(&l, free - 1, &k, 18 * G, 12 * G, 0).unwrap_err(),
            SPACE
        );
        s.plan(&l, free, &k, 18 * G, 12 * G, 0).unwrap();
        assert_eq!(s.left(&l, free), (true, 15 * G));
        assert_eq!(s.left(&l, l.reserve - 1), (false, 0));
        assert!(s.plan(&l, free, &k, G, u64::MAX, 0).is_err());
    }
    #[test]
    fn preexisting_and_partial_files_remain() {
        let p = dir();
        let sub = p.join("_downloads/a");
        fs::create_dir_all(&sub).unwrap();
        fs::write(p.join("live.gguf"), b"live").unwrap();
        fs::write(sub.join("next.gguf.download.part-0"), b"ab").unwrap();
        fs::write(sub.join("next.gguf.download.part-1"), b"cd").unwrap();
        fs::write(p.join("mmproj-x.gguf"), b"projector").unwrap();
        let s = Inventory::scan(&p).unwrap();
        assert_eq!((s.keys.len(), s.bytes, s.parts.len()), (2, 17, 2));
        let next = BTreeSet::from([sub.join("next.gguf")]);
        s.plan(
            &limits(180 * G),
            100 * G,
            &next,
            32 * G - 13,
            32 * G - 13,
            4,
        )
        .unwrap();
        assert_eq!(
            s.plan(
                &limits(180 * G),
                100 * G,
                &next,
                32 * G - 12,
                32 * G - 12,
                4
            )
            .unwrap_err(),
            COST
        );
        assert_eq!(fs::read(p.join("live.gguf")).unwrap(), b"live");
        fs::remove_dir_all(p).unwrap()
    }
    #[test]
    fn one_writer_across_download_paths() {
        let p = dir();
        let guard = lock(&p).unwrap();
        assert!(lock(&p).is_err());
        drop(guard);
        drop(lock(&p).unwrap());
        fs::remove_dir_all(p).unwrap()
    }
    #[test]
    fn engine_pack_charges_runtime_and_model_once_per_pack() {
        let p = dir();
        let sub = p.join("_engine_packs_v190/id/payload");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("a.bin"), b"abcd").unwrap();
        fs::write(sub.join("b.bin"), b"efgh").unwrap();
        let s = Inventory::scan(&p).unwrap();
        assert_eq!((s.keys.len(), s.bytes), (1, 8));
        assert!(s.keys.contains(sub.parent().unwrap()));
        fs::remove_dir_all(p).unwrap()
    }
    #[test]
    fn no_bulk_download_or_eviction_on_overflow() {
        let p = dir();
        let guard = DownloadGuardV1::default();
        let client = Client::builder().no_proxy().build().unwrap();
        let a = |n: &str| ModelArtifactV1 {
            model_id: None,
            filename: n.into(),
            download_url: "invalid".into(),
            sha256: "f".repeat(64),
            artifact_role: "model".into(),
        };
        for n in ["old.gguf", "backup.gguf", "older.gguf"] {
            fs::write(p.join(n), b"old").unwrap();
        }
        let inputs = [a("next.gguf"), a("another.gguf")];
        assert_eq!(
            batch(&p, &client, &inputs, true, true, &guard)
                .err()
                .unwrap(),
            COUNT
        );
        assert_eq!(
            batch(&p, &client, &inputs, false, true, &guard)
                .err()
                .unwrap(),
            COUNT
        );
        let cached = batch(&p, &client, &[a("old.gguf")], false, true, &guard)
            .ok()
            .unwrap();
        assert_eq!(cached.expected(&a("old.gguf")).unwrap(), 3);
        drop(cached);
        assert_eq!(Inventory::scan(&p).unwrap().keys.len(), 3);
        assert_eq!(fs::read(p.join("old.gguf")).unwrap(), b"old");
        fs::remove_dir_all(p).unwrap()
    }
    #[cfg(unix)]
    #[test]
    fn no_follow() {
        let p = dir();
        std::os::unix::fs::symlink(&p, p.join("escape")).unwrap();
        assert!(Inventory::scan(&p).is_err());
        fs::remove_dir_all(p).unwrap()
    }
}
