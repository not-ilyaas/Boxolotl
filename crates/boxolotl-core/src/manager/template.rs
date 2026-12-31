//! Templates: machines that are kept as the start of new ones.
//!
//! A template is a machine's folder that is in a list of its own. So nothing
//! that works with machines can start it, change it or use its disks.

use super::*;
use crate::store::Registry;

/// One row in the list of templates.
#[derive(Debug, Clone, Serialize)]
pub struct Template {
    pub id: Uuid,
    pub name: String,
    pub notes: String,
    pub guest: GuestOs,
    pub processors: u32,
    pub memory_mib: u64,
    /// Where the first network adapter of new machines goes.
    pub switch: Option<Uuid>,
    pub created_ms: u64,
    /// The space it takes. On APFS, it shares most of that with the original.
    pub size: u64,
    /// Why it cannot be used, such as a damaged settings file.
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UseTemplate {
    pub template: Uuid,
    pub name: String,
    #[serde(default)]
    pub processors: Option<u32>,
    #[serde(default)]
    pub memory_mib: Option<u64>,
    /// `null` unplugs the first adapter. Without it, the template's switch stays.
    #[serde(default, deserialize_with = "given")]
    pub switch: Option<Option<Uuid>>,
}

fn given<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<Option<Uuid>>, D::Error> {
    Deserialize::deserialize(d).map(Some)
}

/// Gives the disc of a ready-made system another identity, so that the copy of
/// a machine is a computer of its own. Other machines have no such disc.
pub(super) fn renew_first_start(dir: &VmDir, c: &VmConfig) -> Result<()> {
    let ours = |d: &&Drive| d.kind == DriveKind::Hard && d.path.as_deref() == Some(&Path::new("Disks").join(FIRST_START));
    if !c.drives.iter().any(|d| ours(&d)) {
        return Ok(());
    }
    let path = dir.disks().join(FIRST_START);
    let connected = c.nics.iter().any(|n| n.switch.is_some());
    if path.metadata()?.len() < 16 * MIB
        && let Some(disc) = ready::renew(&fs::read(&path)?, c.id, &c.name, connected)
    {
        fs::remove_file(&path)?;
        ready::write_disc(&path, &disc)?;
    }
    Ok(())
}

impl Manager {
    fn template_dir(&self, id: Uuid) -> Result<VmDir> {
        let all = self.0.paths.templates()?;
        let found = all.machines.into_iter().find(|t| t.id == id);
        found.map(|t| VmDir(t.folder)).ok_or_else(|| Error::not_found("That template does not exist."))
    }

    fn change_templates(&self, f: impl FnOnce(&mut Registry)) -> Result<()> {
        let _l = self.0.paths.lock()?;
        let mut all = self.0.paths.templates()?;
        f(&mut all);
        write_json(&self.0.paths.templates_file(), &all)
    }

    pub fn templates(&self) -> Result<Vec<Template>> {
        let mut all: Vec<_> = self
            .0
            .paths
            .templates()?
            .machines
            .into_iter()
            .map(|e| {
                let dir = VmDir(e.folder);
                let size = checkpoint::tree_size(&dir.0);
                match dir.load() {
                    Ok(c) => Template {
                        id: e.id,
                        switch: c.nics.first().and_then(|n| n.switch),
                        name: c.name,
                        notes: c.notes,
                        guest: c.guest,
                        processors: c.processor.count,
                        memory_mib: c.memory.startup_mib,
                        created_ms: c.created_ms,
                        size,
                        problem: None,
                    },
                    Err(why) => Template {
                        id: e.id,
                        name: dir.0.file_stem().map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
                        notes: String::new(),
                        guest: GuestOs::Other,
                        processors: 0,
                        memory_mib: 0,
                        switch: None,
                        created_ms: 0,
                        size,
                        problem: Some(why.message),
                    },
                }
            })
            .collect();
        all.sort_by_cached_key(|t| t.name.to_lowercase());
        Ok(all)
    }

    fn template_named(&self, name: &str, except: Option<Uuid>) -> Result<Option<Uuid>> {
        let same = |t: &Template| t.name.to_lowercase() == name.to_lowercase() && Some(t.id) != except;
        Ok(self.templates()?.into_iter().find(same).map(|t| t.id))
    }

    /// Copies a machine that is off. With `replace`, a template of the same name
    /// goes to the Trash when the new one is complete.
    pub fn save_template(&self, id: Uuid, name: &str, replace: bool) -> Result<Job> {
        check_name(name)?;
        let name = name.trim().to_owned();
        let dir = self.dir(id)?;
        self.require_own(&dir)?;
        self.require_not_moving(&dir)?;
        let complete = |state| match state {
            VmState::Off => Ok(()),
            VmState::Saved => Err(Error::state(
                "The machine is saved in the middle of its work, so its disk is not complete. Start it, and shut it down in its system.",
            )),
            _ => Err(Error::state("Shut the machine down first, so that its disk is complete.")),
        };
        complete(self.state(id, &dir).0)?;
        let c = dir.load()?;
        if c.pending_restore_image.is_some() {
            return Err(Error::state("macOS is not installed in this machine yet."));
        }
        for d in c.drives.iter().filter(|d| d.kind == DriveKind::Hard) {
            let path = dir.resolve(d.path.as_deref().unwrap_or(Path::new("")))?;
            if disk::inspect(&path)?.layout == Layout::Differencing {
                return Err(Error::unsupported(format!(
                    "{} only holds the differences to another disk. Merge it on the Disks page first.",
                    file_name(&path)
                )));
            }
        }
        let old = self.template_named(&name, None)?;
        if old.is_some() && !replace {
            return Err(Error::new("exists", format!("There is already a template called \"{name}\".")));
        }
        // Next to the machines: only there, copies take no time and no space.
        let folder = self.0.paths.default_vm_folder()?.join("Templates");
        let to = VmDir(unused(&folder, &safe_name(&name), Some("boxvm")));
        let me = self.clone();
        Ok(self.0.jobs.spawn(format!("Making the template {name}"), move |p| {
            let mut t = copy_machine(&dir, &c, &to, false, p)?;
            t.id = Uuid::new_v4();
            t.name = name;
            t.notes = ready::settled(&c.notes);
            t.created_ms = now_ms();
            t.parent_checkpoint = None;
            // A port of the Mac leads to one machine, and only that one was
            // meant to start by itself.
            t.nics.iter_mut().for_each(|n| n.forwards.clear());
            t.automation.start = Automation::default().start;
            t.drives.iter_mut().filter(|d| d.kind != DriveKind::Hard).for_each(|d| d.path = None);
            let r = complete(me.state(id, &dir).0)
                .and_then(|()| to.save(&t))
                .and_then(|()| me.change_templates(|all| all.machines.push(RegistryEntry { id: t.id, folder: to.0.clone() })));
            if let Err(e) = r {
                // The folder is brand new, so everything in it is ours.
                let _ = fs::remove_dir_all(&to.0);
                return Err(e);
            }
            me.log(Level::Info, &c, format!("Kept as the template \"{}\".", t.name));
            if let Some(old) = old {
                me.delete_template(old)?;
            }
            Ok(json!({"template": t.id}))
        }))
    }

    pub fn rename_template(&self, id: Uuid, name: &str) -> Result<()> {
        check_name(name)?;
        if self.template_named(name.trim(), Some(id))?.is_some() {
            return Err(Error::new("exists", format!("There is already a template called \"{}\".", name.trim())));
        }
        let dir = self.template_dir(id)?;
        let mut c = dir.load()?;
        c.name = name.trim().into();
        dir.save(&c)
    }

    /// Moves it to the Trash. The machines that were made from it stay.
    pub fn delete_template(&self, id: Uuid) -> Result<Value> {
        let dir = self.template_dir(id)?;
        // Someone may have deleted the folder already.
        let trash = dir.0.exists().then(|| self.trash(&dir.0)).transpose()?;
        self.change_templates(|all| all.machines.retain(|t| t.id != id))?;
        Ok(json!({"trash": trash}))
    }

    pub fn use_template(&self, u: UseTemplate) -> Result<Value> {
        check_name(&u.name)?;
        let from = self.template_dir(u.template)?;
        let mut c = from.load()?;
        let made = format!("Created from the template \"{}\".", c.name);
        c.name = u.name.trim().into();
        if let Some(n) = u.processors {
            c.processor.count = n;
        }
        if let Some(mib) = u.memory_mib {
            c.memory.startup_mib = mib;
            c.memory.maximum_mib = c.memory.maximum_mib.max(mib);
            c.memory.minimum_mib = c.memory.minimum_mib.min(mib);
        }
        let switches = self.0.paths.switches()?;
        let known = |s: &Uuid| switches.iter().any(|x| x.id == *s);
        if let Some(to) = u.switch {
            if !to.as_ref().is_none_or(known) {
                return Err(Error::not_found("That switch no longer exists."));
            }
            if let Some(n) = c.nics.first_mut() {
                n.switch = to;
            }
        }
        for n in &mut c.nics {
            n.switch = n.switch.filter(known);
        }
        c.validate()?;
        self.check_limits(&c)?;
        self.duplicate(from, c, "Making", made, true)
    }

    pub(super) fn template_call(&self, method: &str, p: Value) -> Result<Value> {
        #[derive(Deserialize)]
        struct Save {
            id: Uuid,
            name: String,
            #[serde(default)]
            replace: bool,
        }
        #[derive(Deserialize)]
        struct Rename {
            id: Uuid,
            name: String,
        }
        match method {
            "templates.list" => out(self.templates()?),
            "template.save" => {
                let p: Save = parse(p)?;
                out(json!({"job": self.save_template(p.id, &p.name, p.replace)?}))
            }
            "template.rename" => {
                let p: Rename = parse(p)?;
                self.rename_template(p.id, &p.name)?;
                Ok(Value::Null)
            }
            "template.delete" => self.delete_template(parse::<ById>(p)?.id),
            "template.use" => self.use_template(parse(p)?),
            _ => Err(Error::invalid(format!("Unknown request \"{method}\"."))),
        }
    }
}
