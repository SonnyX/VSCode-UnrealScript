use uc_crash::*;

const LOG: &str = "Log: Log file open, 11/23/26 16:38:09\r
[0001.00] Log: LoadMap: DM-Harbor?Name=Player\r
[0260.61] ScriptWarning: Accessed None 'TowerInternals'\r
\tMyBuilding_Hangar DM-Harbor.TheWorld:PersistentLevel.MyBuilding_Hangar_4\r
\tFunction MyGame.MyBuilding_Hangar:IsDestroyed:000B\r
[0260.62] ScriptWarning: Accessed None 'TowerInternals'\r
\tMyBuilding_Hangar DM-Harbor.TheWorld:PersistentLevel.MyBuilding_Hangar_4\r
\tFunction MyGame.MyBuilding_Hangar:IsDestroyed:000B\r
[0260.62] ScriptWarning: WARN: Map not registered yet: Harbor\r
\tMyGFxScoreboard Transient.MyGFxScoreboard_0\r
\tFunction MyGame.MyGFxScoreboard:Dying.GetMapFriendlyName:0261\r
[0263.10] Log: === Critical error: ===\r
Fatal error!\r
\r
Address = 0x80a74be5 (filename not found) [in C:\\MyGame\\Binaries\\Win64\\UDK.exe]\r
Address = 0x803cc16f (filename not found) [in C:\\MyGame\\Binaries\\Win64\\UDK.exe]\r
Address = 0x803cf17e (filename not found) [in C:\\MyGame\\Binaries\\Win64\\UDK.exe]\r
Address = 0x803cc2b0 (filename not found) [in C:\\MyGame\\Binaries\\Win64\\UDK.exe]\r
Address = 0x803cf17e (filename not found) [in C:\\MyGame\\Binaries\\Win64\\UDK.exe]\r
Address = 0x803cc2b0 (filename not found) [in C:\\MyGame\\Binaries\\Win64\\UDK.exe]\r
";

#[test]
fn log_warnings_and_critical() {
    let l = log::parse(LOG);
    assert_eq!(l.opened, Some((2026, 11, 23, 16, 38, 9)));
    assert_eq!(l.map.as_deref(), Some("DM-Harbor"));
    assert_eq!(l.warnings.len(), 3);
    let f = l.warnings[2].function.as_ref().unwrap();
    assert_eq!((f.class.as_str(), f.state.as_deref(), f.func.as_str(), f.offset), ("MyGFxScoreboard", Some("Dying"), "GetMapFriendlyName", Some(0x261)));
    assert!(l.crashed);
    assert_eq!(l.crash_time, Some(263.10));
    assert_eq!(l.addresses.len(), 6);
    assert_eq!(log::recurring(&l.addresses).len(), 2);
}

/// a tiny x64 minidump: exception (AV read of 0x598), one module, one thread whose stack holds
/// two return addresses into it
fn tiny_dump() -> Vec<u8> {
    let mut b = vec![0u8; 0x1000];
    let w32 = |b: &mut Vec<u8>, o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    let w64 = |b: &mut Vec<u8>, o: usize, v: u64| b[o..o + 8].copy_from_slice(&v.to_le_bytes());
    b[0..4].copy_from_slice(b"MDMP");
    w32(&mut b, 8, 3); // streams
    w32(&mut b, 12, 0x20); // directory
    let base = 0x7ff6_801c_0000u64;
    // directory: modules at 0x100, threads at 0x300, exception at 0x400
    for (i, (k, rva)) in [(4u32, 0x100u32), (3, 0x300), (6, 0x400)].iter().enumerate() {
        w32(&mut b, 0x20 + i * 12, *k);
        w32(&mut b, 0x20 + i * 12 + 4, 0x40);
        w32(&mut b, 0x20 + i * 12 + 8, *rva);
    }
    w32(&mut b, 0x100, 1);
    w64(&mut b, 0x104, base);
    w32(&mut b, 0x104 + 8, 0x3a0_9000);
    w32(&mut b, 0x104 + 20, 0x200); // name
    let name: Vec<u8> = "C:\\MyGame\\Binaries\\Win64\\UDK.exe".encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
    w32(&mut b, 0x200, name.len() as u32);
    b[0x204..0x204 + name.len()].copy_from_slice(&name);
    // thread 7: stack at 0x1000_0000, 0x40 bytes at rva 0x600, context at 0x700
    w32(&mut b, 0x300, 1);
    w32(&mut b, 0x304, 7);
    w64(&mut b, 0x304 + 24, 0x1000_0000);
    w32(&mut b, 0x304 + 32, 0x40);
    w32(&mut b, 0x304 + 36, 0x600);
    w32(&mut b, 0x304 + 44, 0x700);
    w64(&mut b, 0x600, base + 0x20c16f);
    w64(&mut b, 0x608, 0x1234);
    w64(&mut b, 0x610, base + 0x20f17e);
    w64(&mut b, 0x618, base + 0x20c16f);
    w64(&mut b, 0x700 + 0x98, 0x1000_0000);
    w64(&mut b, 0x700 + 0xF8, base + 0x8b4be5);
    // exception
    w32(&mut b, 0x400, 7);
    w32(&mut b, 0x408, 0xC000_0005);
    w64(&mut b, 0x408 + 16, base + 0x8b4be5);
    w32(&mut b, 0x408 + 24, 2);
    w64(&mut b, 0x408 + 32, 0);
    w64(&mut b, 0x408 + 40, 0x598);
    w32(&mut b, 0x400 + 8 + 152 + 4, 0x700);
    b
}

#[test]
fn dump_exception_and_stack() {
    let d = dump::parse(&tiny_dump()).unwrap();
    assert_eq!(d.exception_code, 0xC000_0005);
    assert_eq!(d.access, Some((0, 0x598)));
    assert_eq!(d.symbolize(d.exception_address), "UDK.exe+0x8b4be5");
    assert_eq!(d.stack.len(), 3);
    assert_eq!(log::recurring(&d.stack).len(), 1);
}

#[test]
fn report_links_and_verdict() {
    let dir = std::env::temp_dir().join(format!("uc-crash-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let dmp = dir.join("unreal-v12791-2026.11.23-16.38.09.dmp");
    std::fs::write(&dmp, tiny_dump()).unwrap();
    std::fs::write(dir.join("Launch-backup-2026.11.23-17.14.42.log"), LOG).unwrap();
    std::fs::write(dir.join("Launch.log"), "Log: Log file open, 11/23/26 17:14:42\n").unwrap();
    let r = Report::open(&[dmp]).unwrap();
    assert!(r.log_path.as_ref().unwrap().to_string_lossy().contains("17.14.42"));
    let md = r.markdown(
        &|f, name| (f.func == "IsDestroyed" && name == Some("TowerInternals")).then(|| Location { path: "MyBuilding_Hangar.uc".into(), line: 41 }),
        &|l| format!("{}#L{}", l.path.display(), l.line + 1),
    );
    assert!(md.contains("## Likely script-related"), "{}", md);
    assert!(md.contains("(MyBuilding_Hangar.uc#L42)"));
    assert!(md.contains("UDK.exe+0x8b4be5"));
    // the log's 32-bit addresses become module offsets with the dump's base
    assert!(md.contains("UDK.exe+0x20c16f"));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn render_thread_crash_printed_twice() {
    let t = "Log: Log file open, 11/23/26 16:37:24\n[0019.79] Log: last line\n[0025.19] Critical: appError called: Rendering thread exception:\nFatal error!\nAddress = 0x818805e4 (filename not found)\nAddress = 0x6530af08 (filename not found)\nAddress = 0x6530af08 (filename not found)\n[0025.19] Critical: Windows GetLastError: ok\n[0025.19] Log: === Critical error: ===\nRendering thread exception:\nFatal error!\nAddress = 0x818805e4 (filename not found)\nAddress = 0x6530af08 (filename not found)\nAddress = 0x6530af08 (filename not found)\n";
    let l = log::parse(t);
    assert_eq!(l.addresses.len(), 3);
    assert_eq!(l.last_lines.last().map(|s| s.as_str()), Some("[0019.79] Log: last line"));
    let r = Report { dump_path: None, log_path: None, dump: None, log: Some(l), notes: vec![] };
    let (v, why) = r.verdict();
    assert_eq!(v, "No sign of UnrealScript involvement");
    assert!(!why.iter().any(|w| w.contains("re-entered")));
    let md = r.markdown(&|_, _| None, &|_| String::new());
    assert!(md.contains("0x6530af08  (2 frames)"), "{}", md);
}
