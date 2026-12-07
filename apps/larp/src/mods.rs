//! Native mod DLL/ASI loader and MFG Unlocker loader for `larp`.
//!
//! - `LARP_MFG_UNLOCKER=1` (or `true`/`on`) or `LARP_MFG_UNLOCKER_DLL=<path>`: enables the
//!   built-in native MFG unlocker (`2x`–`6x` on RTX 40 Ada / RTX 50 Blackwell) and also loads
//!   an external MFG Unlocker DLL (`winmm.dll` or `MFGUnlocker.dll`) before the D3D12 device or
//!   Streamline initializes when present (picking Streamline automatically if external proxy +
//!   Streamline files exist on RTX 30/20-series GPUs via `fg_choice`).
//! - Built-in `mods\` loader: loads every `.dll` / `.asi` in `<larp-root>\mods`, `<exe-dir>\mods`,
//!   and `%LOCALAPPDATA%\larp\mods` (deduplicated by filename). Set `LARP_NO_MODS=1` to disable.
//! - A `winmm.dll` proxy beside `larp.exe`: `winmm.dll` is delay-loaded (`build.rs`), so it is
//!   loaded here, first, by its full path, instead of while Windows starts the process (the
//!   log and the run summary say which `winmm.dll` was loaded and from where).
//! - `LARP_HOST_NAME=<file name>` (`host_name`): the main module goes by that name while all of
//!   the above load, for mods that only start in a host program they know.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Non-system `winmm.dll` proxy loaded beside `larp.exe` by [`load_winmm`].
static WINMM_PROXY: OnceLock<PathBuf> = OnceLock::new();

#[cfg(windows)]
fn load_library(path: &Path) -> Result<(), u32> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: NUL-terminated UTF-16 path.
    let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
    if handle.is_null() {
        Err(unsafe { GetLastError() })
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn load_library(_path: &Path) -> Result<(), u32> {
    Err(0)
}

/// Whether an external MFG Unlocker DLL was loaded.
#[allow(dead_code)]
pub fn mfg_loaded() -> bool {
    larp_hle::mfg::external_loaded()
}

/// Whether MFG Unlocker is asked for: `LARP_MFG_UNLOCKER=1`/`true`/`on` (the
/// environment's, or the settings menu's start option) or
/// `LARP_MFG_UNLOCKER_DLL`.
fn mfg_asked() -> bool {
    std::env::var_os("LARP_MFG_UNLOCKER_DLL").is_some_and(|v| !v.is_empty()) || larp_hle::mfg::enabled()
}

/// Where an external MFG Unlocker DLL (`winmm.dll` or `MFGUnlocker.dll`) is
/// looked for, in order: `LARP_MFG_UNLOCKER_DLL` alone when set, else the
/// `mfg` folders, falling back to a `winmm.dll` proxy beside `larp.exe`.
fn mfg_candidates() -> Vec<PathBuf> {
    if let Some(explicit) = std::env::var_os("LARP_MFG_UNLOCKER_DLL")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        return vec![explicit];
    }
    let mut dirs = Vec::new();
    let mut bin_winmm = None;
    if let Ok(exe) = std::env::current_exe() {
        if let Some(bin_dir) = exe.parent() {
            dirs.push(bin_dir.join("mfg"));
            if let Some(root) = bin_dir.parent() {
                dirs.push(root.join("mfg"));
            }
            bin_winmm = Some(bin_dir.join("winmm.dll"));
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        dirs.push(local.join("larp").join("mfg"));
        dirs.push(local.join("larp").join("mfg-unlocker"));
        dirs.push(local.join("darner").join("mfg"));
        // Darner's packaged layout uses `mfg-unlocker\` (not only `mfg\`).
        dirs.push(local.join("darner").join("mfg-unlocker"));
    }
    let mut candidates: Vec<PathBuf> = dirs
        .into_iter()
        .flat_map(|dir| [dir.join("winmm.dll"), dir.join("MFGUnlocker.dll")])
        .collect();
    if let Some(beside) = bin_winmm {
        candidates.push(beside);
    }
    candidates
}

/// What MFG Unlocker needs that is not there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Missing {
    /// Streamline's files (`larp_hle::slfg::find_runtime`).
    Streamline,
    /// The unlocker's own `winmm.dll`.
    Proxy,
    Both,
}

/// What is done about the frame generation backend at the start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FgChoice {
    /// The Streamline backend is picked for the unlocker
    /// (`larp_hle::slfg::prefer`); else the backend is as without it.
    streamline: bool,
    /// What the one warning is of, if there is one.
    warn: Option<Missing>,
}

/// The frame generation backend with MFG Unlocker. The unlocker lets DLSS
/// frame generation through only once Streamline has started; on larp's own
/// NGX path it refuses every creation (`0xBAD00001`). So with the unlocker
/// asked for (`unlocker`), no backend named by the user (`backend_named`:
/// `LARP_FG_BACKEND` is set), Streamline's files found (`streamline`) and
/// the unlocker's `winmm.dll` found (`proxy`), Streamline is picked. A
/// backend the user named stands; without the unlocker nothing is done.
/// Whatever is missing is warned of once and the backend left as it was.
fn fg_choice(unlocker: bool, backend_named: bool, streamline: bool, proxy: bool) -> FgChoice {
    let leave = |warn| FgChoice { streamline: false, warn };
    if !unlocker {
        return leave(None);
    }
    if backend_named {
        // Streamline's own start says what it misses.
        return leave((!proxy).then_some(Missing::Proxy));
    }
    match (streamline, proxy) {
        (true, true) => FgChoice { streamline: true, warn: None },
        (false, true) => leave(Some(Missing::Streamline)),
        (true, false) => leave(Some(Missing::Proxy)),
        (false, false) => leave(Some(Missing::Both)),
    }
}

fn folders(paths: &[PathBuf]) -> String {
    let shown: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
    if shown.is_empty() { "no folder".to_owned() } else { shown.join(", ") }
}

/// The one warning of [`fg_choice`]: each file missing, where it was looked
/// for and what follows, then what to do on a line of its own. `streamline` is what
/// `larp_hle::slfg::find_runtime` missed, `proxy` every path tried for the
/// unlocker's `winmm.dll`.
fn fg_warning(missing: Missing, streamline: Option<&larp_hle::slfg::MissingFile>, proxy: &[PathBuf]) -> String {
    let mut lines = Vec::new();
    if matches!(missing, Missing::Proxy | Missing::Both) {
        lines.push(format!(
            "MFG Unlocker: its winmm.dll was not found (looked for: {}), so it is not loaded",
            folders(proxy)
        ));
        lines.push("put it in the mfg folder beside larp.exe, or set LARP_MFG_UNLOCKER_DLL to the file".to_owned());
    }
    if matches!(missing, Missing::Streamline | Missing::Both) {
        let nowhere: &[PathBuf] = &[];
        let (file, searched) = streamline.map_or(("sl.interposer.dll", nowhere), |m| (m.file, m.searched.as_slice()));
        lines.push(format!(
            "MFG Unlocker: Streamline's {file} was not found (looked in: {}), so frame generation stays on the ngx \
             backend, where the unlocker refuses DLSS frame generation",
            folders(searched)
        ));
        lines.push(
            "put sl.interposer.dll, sl.common.dll, sl.dlss_g.dll, sl.reflex.dll and sl.pcl.dll in the streamline \
             folder beside larp.exe, or set LARP_STREAMLINE_DIR to their folder"
                .to_owned(),
        );
    }
    lines.join("\n  ")
}

fn should_use_builtin_unlocker(has_dll: bool, explicit_dll: bool, arch: larp_hle::mfg::Arch) -> bool {
    !has_dll && !explicit_dll && arch != larp_hle::mfg::Arch::AmpereTuring
}

/// Loads MFG Unlocker before D3D12 / Streamline initialization when
/// requested, and picks the frame generation backend it works with
/// ([`fg_choice`]).
pub fn load_mfg() {
    if !mfg_asked() {
        return;
    }
    let explicit_dll = std::env::var_os("LARP_MFG_UNLOCKER_DLL").is_some_and(|v| !v.is_empty());
    let searched = mfg_candidates();
    let dll = searched.iter().find(|p| p.is_file()).cloned();
    let beside_proxy = (!explicit_dll).then(|| WINMM_PROXY.get().cloned()).flatten();
    let arch = larp_hle::mfg::arch();
    if should_use_builtin_unlocker(dll.is_some() || beside_proxy.is_some(), explicit_dll, arch) {
        tracing::info!(
            ?arch,
            "LARP_MFG_UNLOCKER=1: built-in native MFG unlocker active (no external mfg\\winmm.dll needed on RTX 40/50)"
        );
        return;
    }
    let backend_named = std::env::var_os("LARP_FG_BACKEND").is_some_and(|v| !v.to_string_lossy().trim().is_empty());
    let streamline = larp_hle::slfg::find_runtime();
    let has_proxy = dll.is_some() || beside_proxy.is_some();
    let choice = fg_choice(true, backend_named, streamline.is_ok(), has_proxy);
    if let Some(missing) = choice.warn {
        tracing::warn!("{}", fg_warning(missing, streamline.as_ref().err(), &searched));
    }
    let already_loaded_beside = beside_proxy.as_ref().is_some_and(|proxy| {
        dll.as_ref().is_none_or(|d| {
            d.to_string_lossy()
                .eq_ignore_ascii_case(&proxy.to_string_lossy())
        })
    });
    if already_loaded_beside
        && let Some(proxy) = beside_proxy
    {
        larp_hle::mfg::set_external_loaded(true);
        if choice.streamline
            && let Ok(dir) = &streamline
        {
            larp_hle::slfg::prefer();
            tracing::info!(
                streamline = %dir.display(),
                "frame generation: Streamline backend picked for MFG Unlocker (LARP_FG_BACKEND is not set)"
            );
        }
        tracing::info!(
            path = %proxy.display(),
            "MFG Unlocker active via winmm.dll proxy already loaded beside larp.exe (Backspace opens its menu)"
        );
        eprintln!("MFG Unlocker active ({}). Backspace opens its menu.", proxy.display());
        warn_ampere_external_unlocker_dlss();
        return;
    }
    let Some(dll) = dll else { return };
    if streamline.is_err() && !backend_named {
        tracing::warn!(
            path = %dll.display(),
            "MFG Unlocker DLL not loaded because Streamline runtime is missing (avoids 0xBAD00001 on NGX)"
        );
        return;
    }
    match load_library(&dll) {
        Ok(()) => {
            larp_hle::mfg::set_external_loaded(true);
            if choice.streamline
                && let Ok(dir) = &streamline
            {
                larp_hle::slfg::prefer();
                tracing::info!(
                    streamline = %dir.display(),
                    "frame generation: Streamline backend picked for MFG Unlocker (LARP_FG_BACKEND is not set)"
                );
            }
            tracing::info!(path = %dll.display(), "MFG Unlocker loaded (Backspace opens its menu)");
            eprintln!("MFG Unlocker loaded ({}). Backspace opens its menu.", dll.display());
            warn_ampere_external_unlocker_dlss();
        }
        Err(code) => {
            tracing::warn!(path = %dll.display(), error = code, "MFG Unlocker failed to load");
            eprintln!("MFG Unlocker did not load (Windows error {code}): running without it.");
        }
    }
}

/// External MFG Unlocker detours NGX; on Ampere/Turing that often breaks larp's
/// direct DLSS SuperSampling init (`0xBAD00004`) while Streamline FG still works
/// (#818, #1080). Ada/Blackwell use the built-in unlocker path above and skip this.
fn warn_ampere_external_unlocker_dlss() {
    if !matches!(larp_hle::mfg::arch(), larp_hle::mfg::Arch::AmpereTuring) {
        return;
    }
    tracing::warn!(
        "MFG Unlocker (external): on RTX 20/30 the unlocker's NGX detours often make larp's DLSS \
         upscaler fail with 0xBAD00004; Streamline frame generation still works. For DLSS \
         SuperSampling without that error, unset LARP_MFG_UNLOCKER or remove the unlocker DLL \
         (see #818 / #1080)."
    );
}

/// Loads `.dll` and `.asi` mods from `<larp-root>\mods`, `<exe-dir>\mods`, and `%LOCALAPPDATA%\larp\mods`.
pub fn load_mods() {
    if std::env::var("LARP_NO_MODS").is_ok_and(|v| v.trim() == "1") {
        return;
    }
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(bin_dir) = exe.parent() {
            if let Some(root) = bin_dir.parent() {
                dirs.push(root.join("mods"));
            }
            dirs.push(bin_dir.join("mods"));
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        dirs.push(local.join("larp").join("mods"));
    }

    let mut seen_names: HashSet<String> = HashSet::new();
    let mut dlls: Vec<PathBuf> = Vec::new();

    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut found: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension().is_some_and(|ext| {
                        ext.eq_ignore_ascii_case("dll") || ext.eq_ignore_ascii_case("asi")
                    })
            })
            .collect();
        found.sort();
        for path in found {
            if let Some(file_name) = path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()) {
                if seen_names.insert(file_name) {
                    dlls.push(path);
                }
            }
        }
    }

    for dll in dlls {
        let name = dll
            .file_stem()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        match load_library(&dll) {
            Ok(()) => {
                tracing::info!(mod_name = %name, path = %dll.display(), "mod loaded");
                eprintln!("Mod {name} loaded ({}).", dll.display());
            }
            Err(code) => {
                tracing::warn!(mod_name = %name, path = %dll.display(), error = code, "mod failed to load");
                eprintln!("Mod {name} did not load (Windows error {code}): running without it.");
            }
        }
    }
}

/// Loads MFG Unlocker, `winmm.dll` (a proxy beside `larp.exe`, else Windows'
/// own), and `mods\`, in that order. `host` (from `host_name::apply`,
/// called before anything else that can load a mod) is dropped, and the main
/// module's real name back, when they are loaded.
pub fn load_all(host: crate::host_name::Guard) {
    load_mfg();
    load_winmm(host.shown_as());
    load_mods();
    drop(host);
}

/// Loads (or finds) `winmm.dll` and says which one it is: the proxy beside
/// `larp.exe`, loaded by its full path, or Windows' own. Skips loading if
/// an external MFG Unlocker already loaded.
#[cfg(windows)]
fn load_winmm(host_name: Option<&str>) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW, LoadLibraryW};
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

    if larp_hle::mfg::external_loaded() {
        let name: Vec<u16> = "winmm.dll\0".encode_utf16().collect();
        // SAFETY: NUL-terminated name.
        let module = unsafe { GetModuleHandleW(name.as_ptr()) };
        if !module.is_null() {
            let mut path = [0u16; 520];
            // SAFETY: our own buffer and its length.
            let n = unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) };
            let path = String::from_utf16_lossy(&path[..n as usize]);
            let host = host_name.map_or("real name".to_owned(), |n| format!("shown as {n}"));
            tracing::info!(path = %path, host = %host, "winmm.dll already loaded by MFG Unlocker");
            println!("mods           winmm.dll: {path} (MFG Unlocker, already loaded); program {host} while it loaded");
        } else {
            tracing::debug!("mods: skipping load_winmm (external MFG Unlocker already active)");
        }
        return;
    }

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }
    let beside = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join("winmm.dll")))
        .filter(|p| p.is_file());
    let name = wide("winmm.dll".as_ref());
    // SAFETY: NUL-terminated name.
    let mut module = unsafe { GetModuleHandleW(name.as_ptr()) };
    let already = !module.is_null();
    if module.is_null() {
        let target = beside.as_ref().map_or(name.clone(), |p| wide(p.as_os_str()));
        // SAFETY: NUL-terminated path or name.
        module = unsafe { LoadLibraryW(target.as_ptr()) };
    }
    if module.is_null() {
        tracing::warn!("winmm.dll did not load");
        eprintln!("mods: winmm.dll did not load.");
        return;
    }
    let mut path = [0u16; 520];
    // SAFETY: our own buffer and its length.
    let n = unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) };
    let path = String::from_utf16_lossy(&path[..n as usize]);
    let mut system = [0u16; 260];
    // SAFETY: our own buffer and its length.
    let n = unsafe { GetSystemDirectoryW(system.as_mut_ptr(), system.len() as u32) };
    let system = String::from_utf16_lossy(&system[..n as usize]).to_ascii_lowercase();
    let is_system = path.to_ascii_lowercase().starts_with(&system);
    if !is_system {
        let _ = WINMM_PROXY.set(PathBuf::from(&path));
    }
    let kind = if is_system { "Windows' own" } else { "proxy beside larp" };
    let when = if already { "already loaded at startup" } else { "loaded now" };
    let host = host_name.map_or("real name".to_owned(), |n| format!("shown as {n}"));
    tracing::info!(path = %path, kind, when, host = %host, "winmm.dll");
    println!("mods           winmm.dll: {path} ({kind}, {when}); program {host} while it loaded");
    if !is_system && !mfg_asked() {
        tracing::info!(
            "if this winmm.dll is MFG Unlocker, enable F10 -> Start -> MFG Unlocker (or LARP_MFG_UNLOCKER=1) and place Streamline DLLs in bin\\streamline\\"
        );
    }
    if is_system && beside.is_some() {
        tracing::warn!("a winmm.dll beside larp.exe exists, but Windows' own is the one loaded");
        println!("mods           winmm.dll beside larp.exe NOT in use: Windows' own was loaded first");
    }
}

#[cfg(not(windows))]
fn load_winmm(_host_name: Option<&str>) {}

#[cfg(test)]
mod fg_choice_tests {
    use super::*;

    const LEFT: FgChoice = FgChoice { streamline: false, warn: None };

    #[test]
    fn without_the_unlocker_nothing_is_picked_or_warned_of() {
        for backend_named in [false, true] {
            for streamline in [false, true] {
                for proxy in [false, true] {
                    assert_eq!(
                        fg_choice(false, backend_named, streamline, proxy),
                        LEFT,
                        "backend named {backend_named}, Streamline {streamline}, proxy {proxy}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_backend_the_user_named_is_never_replaced() {
        for streamline in [false, true] {
            assert_eq!(fg_choice(true, true, streamline, true), LEFT, "Streamline {streamline}");
            assert_eq!(
                fg_choice(true, true, streamline, false),
                FgChoice { streamline: false, warn: Some(Missing::Proxy) },
                "Streamline {streamline}"
            );
        }
    }

    #[test]
    fn streamline_is_picked_with_the_unlocker_when_both_are_found() {
        assert_eq!(fg_choice(true, false, true, true), FgChoice { streamline: true, warn: None });
    }

    #[test]
    fn what_is_missing_is_warned_of_and_the_backend_left() {
        assert_eq!(fg_choice(true, false, false, true), FgChoice { streamline: false, warn: Some(Missing::Streamline) });
        assert_eq!(fg_choice(true, false, true, false), FgChoice { streamline: false, warn: Some(Missing::Proxy) });
        assert_eq!(fg_choice(true, false, false, false), FgChoice { streamline: false, warn: Some(Missing::Both) });
    }

    #[test]
    fn streamline_is_picked_in_one_combination_of_sixteen() {
        let mut picked = 0;
        for bits in 0..16u32 {
            let on = |bit: u32| bits & (1 << bit) != 0;
            let choice = fg_choice(on(0), on(1), on(2), on(3));
            // Never both a pick and a warning.
            assert!(!(choice.streamline && choice.warn.is_some()), "{bits:04b}");
            picked += u32::from(choice.streamline);
        }
        assert_eq!(picked, 1);
    }

    fn missed(file: &'static str, searched: &[&str]) -> larp_hle::slfg::MissingFile {
        larp_hle::slfg::MissingFile { file, searched: searched.iter().map(PathBuf::from).collect() }
    }

    #[test]
    fn the_warning_names_the_missing_streamline_file_and_its_folders() {
        let streamline = missed("sl.interposer.dll", &[r"C:\larp\bin\streamline", r"C:\larp\bin\dlss"]);
        let text = fg_warning(Missing::Streamline, Some(&streamline), &[]);
        assert!(text.contains("Streamline's sl.interposer.dll was not found"), "{text}");
        assert!(text.contains(r"C:\larp\bin\streamline, C:\larp\bin\dlss"), "{text}");
        assert!(text.contains("LARP_STREAMLINE_DIR"), "{text}");
        assert!(!text.contains("winmm.dll"), "{text}");
        assert_eq!(text.lines().count(), 2, "{text}");
    }

    #[test]
    fn the_warning_names_a_missing_plugin_in_the_folder_found() {
        let streamline = missed("sl.dlss_g.dll", &[r"D:\sl"]);
        let text = fg_warning(Missing::Streamline, Some(&streamline), &[]);
        assert!(text.contains(r"Streamline's sl.dlss_g.dll was not found (looked in: D:\sl)"), "{text}");
    }

    #[test]
    fn the_warning_names_the_missing_proxy_and_where_it_was_looked_for() {
        let proxy = [PathBuf::from(r"C:\larp\bin\mfg\winmm.dll"), PathBuf::from(r"C:\larp\mfg\winmm.dll")];
        let text = fg_warning(Missing::Proxy, None, &proxy);
        assert!(text.contains(r"looked for: C:\larp\bin\mfg\winmm.dll, C:\larp\mfg\winmm.dll"), "{text}");
        assert!(text.contains("LARP_MFG_UNLOCKER_DLL"), "{text}");
        assert!(!text.contains("Streamline"), "{text}");
        assert_eq!(text.lines().count(), 2, "{text}");
    }

    #[test]
    fn the_warning_of_both_says_each_and_what_to_do_on_indented_lines() {
        let streamline = missed("sl.interposer.dll", &[r"C:\larp\bin\streamline"]);
        let proxy = [PathBuf::from(r"C:\larp\bin\mfg\winmm.dll")];
        let text = fg_warning(Missing::Both, Some(&streamline), &proxy);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4, "{text}");
        assert!(lines[0].contains("winmm.dll") && lines[2].contains("Streamline's sl.interposer.dll"), "{text}");
        assert!(!lines[0].starts_with(' ') && lines[1..].iter().all(|l| l.starts_with("  ")), "{text}");
    }

    #[test]
    fn builtin_short_circuit_respects_explicit_dll_and_ampere_turing() {
        use larp_hle::mfg::Arch;
        assert!(should_use_builtin_unlocker(false, false, Arch::Ada));
        assert!(should_use_builtin_unlocker(false, false, Arch::Blackwell));
        assert!(!should_use_builtin_unlocker(false, false, Arch::AmpereTuring));
        assert!(!should_use_builtin_unlocker(false, true, Arch::Ada));
        assert!(!should_use_builtin_unlocker(false, true, Arch::Blackwell));
        assert!(!should_use_builtin_unlocker(true, false, Arch::Ada));
    }

    #[test]
    fn mfg_candidates_falls_back_to_winmm_beside_exe() {
        if std::env::var_os("LARP_MFG_UNLOCKER_DLL").is_some_and(|v| !v.is_empty()) {
            return;
        }
        let cands = mfg_candidates();
        if let Ok(exe) = std::env::current_exe()
            && let Some(bin_dir) = exe.parent()
        {
            assert_eq!(cands.last(), Some(&bin_dir.join("winmm.dll")));
        }
    }
}
