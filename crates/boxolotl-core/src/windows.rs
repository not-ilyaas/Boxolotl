//! A small disc that helps Windows in a virtual machine.
//!
//! Windows Setup looks for an answer file called `Autounattend.xml` on every
//! disc. Ours leaves all questions to the person and does four things:
//!
//! - It turns off the check for a TPM, Secure Boot and a known processor. QEMU
//!   has no Secure Boot for ARM guests, and usually no TPM that works there.
//!   Microsoft does not support Windows 11 without them, so this only happens
//!   when [`crate::model::Security::skip_windows_check`] says so.
//! - It installs the driver of the network adapter, if a disc with the virtio
//!   drivers is in one of the drives. The last part of Setup wants a network.
//! - It puts the driver of the larger screen next to Windows' own ones, where it
//!   waits for [`crate::model::Display::virtio`].
//! - It installs the driver of the serial ports, for the shared clipboard.
//!
//! For a Windows that is already installed, scripts on the disc do the last two.
//! They also install a small helper each. One makes Windows follow a new size of
//! the screen while it runs. The driver alone only learns of it, and its own
//! helper finds no screen on ARM. The other shares the clipboard. Both are ours,
//! and Windows builds them from the source on the disc: Boxolotl brings no program
//! for Windows.

use crate::disk::iso;
use crate::model::GuestArch;

/// Setup's own switches for tests in a lab. The checks for memory and space stay
/// on, because a machine can pass them.
const CHECKS: [&str; 3] = ["BypassTPMCheck", "BypassSecureBootCheck", "BypassCPUCheck"];

/// The disc for a guest with this processor.
pub fn disc(arch: GuestArch, skip_check: bool) -> Vec<u8> {
    let (answers, script, clipboard, remove) = (answers(arch), script(arch), clipboard_script(arch), remove_script());
    let mut files: Vec<(&str, &[u8])> = vec![
        ("Install screen driver.cmd", script.as_bytes()),
        (HELPER, include_bytes!("windows/screen.cs")),
        ("Install clipboard.cmd", clipboard.as_bytes()),
        ("Remove clipboard.cmd", remove.as_bytes()),
        (CLIPBOARD_HELPER, CLIPBOARD_SOURCE.as_bytes()),
    ];
    if skip_check {
        files.push(("Autounattend.xml", answers.as_bytes()));
    }
    iso::with_files("Boxolotl", &files)
}

/// The source of the helper for the size of the screen.
const HELPER: &str = "BoxolotlScreen.cs";

/// The helper for the shared clipboard.
const CLIPBOARD_HELPER: &str = "BoxolotlClipboard.cs";
const CLIPBOARD_SOURCE: &str = include_str!("windows/clipboard.cs");
/// Its version. With a higher one, Boxolotl offers the installation again.
pub const CLIPBOARD_VERSION: u32 = 2;
/// The serial port that it opens in the guest.
pub const CLIPBOARD_PORT: &str = "app.boxolotl.clipboard.0";
/// The task that starts it.
const CLIPBOARD_TASK: &str = "Boxolotl clipboard";

/// How Windows calls this processor in answer files. The driver disc names its
/// folders the same way.
fn processor(arch: GuestArch) -> &'static str {
    match arch {
        GuestArch::Arm64 => "arm64",
        GuestArch::X86_64 => "amd64",
    }
}

/// Where the disc with the virtio drivers can be. Nobody knows its letter.
const LETTERS: &str = "D E F G H I J K";

fn screen_driver(arch: GuestArch) -> String {
    format!("viogpudo\\w11\\{0}\\viogpudo.inf", processor(arch))
}

fn serial_driver(arch: GuestArch) -> String {
    format!("vioserial\\w11\\{0}\\vioser.inf", processor(arch))
}

/// These run in the new system before the first questions. It is fine when there
/// is no disc with drivers.
fn drivers(arch: GuestArch) -> [String; 3] {
    let network = format!("NetKVM\\w11\\{}\\netkvm.inf", processor(arch));
    // The machine has no such screen yet, so there is nothing to install now.
    [(network, " /install"), (screen_driver(arch), ""), (serial_driver(arch), " /install")].map(|(file, install)| {
        format!("cmd /c for %d in ({LETTERS}) do if exist %d:\\{file} pnputil /add-driver %d:\\{file}{install}")
    })
}

/// How a script begins that needs the rights of an administrator.
fn permission(title: &str) -> String {
    format!(
        "@echo off\n\
         title {title}\n\
         fltmc >nul 2>&1\n\
         if not errorlevel 1 goto allowed\n\
         echo Windows now asks for permission. Please choose Yes.\n\
         powershell -NoProfile -Command \"Start-Process -FilePath '%~f0' -Verb RunAs\"\n\
         exit /b\n\
         \n\
         :allowed\n"
    )
}

/// Goes on at `found` with the place of a driver, or ends.
fn find_driver(file: &str) -> String {
    format!(
        "set \"driver=\"\n\
         for %%d in ({LETTERS}) do if exist %%d:\\{file} set \"driver=%%d:\\{file}\"\n\
         if defined driver goto found\n\
         echo The disc with the drivers is not in this machine.\n\
         echo In Boxolotl, open its settings, Disks, and choose virtio-win.iso for a DVD drive.\n\
         echo Then run this again.\n\
         goto end\n\
         \n\
         :found\n"
    )
}

/// Shares the clipboard of a Windows that is already installed. The helper needs
/// the rights of an administrator for the port, and only a task can start it with
/// them and without a question. Windows translates the name of the group.
fn clipboard_script(arch: GuestArch) -> String {
    let (begin, find) = (permission("Shared clipboard for Boxolotl"), find_driver(&serial_driver(arch)));
    format!(
        "{begin}{find}\
         pnputil /add-driver \"%driver%\" /install\n\
         rem 259: it is already there. 3010: restart first. Both are fine.\n\
         if not \"%errorlevel%\"==\"0\" if not \"%errorlevel%\"==\"259\" if not \"%errorlevel%\"==\"3010\" goto nodriver\n\
         \n\
         echo Building the helper for the clipboard...\n\
         set \"home=%ProgramFiles%\\Boxolotl\"\n\
         set \"tool=%home%\\BoxolotlClipboard.exe\"\n\
         set \"log=%LocalAppData%\\Boxolotl\\clipboard.log\"\n\
         taskkill /f /im BoxolotlClipboard.exe >nul 2>&1 && ping -n 2 127.0.0.1 >nul\n\
         if not exist \"%home%\" mkdir \"%home%\"\n\
         if exist \"%tool%\" del \"%tool%\"\n\
         powershell -NoProfile -Command \"Add-Type -Path '%~dp0{CLIPBOARD_HELPER}' -ReferencedAssemblies System.Drawing,System.Windows.Forms \
         -OutputAssembly '%tool%' -OutputType WindowsApplication\"\n\
         if not exist \"%tool%\" goto nohelper\n\
         powershell -NoProfile -Command \"$ErrorActionPreference = 'Stop'; \
         $all = (New-Object Security.Principal.SecurityIdentifier 'S-1-5-32-544').Translate([Security.Principal.NTAccount]).Value; \
         $who = New-ScheduledTaskPrincipal -GroupId $all -RunLevel Highest; \
         $how = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero) \
         -MultipleInstances Parallel -Priority 5; \
         $null = Register-ScheduledTask -TaskName '{CLIPBOARD_TASK}' -Force -Principal $who -Settings $how \
         -Trigger (New-ScheduledTaskTrigger -AtLogOn) -Action (New-ScheduledTaskAction -Execute '%tool%')\"\n\
         if errorlevel 1 goto notask\n\
         \n\
         if exist \"%log%\" del \"%log%\"\n\
         start \"\" \"%tool%\"\n\
         echo Waiting for Boxolotl...\n\
         for /l %%i in (1,1,20) do (\n\
         ping -n 2 127.0.0.1 >nul\n\
         findstr /c:\"connected to Boxolotl\" \"%log%\" >nul 2>&1 && goto shared\n\
         )\n\
         echo.\n\
         echo The helper runs, but Boxolotl does not answer yet.\n\
         echo   1. Restart Windows.\n\
         echo   2. If that does not help, shut Windows down. In Boxolotl, open the machine's\n\
         echo      settings, Screen and sound, and turn on Share the clipboard.\n\
         echo The helper notes what it does in %log%\n\
         goto end\n\
         \n\
         :shared\n\
         echo.\n\
         echo The clipboard is shared. What you copy on the Mac can be pasted here,\n\
         echo and the other way round, while you use the window of this machine.\n\
         goto end\n\
         \n\
         :nodriver\n\
         echo.\n\
         echo Windows did not take the driver, so the clipboard cannot be shared.\n\
         goto end\n\
         \n\
         :nohelper\n\
         echo.\n\
         echo Windows could not build the helper, so the clipboard cannot be shared.\n\
         goto end\n\
         \n\
         :notask\n\
         echo.\n\
         echo Windows did not accept the task that starts the helper.\n\
         \n\
         :end\n\
         echo.\n\
         pause\n"
    )
    .replace('\n', "\r\n")
}

/// Undoes it. The driver stays, because other programs may use it too.
fn remove_script() -> String {
    let begin = permission("Shared clipboard for Boxolotl");
    format!(
        "{begin}\
         schtasks /delete /tn \"{CLIPBOARD_TASK}\" /f >nul 2>&1\n\
         taskkill /f /im BoxolotlClipboard.exe >nul 2>&1 && ping -n 2 127.0.0.1 >nul\n\
         if exist \"%ProgramFiles%\\Boxolotl\\BoxolotlClipboard.exe\" del \"%ProgramFiles%\\Boxolotl\\BoxolotlClipboard.exe\"\n\
         if exist \"%LocalAppData%\\Boxolotl\\clipboard.log\" del \"%LocalAppData%\\Boxolotl\\clipboard.log\"\n\
         set \"pictures=%LocalAppData%\\Boxolotl\\Pictures\"\n\
         if exist \"%pictures%\" del /q \"%pictures%\\Picture from Mac *.png\" >nul 2>&1\n\
         rem Only goes when nothing else is in there.\n\
         if exist \"%pictures%\" rmdir \"%pictures%\" >nul 2>&1\n\
         echo The clipboard is no longer shared.\n\
         echo.\n\
         pause\n"
    )
    .replace('\n', "\r\n")
}

/// Puts the driver into a Windows that is already installed.
fn script(arch: GuestArch) -> String {
    let (begin, find) = (permission("Screen driver for Boxolotl"), find_driver(&screen_driver(arch)));
    format!(
        "{begin}{find}\
         pnputil /add-driver \"%driver%\"\n\
         rem 259: no such screen yet. 3010: restart first. Both are fine.\n\
         if not \"%errorlevel%\"==\"0\" if not \"%errorlevel%\"==\"259\" if not \"%errorlevel%\"==\"3010\" goto failed\n\
         \n\
         rem Version 15 took the helper from the driver disc, which finds no screen on ARM.\n\
         set \"home=%ProgramFiles%\\Boxolotl\"\n\
         set \"tool=%home%\\BoxolotlScreen.exe\"\n\
         set \"helper=\"\n\
         if not exist \"%home%\\vgpusrv.exe\" goto build\n\
         net stop vgpusrv >nul 2>&1\n\
         sc delete vgpusrv >nul 2>&1\n\
         taskkill /f /im viogpuap.exe >nul 2>&1\n\
         ping -n 2 127.0.0.1 >nul\n\
         del \"%home%\\vgpusrv.exe\" \"%home%\\viogpuap.exe\" >nul 2>&1\n\
         \n\
         :build\n\
         echo Building the helper for the screen size...\n\
         taskkill /f /im BoxolotlScreen.exe >nul 2>&1 && ping -n 2 127.0.0.1 >nul\n\
         if not exist \"%home%\" mkdir \"%home%\"\n\
         powershell -NoProfile -Command \"Add-Type -Path '%~dp0{HELPER}' -OutputAssembly '%tool%' -OutputType WindowsApplication\"\n\
         if errorlevel 1 goto ready\n\
         if not exist \"%tool%\" goto ready\n\
         reg add HKLM\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Run /v BoxolotlScreen /t REG_SZ /d \"\\\"%tool%\\\"\" /f >nul\n\
         if errorlevel 1 goto ready\n\
         rem Explorer starts it without the rights of an administrator.\n\
         explorer \"%tool%\"\n\
         ping -n 4 127.0.0.1 >nul\n\
         tasklist /fi \"imagename eq BoxolotlScreen.exe\" | \"%SystemRoot%\\System32\\find.exe\" /i \"BoxolotlScreen.exe\" >nul\n\
         if not errorlevel 1 set \"helper=yes\"\n\
         \n\
         :ready\n\
         echo.\n\
         echo The driver is ready.\n\
         if defined helper echo You can change the screen size in Boxolotl while Windows runs.\n\
         if not defined helper echo The helper for the screen size did not start. A new size waits for the next start of Windows.\n\
         echo.\n\
         echo If Large screen is still off in Boxolotl:\n\
         echo   1. Shut Windows down.\n\
         echo   2. In Boxolotl, open the machine's settings, Screen and sound.\n\
         echo   3. Turn on Large screen, save, and start Windows.\n\
         goto end\n\
         \n\
         :failed\n\
         echo.\n\
         echo Windows did not take the driver. Leave Large screen off in Boxolotl.\n\
         \n\
         :end\n\
         echo.\n\
         pause\n"
    )
    .replace('\n', "\r\n")
}

fn answers(arch: GuestArch) -> String {
    let part = |name: &str, content: &str| {
        format!(
            "<component name=\"{name}\" processorArchitecture=\"{}\" publicKeyToken=\"31bf3856ad364e35\" \
             language=\"neutral\" versionScope=\"nonSxS\">\r\n{content}</component>\r\n",
            processor(arch)
        )
    };
    let run = |commands: &[String]| {
        let mut s = "<RunSynchronous>\r\n".to_owned();
        for (i, c) in commands.iter().enumerate() {
            s += "<RunSynchronousCommand wcm:action=\"add\">";
            s += &format!("<Order>{}</Order><Path>{c}</Path>", i + 1);
            s += "</RunSynchronousCommand>\r\n";
        }
        s + "</RunSynchronous>\r\n"
    };
    let checks = CHECKS.map(|c| format!("reg add HKLM\\SYSTEM\\Setup\\LabConfig /v {c} /t REG_DWORD /d 1 /f"));
    // Setup calls an answer file without a product key broken. With an empty one
    // it asks for the key, as it does without an answer file.
    let key = "<UserData><ProductKey><Key></Key></ProductKey></UserData>\r\n";
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n\
         <unattend xmlns=\"urn:schemas-microsoft-com:unattend\" \
         xmlns:wcm=\"http://schemas.microsoft.com/WMIConfig/2002/State\">\r\n\
         <settings pass=\"windowsPE\">\r\n{}</settings>\r\n\
         <settings pass=\"specialize\">\r\n{}</settings>\r\n\
         </unattend>\r\n",
        part("Microsoft-Windows-Setup", &(run(&checks) + key)),
        part("Microsoft-Windows-Deployment", &run(&drivers(arch))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answers_fit_what_setup_accepts() {
        for (arch, name) in [(GuestArch::Arm64, "arm64"), (GuestArch::X86_64, "amd64")] {
            let a = answers(arch);
            assert_eq!(a.matches(&format!("processorArchitecture=\"{name}\"")).count(), 2);
            assert_eq!(a.matches("<Order>").count(), CHECKS.len() + 3);
            for path in a.split("<Path>").skip(1).map(|p| p.split("</Path>").next().unwrap()) {
                assert!(path.len() < 260, "Setup takes 259 characters: {path}");
                // These would need another spelling in XML.
                assert!(!path.contains(['&', '<', '>', '"']), "{path}");
            }
        }
        let all = String::from_utf8_lossy(&disc(GuestArch::Arm64, true)).into_owned();
        assert!(all.contains("AUTOUNATTEND.XML;1") && all.contains("INSTALL_SCREEN_DRIVER.CMD;1"));
        assert!(all.contains("BOXOLOTLSCREEN.CS;1") && all.contains("static class Screen"));
        assert!(!String::from_utf8_lossy(&disc(GuestArch::Arm64, false)).contains("<unattend"));
        assert!(all.contains("INSTALL_CLIPBOARD.CMD;1") && all.contains("REMOVE_CLIPBOARD.CMD;1"));
        assert!(all.contains("BOXOLOTLCLIPBOARD.CS;1") && all.contains("sealed class Talk"));
        // The compiler in Windows reads files without a mark in the local code page.
        assert!(include_str!("windows/screen.cs").is_ascii() && CLIPBOARD_SOURCE.is_ascii());
        // Questions about disks and accounts stay with the person.
        assert!(!answers(GuestArch::Arm64).contains("DiskConfiguration"));
    }

    #[test]
    fn the_scripts_are_whole() {
        for s in [script(GuestArch::Arm64), clipboard_script(GuestArch::Arm64), remove_script()] {
            assert!(s.is_ascii());
            // Batch files with other line ends lose their labels.
            assert!(!s.replace("\r\n", "").contains(['\r', '\n']));
            for line in s.lines() {
                assert!(line.len() < 1500 && !line.starts_with(' '), "{line}");
                let goto = line.split("goto ").nth(1).map(|l| format!("\r\n:{l}\r\n"));
                assert!(goto.is_none_or(|l| s.contains(&l)), "{line}");
            }
        }
    }

    #[test]
    fn both_ends_of_the_clipboard_mean_the_same() {
        assert!(CLIPBOARD_SOURCE.contains(&format!(r"\\.\Global\{CLIPBOARD_PORT}")));
        assert!(CLIPBOARD_SOURCE.contains(&format!("const uint Version = {CLIPBOARD_VERSION};")));
        // The script waits for this line.
        assert!(CLIPBOARD_SOURCE.contains("Note(\"connected to Boxolotl\")"));
    }
}
