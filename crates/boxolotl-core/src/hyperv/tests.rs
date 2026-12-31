use super::*;

/// The structure of a real export (Windows Server 2012 R2), with other names.
const XML: &str = r#"<?xml version="1.0" encoding="UTF-16" standalone="yes"?>
<configuration>
  <_55225880-49c0-4438-9ce2-5a01402fd8cb_>
    <Connection>
      <AltSwitchName type="string">Office &amp; Lab</AltSwitchName>
      <Feature_952C5004-4465-451C-8CB8-FA9AB382B773><Flags type="integer">0</Flags></Feature_952C5004-4465-451C-8CB8-FA9AB382B773>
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
    for word in ["E:\\gone.vhdx", "VLAN", "serial.sock"] {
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
            Value::Other => (7, vec![0; 4]),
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
    // Bytes are not kept, everything else has to survive.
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
        .replace("<manifest>", "<manifest><vdev002><name type=\"string\">Microsoft Virtual TPM Device</name></vdev002>")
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
