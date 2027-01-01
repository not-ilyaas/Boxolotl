use super::*;

/// The structure of a real export (Windows Server 2012 R2), with other names.
const XML: &str = r#"<?xml version="1.0" encoding="UTF-16" standalone="yes"?>
<configuration>
  <_55225880-49c0-4438-9ce2-5a01402fd8cb_>
    <Connection>
      <AltSwitchName type="string">Office &amp; Lab</AltSwitchName>
      <Feature_952C5004-4465-451C-8CB8-FA9AB382B773><Flags type="integer">0</Flags><Setting_97317231-FAEF-4278-9B11-EDA2C21A766A><Data type="bytes">AQAAAAoAAAAAAAAA</Data></Setting_97317231-FAEF-4278-9B11-EDA2C21A766A></Feature_952C5004-4465-451C-8CB8-FA9AB382B773>
    </Connection>
    <FriendlyName type="string">Network Adapter</FriendlyName>
    <IsConnected type="bool">True</IsConnected>
    <MacAddress type="string">00-15-5D-01-07-DC</MacAddress>
  </_55225880-49c0-4438-9ce2-5a01402fd8cb_>
  <_6c09bb55-d683-4da0-8931-c9bf705f6480_><Enabled type="bool">False</Enabled></_6c09bb55-d683-4da0-8931-c9bf705f6480_>
  <_9f8233ac-be49-4c79-8ee3-e7e1985b2077_><Enabled type="bool">False</Enabled></_9f8233ac-be49-4c79-8ee3-e7e1985b2077_>
  <_83f8638b-8dca-4152-9eda-2ca8b33039b4_>
    <controller0>
      <drive0>
        <iops_limit type="integer">500</iops_limit>
        <pathname type="string">D:\VMs\Old box\Virtual Hard Disks\System.VHDX</pathname>
        <type type="string">VHD</type>
      </drive0>
      <drive1><pathname type="string"></pathname><type type="string">NONE</type></drive1>
    </controller0>
    <controller1>
      <drive0><pathname type="string"></pathname><type type="string">ISO</type></drive0>
    </controller1>
  </_83f8638b-8dca-4152-9eda-2ca8b33039b4_>
  <_8e3a359f-559a-4b6a-98a9-1690a6100ed7_>
    <port0><connection type="string">\\.\pipe\debug</connection></port0>
  </_8e3a359f-559a-4b6a-98a9-1690a6100ed7_>
  <!-- A SCSI controller has a name of its own in every machine. -->
  <_d7a36e9b-9256-4f0d-be2c-3a13887f7b03_>
    <controller0>
      <drive0><pathname type="string">E:\gone.vhdx</pathname><type type="string">VHD</type></drive0>
    </controller0>
  </_d7a36e9b-9256-4f0d-be2c-3a13887f7b03_>
  <global_settings>
    <power><host_shutdown><action type="integer">2</action></host_shutdown><host_startup><action type="integer">2</action></host_startup></power>
  </global_settings>
  <manifest><vdev001><name type="string">Synthetic Ethernet Port</name></vdev001><size type="integer">1</size></manifest>
  <properties>
    <creation_time type="bytes">j3iz2977zwE=</creation_time>
    <name type="string">Windows XP &#252;ber</name>
    <notes type="string"/>
    <subtype type="integer">0</subtype>
  </properties>
  <settings>
    <memory><bank>
      <dynamic_memory_enabled type="bool">True</dynamic_memory_enabled>
      <limit type="integer">1048576</limit><priority type="integer">8000</priority>
      <reservation type="integer">512</reservation><size type="integer">1024</size>
    </bank></memory>
    <processors><count type="integer">2</count><weight type="integer">50</weight></processors>
  </settings>
</configuration>"#;

struct Folder(PathBuf);
impl Folder {
    fn new(name: &str) -> Self {
        let p = std::env::temp_dir().join(format!("boxolotl-hyperv-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(p.join("Virtual Machines")).unwrap();
        fs::create_dir_all(p.join("Virtual Hard Disks")).unwrap();
        fs::create_dir_all(p.join("Snapshots")).unwrap();
        fs::write(p.join("Virtual Hard Disks/system.vhdx"), "disk").unwrap();
        Self(p)
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn check_old_machine(f: &Found, folder: &Path) {
    let c = &f.config;
    assert_eq!(c.name, "Windows XP über");
    assert_eq!((c.guest, c.engine, c.arch, &c.boot), (GuestOs::Windows, EngineKind::Qemu, GuestArch::X86_64, &Boot::Bios));
    assert_eq!((c.processor.count, c.processor.weight), (2, 50));
    let m = &c.memory;
    assert_eq!((m.startup_mib, m.minimum_mib, m.maximum_mib, m.weight, m.dynamic), (1024, 512, 4096, 80, true));
    assert_eq!((c.automation.start, c.automation.stop), (StartAction::Always, StopAction::ShutDown));
    assert!(!c.integration.shutdown && !c.integration.guest_files && c.integration.heartbeat);
    assert_eq!(c.serial, Some(SerialPort::Socket { path: "serial.sock".into() }));
    let d: Vec<_> = c.drives.iter().map(|d| (d.kind, d.bus, d.max_iops)).collect();
    assert_eq!(d, [(DriveKind::Hard, Bus::Ide, Some(500)), (DriveKind::Dvd, Bus::Ide, None)]);
    assert_eq!(f.disks, [(0, folder.join("Virtual Hard Disks/system.vhdx"))]);
    assert_eq!((c.nics.len(), c.nics[0].mac.as_str(), c.nics[0].legacy), (1, "00:15:5d:01:07:dc", true));
    assert_eq!(f.switches, [Some("Office & Lab".to_owned())]);
    assert_eq!(c.nics[0].policy, PortPolicy { vlan: Some(10), ..Default::default() });
    for word in ["E:\\gone.vhdx", "serial.sock"] {
        assert!(f.issues.iter().any(|i| i.contains(word)), "{word} is missing in {:?}", f.issues);
    }
    c.validate().unwrap();
}

#[test]
fn reads_a_generation_1_machine_from_xml() {
    let t = Folder::new("xml");
    let wide: Vec<u8> = [0xff, 0xfe].into_iter().chain(XML.encode_utf16().flat_map(u16::to_le_bytes)).collect();
    let file = t.0.join("Virtual Machines/old.xml");
    fs::write(&file, wide).unwrap();
    fs::write(t.0.join("Snapshots/snap.xml"), XML).unwrap();
    fs::write(t.0.join("Virtual Machines/note.xml"), "<note>hello</note>").unwrap();
    assert_eq!(machines(&t.0), std::slice::from_ref(&file));
    check_old_machine(&inspect(&file, Hints::default()).unwrap(), &t.0);
}

/// Lays a tree out like the binary store: every level in a table of its own,
/// long texts outside of the tables, and an outdated copy of one table.
fn write_vmcx(root: &Value) -> Vec<u8> {
    struct Out {
        tables: Vec<Vec<u8>>,
        files: Vec<(usize, usize, Vec<u8>)>,
        order: u32,
    }
    fn add(o: &mut Out, table: usize, parent: (u16, u32), name: &str, v: &Value) {
        let (kind, mut data): (u8, Vec<u8>) = match v {
            Value::Node(_) => (9, vec![0; 12]),
            Value::Int(n) => (3, n.to_le_bytes().to_vec()),
            Value::Bool(b) => (8, u32::from(*b).to_le_bytes().to_vec()),
            Value::Text(t) => {
                let t: Vec<u8> = t.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
                (6, [(t.len() as u32).to_le_bytes().to_vec(), t].concat())
            }
            Value::Bytes(b) => (7, [&(b.len() as u32).to_le_bytes(), &b[..]].concat()),
            Value::Other => (5, vec![0; 8]),
        };
        while o.tables.len() <= table {
            let index = o.tables.len() as u16 + 1;
            o.tables.push([[2, 0].as_slice(), &index.to_le_bytes(), &[7, 0, 0, 0, 0, 0]].concat());
        }
        let at = o.tables[table].len();
        let outside = data.len() > 40 && kind == 6;
        if outside {
            let text = data.split_off(4);
            o.files.push((table, at + 21 + name.len() + 1 + 4, text));
            data.extend([0; 8]);
        }
        o.order += 1;
        let t = &mut o.tables[table];
        t.extend([kind, u8::from(outside)]);
        // Entries are often longer than what is in them.
        t.extend(((21 + name.len() + 1 + data.len() + 5) as u32).to_le_bytes());
        t.extend(parent.0.to_le_bytes());
        t.extend(parent.1.to_le_bytes());
        t.extend([0; 4]);
        t.extend(o.order.to_le_bytes());
        t.push(name.len() as u8 + 1);
        t.extend(name.as_bytes());
        t.push(0);
        t.extend(data);
        t.extend([0xee; 5]);
        // An entry that was deleted.
        let gone = [&[1, 0][..], &40u32.to_le_bytes(), &[0xcc; 34]].concat();
        t.extend(gone);
        for (n, v) in v.children() {
            add(o, table + 1, (table as u16 + 1, at as u32), n, v);
        }
    }
    let mut o = Out { tables: Vec::new(), files: Vec::new(), order: 0 };
    for (n, v) in root.children() {
        add(&mut o, 0, (0, 0), n, v);
    }
    let mut f = vec![0u8; 0x4000];
    for (at, sequence) in [(0usize, 5u16), (0x1000, 4)] {
        f[at..at + 4].copy_from_slice(&0x0128_2014u32.to_le_bytes());
        f[at + 8..at + 10].copy_from_slice(&sequence.to_le_bytes());
        f[at + 10..at + 14].copy_from_slice(&0x400u32.to_le_bytes());
        f[at + 26..at + 34].copy_from_slice(&0x3000u64.to_le_bytes());
    }
    f[0x3000..0x3004].copy_from_slice(&0x0111_0003u32.to_le_bytes());
    let mut objects: Vec<(u8, u64, u32, u8)> = vec![(4, 0x9999, 5, 0)];
    for (table, at, text) in &o.files {
        let place = f.len() as u64;
        o.tables[*table][*at..*at + 8].copy_from_slice(&place.to_le_bytes());
        objects.push((3, place, text.len() as u32, 1));
        f.extend(text);
    }
    let mut old = o.tables[1].clone();
    old[4] = 6;
    old.truncate(60);
    for t in o.tables.iter().chain([&old]) {
        objects.push((2, f.len() as u64, t.len() as u32, 1));
        f.extend(t);
    }
    // The second half of the objects is in a second table.
    let second = objects.split_off(objects.len() / 2);
    objects.push((1, f.len() as u64, 0x1000, 1));
    for (at, list) in [(Some(0x2000), objects), (None, second)] {
        let mut b = 0x0111_0001u32.to_le_bytes().to_vec();
        b.extend((list.len() as u32).to_le_bytes());
        for (kind, offset, size, used) in list {
            b.push(kind);
            b.extend([0; 4]);
            b.extend(offset.to_le_bytes());
            b.extend(size.to_le_bytes());
            b.push(used);
        }
        match at {
            Some(at) => f[at..at + b.len()].copy_from_slice(&b),
            None => f.extend(b),
        }
    }
    f
}

#[test]
fn reads_the_same_machine_from_the_binary_store() {
    let t = Folder::new("vmcx");
    let root = read_xml(XML).unwrap();
    let data = write_vmcx(&root);
    let (again, dirty) = read_vmcx(&data).unwrap();
    assert_eq!(again, root);
    assert!(!dirty);
    let file = t.0.join("Virtual Machines/7E1E2B8A.vmcx");
    fs::write(&file, &data).unwrap();
    check_old_machine(&inspect(&file, Hints::default()).unwrap(), &t.0);

    // Cut or changed files give an error or other values, but never a crash.
    for n in (0..data.len()).step_by(97) {
        let _ = read_vmcx(&data[..n]);
        let mut bad = data.clone();
        bad[n] ^= 0xff;
        let _ = read_vmcx(&bad);
    }
}

#[test]
fn reads_a_generation_2_machine() {
    let t = Folder::new("gen2");
    let xml = XML
        .replace("<subtype type=\"integer\">0", "<subtype type=\"integer\">1")
        .replace("Windows XP &#252;ber", "web-ubuntu")
        .replace("<settings>", "<security><settings><tpm_enabled type=\"bool\">True</tpm_enabled></settings></security><settings>")
        .replace(
            "<global_settings>",
            "<_ac6b8dc1-3257-4a70-b1b2-a9c9215659ad_><secure_boot_enabled type=\"bool\">True</secure_boot_enabled>\
             </_ac6b8dc1-3257-4a70-b1b2-a9c9215659ad_><global_settings>",
        );
    let file = t.0.join("Virtual Machines/new.xml");
    fs::write(&file, xml).unwrap();
    let f = inspect(&file, Hints::default()).unwrap();
    let c = &f.config;
    assert_eq!((c.guest, c.engine, &c.boot), (GuestOs::Linux, EngineKind::Qemu, &Boot::Efi));
    assert_eq!((c.security.secure_boot, c.security.tpm), (true, true));
    assert_eq!((c.drives[0].bus, c.nics[0].legacy), (Bus::Virtio, false));
    c.validate().unwrap();
    // The user knows better: Windows, on an ARM computer.
    let hints = Hints { guest: Some(GuestOs::Windows), arch: Some(GuestArch::Arm64) };
    let c = inspect(&file, hints).unwrap().config;
    assert_eq!((c.arch, c.drives[0].bus, c.security.secure_boot), (GuestArch::Arm64, Bus::Nvme, false));
    c.validate().unwrap();
}

/// What exports of Windows 11 (build 26300) had that older ones did not, or
/// that we had expected to be somewhere else. Two machines in one.
#[test]
fn reads_what_todays_exports_contain() {
    let adapter = |id: &str, name: &str, mac: &str, rules: &str| {
        format!(
            "<_{id}_><Connection><AltSwitchName type=\"string\">Lab</AltSwitchName>{rules}</Connection>\
             <FriendlyName type=\"string\">{name}</FriendlyName><IsConnected type=\"bool\">{}</IsConnected>\
             <MacAddress type=\"string\">{mac}</MacAddress></_{id}_>",
            name != "Third"
        )
    };
    let rule = |id: &str, data: &[u8]| {
        let data = crate::agent::base64(data);
        format!("<Feature_{id}><Setting_1><Data type=\"bytes\">{data}</Data></Setting_1></Feature_{id}>")
    };
    let (vlan, speed, guards) =
        ("952C5004-4465-451C-8CB8-FA9AB382B773", "24AD3CE1-69BD-4978-B2AC-DAAD389D699C", "776E0BA7-94A1-41C8-8F28-951F524251B5");
    let mut limit = [0; 40];
    limit[16..20].copy_from_slice(&50_000_000u32.to_le_bytes());
    let first = rule(vlan, &[1, 0, 0, 0, 10, 0, 0, 0]) + &rule(speed, &limit) + &rule(guards, &[1, 0, 1, 2]);
    let second = rule(vlan, &[2, 0, 0, 0, 0, 0, 1, 0]);
    let card = |n: u32, on: &str, mac: &[u8]| {
        format!(
            "<ethernet_card{n}><Connection><AltSwitchName type=\"string\">Lab</AltSwitchName></Connection>\
             <friendly_name type=\"string\">Older {n}</friendly_name><is_attached type=\"bool\">{on}</is_attached>\
             <mac_address type=\"bytes\">{}</mac_address></ethernet_card{n}>",
            crate::agent::base64(mac)
        )
    };
    let listed = |n: u32, id: &str| format!("<vdev{n:03}><instance type=\"string\">{id}</instance></vdev{n:03}>");
    let xml = format!(
        "<configuration>{}{}{}<_718032da-6efb-4ef4-8152-9a2fbda945bf_>{}{}</_718032da-6efb-4ef4-8152-9a2fbda945bf_>\
         <_8f0d2762-0b00-4e04-af4f-19010527cb93_><controller0><drive0><pathname type=\"string\">E:\\work\\floppy.vfd</pathname>\
         <type type=\"string\">VFD</type></drive0></controller0></_8f0d2762-0b00-4e04-af4f-19010527cb93_>\
         <_ac6b8dc1-3257-4a70-b1b2-a9c9215659ad_><secure_boot_enabled type=\"bool\">True</secure_boot_enabled>\
         </_ac6b8dc1-3257-4a70-b1b2-a9c9215659ad_>\
         <global_settings><power><host_startup><action type=\"integer\">2</action><delay type=\"integer\">300000000</delay>\
         </host_startup></power><snapshots><enable_automatic type=\"bool\">True</enable_automatic>\
         <user_type type=\"integer\">5</user_type></snapshots></global_settings>\
         <manifest>{}{}{}{}<vdev005><name type=\"string\">Microsoft Virtual TPM Device</name></vdev005></manifest>\
         <properties><last_powered_off_time type=\"integer\">134433124652401678</last_powered_off_time>\
         <last_powered_on_time type=\"integer\">134433124808146509</last_powered_on_time>\
         <name type=\"string\">Debian</name><subtype type=\"integer\">1</subtype></properties>\
         <settings><processors><nested_virtualization><enabled type=\"bool\">True</enabled></nested_virtualization></processors>\
         </settings></configuration>",
        adapter("71daa806-95c2-4f7b-8b2e-22c4f5a04824", "Third", "00-00-00-00-00-00", ""),
        adapter("7a11d3d4-3cdc-4189-997c-c504f61c14c1", "First", "00-15-5D-0A-0B-0C", &first),
        adapter("8b0f4116-2c7f-4bbd-8249-0a44fde63642", "Second", "00-15-5D-0A-0B-0D", &second),
        card(0, "True", &[0, 0x15, 0x5d, 0x0a, 0x64, 0]),
        card(1, "False", &[0; 6]),
        listed(1, "7A11D3D4-3CDC-4189-997C-C504F61C14C1"),
        listed(2, "8b0f4116-2c7f-4bbd-8249-0a44fde63642"),
        listed(3, "71daa806-95c2-4f7b-8b2e-22c4f5a04824"),
        listed(4, "718032da-6efb-4ef4-8152-9a2fbda945bf"),
    );
    let t = Folder::new("today");
    let file = t.0.join("Virtual Machines/today.vmcx");
    fs::write(&file, write_vmcx(&read_xml(&xml).unwrap())).unwrap();
    let f = inspect(&file, Hints::default()).unwrap();
    let c = &f.config;
    assert!(!c.security.tpm && c.processor.nested);
    assert_eq!(c.automation.start_delay_s, 30);
    assert_eq!(c.checkpoints, CheckpointPolicy { enabled: true, kind: CheckpointKind::Standard, automatic: true });
    let nics: Vec<_> = c.nics.iter().map(|n| (n.name.as_str(), n.legacy)).collect();
    assert_eq!(nics, [("First", false), ("Second", false), ("Third", false), ("Older 0", true)]);
    assert_eq!((c.nics[0].mac.as_str(), c.nics[3].mac.as_str()), ("00:15:5d:0a:0b:0c", "00:15:5d:0a:64:00"));
    let rules = PortPolicy { vlan: Some(10), max_mbps: Some(50), allow_mac_spoofing: true, router_guard: true, mirroring: Mirroring::Source, ..Default::default() };
    assert_eq!((&c.nics[0].policy, &c.nics[1].policy), (&rules, &PortPolicy::default()));
    let lab = Some("Lab".to_owned());
    assert_eq!(f.switches, [lab.clone(), lab.clone(), None, lab]);
    for word in ["\"Second\" carried several VLANs", "floppy.vfd", "power failure"] {
        assert!(f.issues.iter().any(|i| i.contains(word)), "{word} is missing in {:?}", f.issues);
    }
    c.validate().unwrap();
}

#[test]
fn says_when_a_machine_was_saved() {
    let t = Folder::new("saved");
    let file = t.0.join("Virtual Machines/old.xml");
    fs::write(&file, XML).unwrap();
    let told = || inspect(&file, Hints::default()).unwrap().issues.iter().any(|i| i.contains("power failure"));
    fs::write(file.with_extension("VMRS"), vec![0; 50_000]).unwrap();
    assert!(!told());
    fs::write(file.with_extension("VMRS"), vec![0; 2 << 20]).unwrap();
    assert!(told());
}

#[test]
fn names_disks_without_the_id_of_a_checkpoint() {
    let name = |p: &str| disk_name(Path::new(p));
    assert_eq!(name("a/start_2F8012B6-2187-4E1C-AB6C-26F4D8554CE2.avhdx"), "start");
    assert_eq!(name("a/my_disk_2F8012B6-2187-4E1C-AB6C-26F4D8554CE2.AVHD"), "my_disk");
    assert_eq!(name("a/start_2F8012B6-2187-4E1C-AB6C-26F4D8554CE2.vhdx"), "start_2F8012B6-2187-4E1C-AB6C-26F4D8554CE2");
    assert_eq!(name("a/my_disk.avhdx"), "my_disk");
}
