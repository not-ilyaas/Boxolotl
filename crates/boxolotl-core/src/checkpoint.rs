//! Checkpoints.
//!
//! Hyper-V chains differencing disks and has to merge them when a checkpoint is
//! deleted. Boxolotl clones the disk files instead. On APFS a clone is instant,
//! shares its unchanged blocks, and leaves no chain that slows the VM down, so
//! deleting a checkpoint never needs a merge.

use crate::disk::{allocated_bytes, clone_file};
use crate::model::{CheckpointKind, DriveKind, VmConfig};
use crate::store::{VmDir, read_json, write_json};
use crate::{Error, Result, now_ms};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    pub id: Uuid,
    pub name: String,
    pub created_ms: u64,
    pub parent: Option<Uuid>,
    pub kind: CheckpointKind,
    #[serde(default)]
    pub automatic: bool,
    /// Holds the VM's memory, so it continues where it was.
    pub has_state: bool,
    pub config: VmConfig,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckpointInfo {
    pub id: Uuid,
    pub name: String,
    pub created_ms: u64,
    pub parent: Option<Uuid>,
    pub kind: CheckpointKind,
    pub automatic: bool,
    pub has_state: bool,
    /// An upper bound: blocks shared with other clones are counted too.
    pub size: u64,
}

fn folder(dir: &VmDir, id: Uuid) -> PathBuf {
    dir.checkpoints().join(id.to_string())
}
fn meta(dir: &VmDir, id: Uuid) -> PathBuf {
    folder(dir, id).join("checkpoint.json")
}
fn disk_file(base: &Path, drive: Uuid) -> PathBuf {
    base.join(format!("{drive}.disk"))
}

pub fn load(dir: &VmDir, id: Uuid) -> Result<Checkpoint> {
    read_json(&meta(dir, id))?.ok_or_else(|| Error::not_found("That checkpoint does not exist."))
}

pub fn load_all(dir: &VmDir) -> Result<Vec<Checkpoint>> {
    let Ok(rd) = fs::read_dir(dir.checkpoints()) else { return Ok(Vec::new()) };
    let mut all = Vec::new();
    for e in rd.flatten() {
        if let Some(id) = e.file_name().to_str().and_then(|n| Uuid::parse_str(n).ok())
            && let Some(c) = read_json(&meta(dir, id))?
        {
            all.push(c);
        }
    }
    all.sort_by_key(|c: &Checkpoint| c.created_ms);
    Ok(all)
}

pub fn list(dir: &VmDir) -> Result<Vec<CheckpointInfo>> {
    Ok(load_all(dir)?
        .into_iter()
        .map(|c| CheckpointInfo {
            size: tree_size(&folder(dir, c.id)),
            id: c.id,
            name: c.name,
            created_ms: c.created_ms,
            parent: c.parent,
            kind: c.kind,
            automatic: c.automatic,
            has_state: c.has_state,
        })
        .collect())
}

pub fn count(dir: &VmDir) -> usize {
    fs::read_dir(dir.checkpoints()).map_or(0, |d| {
        d.flatten().filter(|e| e.path().join("checkpoint.json").is_file()).count()
    })
}

pub fn tree_size(p: &Path) -> u64 {
    let Ok(m) = fs::symlink_metadata(p) else { return 0 };
    if m.is_dir() {
        fs::read_dir(p).map_or(0, |d| d.flatten().map(|e| tree_size(&e.path())).sum())
    } else {
        allocated_bytes(&m)
    }
}

pub fn clone_tree(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from)? {
        let e = e?;
        let t = e.file_type()?;
        let dst = to.join(e.file_name());
        if t.is_dir() {
            clone_tree(&e.path(), &dst)?;
        } else if t.is_file() {
            clone_file(&e.path(), &dst)?;
        }
    }
    Ok(())
}

pub struct New<'a> {
    pub id: Uuid,
    pub name: &'a str,
    pub kind: CheckpointKind,
    pub automatic: bool,
    /// The saved memory to keep with it. The file is moved, not copied.
    pub state: Option<&'a Path>,
}

/// Copies the VM's disks and firmware to an empty place.
pub fn snapshot(dir: &VmDir, config: &VmConfig, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for d in config.drives.iter().filter(|d| d.kind == DriveKind::Hard && !d.read_only) {
        let p = dir.resolve(d.path.as_deref().unwrap_or(Path::new("")))?;
        clone_file(&p, &disk_file(to, d.id))?;
    }
    if dir.firmware().is_dir() {
        clone_tree(&dir.firmware(), &to.join("firmware"))?;
    }
    Ok(())
}

/// Copies the VM's disks, firmware and settings. The caller makes sure nothing
/// writes to the disks meanwhile, and updates `config` afterwards.
pub fn capture(dir: &VmDir, config: &mut VmConfig, new: New) -> Result<()> {
    crate::model::check_name(new.name)?;
    let done = folder(dir, new.id);
    let tmp = done.with_extension("partial");
    let r = (|| {
        snapshot(dir, config, &tmp)?;
        if let Some(s) = new.state {
            fs::rename(s, tmp.join("state"))?;
        }
        write_json(
            &tmp.join("checkpoint.json"),
            &Checkpoint {
                id: new.id,
                name: new.name.trim().to_owned(),
                created_ms: now_ms(),
                parent: config.parent_checkpoint,
                kind: new.kind,
                automatic: new.automatic,
                has_state: new.state.is_some(),
                config: config.clone(),
            },
        )?;
        fs::rename(&tmp, &done)?;
        Ok(())
    })();
    if r.is_err() {
        let _ = fs::remove_dir_all(&tmp);
        return r;
    }
    config.parent_checkpoint = Some(new.id);
    dir.save(config)?;
    if new.automatic {
        // Only the newest automatic checkpoint is kept.
        for c in load_all(dir)?.iter().filter(|c| c.automatic && c.id != new.id) {
            delete(dir, config, c.id)?;
        }
    }
    Ok(())
}

/// Puts the VM back to a checkpoint. The VM must be off.
pub fn apply(dir: &VmDir, current: &VmConfig, id: Uuid) -> Result<VmConfig> {
    let c = load(dir, id)?;
    let from = folder(dir, id);
    let mut config = c.config.clone();
    config.id = current.id;
    config.name = current.name.clone();
    config.notes = current.notes.clone();
    config.automation = current.automation.clone();
    config.parent_checkpoint = Some(id);

    // Prepare everything next to its destination first. Only then swap, so a
    // full disk or a missing file leaves the VM as it was.
    let mut swaps: Vec<(PathBuf, PathBuf)> = Vec::new();
    let prepared = (|| {
        for d in config.drives.iter().filter(|d| d.kind == DriveKind::Hard && !d.read_only) {
            let to = dir.resolve(d.path.as_deref().unwrap_or(Path::new("")))?;
            let mut tmp = to.clone().into_os_string();
            tmp.push(".restoring");
            let tmp = PathBuf::from(tmp);
            let _ = fs::remove_file(&tmp);
            swaps.push((tmp.clone(), to));
            clone_file(&disk_file(&from, d.id), &tmp)?;
        }
        let tmp = dir.0.join("saved-state.restoring");
        let _ = fs::remove_file(&tmp);
        if c.has_state {
            swaps.push((tmp.clone(), dir.saved_state()));
            clone_file(&from.join("state"), &tmp)?;
        }
        let fw = dir.0.join("firmware.restoring");
        let _ = fs::remove_dir_all(&fw);
        if from.join("firmware").is_dir() {
            clone_tree(&from.join("firmware"), &fw)?;
        }
        Ok(())
    })();
    let fw = dir.0.join("firmware.restoring");
    if let Err(e) = prepared {
        for (tmp, _) in &swaps {
            let _ = fs::remove_file(tmp);
        }
        let _ = fs::remove_dir_all(&fw);
        return Err(e);
    }
    // A saved state belongs to the disks that are about to go.
    let _ = fs::remove_file(dir.saved_state());
    for (tmp, to) in &swaps {
        fs::rename(tmp, to).map_err(|e| Error::io(format!("Could not replace {}", to.display()), e))?;
    }
    if fw.is_dir() {
        let _ = fs::remove_dir_all(dir.firmware());
        fs::rename(&fw, dir.firmware())?;
    }
    dir.save(&config)?;
    Ok(config)
}

/// Removes one checkpoint. Its children move up to its parent.
pub fn delete(dir: &VmDir, config: &mut VmConfig, id: Uuid) -> Result<()> {
    let gone = load(dir, id)?;
    for mut c in load_all(dir)? {
        if c.parent == Some(id) {
            c.parent = gone.parent;
            write_json(&meta(dir, c.id), &c)?;
        }
    }
    if config.parent_checkpoint == Some(id) {
        config.parent_checkpoint = gone.parent;
        dir.save(config)?;
    }
    fs::remove_dir_all(folder(dir, id))
        .map_err(|e| Error::io(format!("Could not delete the checkpoint \"{}\"", gone.name), e))
}

/// Removes a checkpoint and everything below it. Returns how many went.
pub fn delete_tree(dir: &VmDir, config: &mut VmConfig, id: Uuid) -> Result<usize> {
    load(dir, id)?;
    let all = load_all(dir)?;
    let mut doomed = vec![id];
    let mut i = 0;
    while i < doomed.len() {
        let next: Vec<Uuid> = all
            .iter()
            .filter(|c| c.parent == Some(doomed[i]) && !doomed.contains(&c.id))
            .map(|c| c.id)
            .collect();
        doomed.extend(next);
        i += 1;
    }
    for d in doomed.iter().rev() {
        delete(dir, config, *d)?;
    }
    Ok(doomed.len())
}

pub fn rename(dir: &VmDir, id: Uuid, name: &str) -> Result<()> {
    crate::model::check_name(name)?;
    let mut c = load(dir, id)?;
    c.name = name.trim().to_owned();
    write_json(&meta(dir, id), &c)
}

/// Makes a complete, independent VM folder from a checkpoint.
pub fn materialize(dir: &VmDir, id: Uuid, to: &VmDir) -> Result<VmConfig> {
    let c = load(dir, id)?;
    let from = folder(dir, id);
    let mut config = c.config;
    config.parent_checkpoint = None;
    fs::create_dir_all(to.disks())?;
    for (i, d) in config.drives.iter_mut().filter(|d| d.kind == DriveKind::Hard && !d.read_only).enumerate() {
        let rel = PathBuf::from("Disks").join(format!("disk-{}.img", i + 1));
        clone_file(&disk_file(&from, d.id), &to.0.join(&rel))?;
        d.path = Some(rel);
    }
    if from.join("firmware").is_dir() {
        clone_tree(&from.join("firmware"), &to.firmware())?;
    }
    to.save(&config)?;
    Ok(config)
}
