//! What a machine starts from: catches installers for another processor before
//! the start, and explains a machine that stopped by itself right after it.

use super::file_name;
use crate::disk::media;
use crate::model::{Boot, DriveKind, EngineKind, GuestArch, VmConfig};
use crate::store::VmDir;
use crate::{Error, Result};
use std::path::{Path, PathBuf};

/// Our name for a type of processor, and what download pages call it.
fn names(a: GuestArch) -> (&'static str, &'static str) {
    match a {
        GuestArch::Arm64 => ("ARM", "arm64 or aarch64"),
        GuestArch::X86_64 => ("Intel / AMD", "amd64 or x86_64"),
    }
}

/// Fails only when the image clearly belongs to another processor.
pub fn check_installer(c: &VmConfig, image: &Path) -> Result<()> {
    if c.boot != Boot::Efi {
        return Ok(());
    }
    // An image that cannot be read gives a better error when it is used.
    let made_for = media::boots_on(image).unwrap_or_default();
    let Some(other) = made_for.first().filter(|_| !made_for.contains(&c.arch)) else { return Ok(()) };
    let (want, called) = names(c.arch);
    let or = if c.engine == EngineKind::Apple {
        format!(" Or choose {} as the processor type, which needs QEMU and is much slower.", names(*other).0)
    } else {
        String::new()
    };
    Err(Error::new(
        "wrong_processor",
        format!(
            "{} is for {} processors, but this machine has an {want} processor. \
             Download the version for {want}, usually called {called}.{or}",
            file_name(image),
            names(*other).0,
        ),
    ))
}

/// The installers in the drives, if nothing is on any disk yet.
fn only_installers(dir: &VmDir, c: &VmConfig) -> Option<Vec<PathBuf>> {
    let mut discs = Vec::new();
    for d in &c.drives {
        let Some(p) = d.path.as_ref().and_then(|p| dir.resolve(p).ok()) else { continue };
        match d.kind {
            DriveKind::Hard if !media::is_blank(&p).unwrap_or(false) => return None,
            DriveKind::Hard => {}
            _ => discs.push(p),
        }
    }
    Some(discs)
}

/// The drive with the installer, if this start is going to be from there.
pub fn installer_drive(dir: &VmDir, c: &VmConfig) -> Option<usize> {
    only_installers(dir, c)?;
    c.drives.iter().position(|d| d.kind == DriveKind::Dvd && d.path.is_some())
}

/// Refuses a start that cannot work: empty disks, and only installers for
/// another processor.
pub fn check(dir: &VmDir, c: &VmConfig) -> Result<()> {
    let discs = only_installers(dir, c).unwrap_or_default();
    let mut bad = Ok(());
    for d in &discs {
        bad = check_installer(c, d);
        if bad.is_ok() {
            break;
        }
    }
    bad
}

/// The likely reason why the guest stopped right after the start.
pub fn why_it_ended(dir: &VmDir, c: &VmConfig) -> String {
    let (want, called) = names(c.arch);
    match only_installers(dir, c) {
        Some(discs) if c.boot == Boot::Efi => match discs.first() {
            None => "Its disk is empty and it has no installer. Add one in the settings under Disks.".into(),
            Some(d) if media::boots_on(d).is_ok_and(|a| a.contains(&c.arch)) => format!(
                "{} is made for its processor, so the file may be damaged, or Boxolotl has a fault.",
                file_name(d)
            ),
            Some(d) => format!(
                "Boxolotl found nothing on {} that starts on {want} processors. \
                 Check that it is an installer for {want}, usually called {called}.",
                file_name(d)
            ),
        },
        _ => "Open its screen right after the next start to see what it says.".into(),
    }
}
