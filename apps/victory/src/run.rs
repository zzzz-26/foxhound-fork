#[cfg(windows)]
#[path = "run/heap_event_table.rs"]
mod heap_event_table;
#[cfg(windows)]
#[path = "run/heap_events.rs"]
mod heap_events;
#[cfg(windows)]
#[path = "run/lifecycle_events.rs"]
mod lifecycle_events;
use std::path::Path;

use anyhow::{Context, Result};

use crate::{Console, Unimplemented};

#[path = "run/display.rs"]
mod display;

#[cfg(any(windows, test))]
const SKIP_CPU_CHECK_ENV: &str = "VICTORY_SKIP_CPU_CHECK";

#[cfg(any(windows, test))]
fn skip_cpu_check(value: Option<&str>) -> bool {
    value == Some("1")
}

#[cfg(any(windows, test))]
fn check_cpu_features_with(has_avx2: bool, skip_env: Option<&str>) -> Result<()> {
    if has_avx2 || skip_cpu_check(skip_env) {
        return Ok(());
    }
    anyhow::bail!(
        "this CPU does not support AVX2, which Xbox Series titles require; \
         set {SKIP_CPU_CHECK_ENV}=1 to bypass this check (for example under CPU emulation such as Intel SDE)"
    );
}

/// Pre-flight check before executing title code: Xbox Series binaries are
/// compiled for Zen 2 and require AVX2.
#[cfg(windows)]
fn check_cpu_features() -> Result<()> {
    #[cfg(target_arch = "x86_64")]
    let has_avx2 = std::arch::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    let has_avx2 = true;
    let skip = std::env::var(SKIP_CPU_CHECK_ENV).ok();
    check_cpu_features_with(has_avx2, skip.as_deref())
}

/// The executable a run was pointed at: the file itself, or, given a folder, the one
/// executable in it (of several, the one whose name begins with `game`).
/// What to tell when a patch group's stock bytes are not in the executable:
/// often it is the profile's executable, changed in place by another tool
/// (an FPS unlock changed 6 bytes and kept the stock file as `.exe.bak`:
/// issue #6 of the public repository). A file beside it whose name begins as
/// the executable's, of the same size, that hashes to `image` (the profile's
/// executable, hex) is named.
fn changed_copy(exe: &Path, image: &str) -> String {
    let len = std::fs::metadata(exe).map_or(0, |m| m.len());
    let stem = exe.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_ascii_lowercase();
    let stock = exe
        .parent()
        .and_then(|dir| std::fs::read_dir(dir).ok())
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| {
            p.as_path() != exe
                && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.to_ascii_lowercase().starts_with(&stem))
                && std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() == len)
        })
        .find(|p| std::fs::read(p).is_ok_and(|bytes| blake3::hash(&bytes).to_hex().as_str() == image));
    match stock {
        Some(stock) => format!(
            "{} is not the unchanged retail executable: it was changed in place (for example by an FPS patch). The unchanged one is {}: copy it back over the changed one, or choose the 1080p class or DLSS off. (For more than 30 fps use the launcher's frame-rate setting.)",
            exe.display(),
            stock.display()
        ),
        None => format!(
            "{} is not the unchanged retail executable of the supported version (another build, or changed in place, for example by an FPS patch). 1440p output and DLSS need the unchanged file: restore it, or choose the 1080p class or DLSS off.",
            exe.display()
        ),
    }
}

pub(crate) fn title_executable(given: &Path) -> Result<std::path::PathBuf> {
    if !given.is_dir() {
        anyhow::ensure!(given.exists(), "{} does not exist: give the title's executable, or the folder it is in", given.display());
        return Ok(given.to_path_buf());
    }
    let mut exes: Vec<std::path::PathBuf> = std::fs::read_dir(given)
        .with_context(|| format!("listing {}", given.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe")))
        .collect();
    exes.sort();
    let game = |p: &std::path::PathBuf| {
        p.file_name().is_some_and(|n| n.to_string_lossy().to_ascii_lowercase().starts_with("game"))
    };
    if exes.len() > 1 && exes.iter().filter(|p| game(p)).count() == 1 {
        exes.retain(game);
    }
    match exes.as_slice() {
        [one] => Ok(one.clone()),
        [] => anyhow::bail!(
            "{} is a folder with no executable in it: give the title's executable, or the folder it is in",
            given.display()
        ),
        _ => anyhow::bail!("{} is a folder with {} executables in it: give the title's own", given.display(), exes.len()),
    }
}

/// Groups with their values, as the patch-group calls take them.
#[cfg(windows)]
fn group_refs<'a>(all: &'a [(&'static str, victory_profile::Values)]) -> Vec<(&'static str, &'a victory_profile::Values)> {
    all.iter().map(|(g, v)| (*g, v)).collect()
}

#[cfg(windows)]
pub fn run(
    exe: &Path,
    unimplemented: Unimplemented,
    strict: bool,
    execute: bool,
    console: Console,
) -> Result<()> {
    use std::sync::Arc;
    use victory_hle::{HleResolver, HostPolicy};
    use victory_loader::{BindReport, UnimplementedPolicy, WithTitleDlls};

    if execute {
        check_cpu_features()?;
    }
    // A title that relaunched itself: the old process must be gone first.
    victory_hle::modules::lifecycle::wait_for_previous();
    // The title profile for this executable (or the one in the folder given),
    // if one is there (docs/title-profile-format.md): read before anything
    // asks it.
    // This build, and the profile state, on the error stream whatever the
    // log filter (a log at `warn` still says them).
    eprintln!("foxhound {} ({})", env!("CARGO_PKG_VERSION"), env!("VICTORY_COMMIT"));
    crate::title_profile::load(exe);
    // The BCPack format's tables, from the profile or the player's file
    // (none: packed textures are filled flat grey, `VICTORY_BCPACK_NEUTRAL`).
    let bcpack = crate::title_profile::bcpack_tables();
    eprintln!("{}", crate::title_profile::run_line(bcpack.is_ok()));
    victory_hle::modules::dstorage::give_bcpack_tables(bcpack);
    // `VICTORY_DPI_AWARE=1`: before any window or monitor is asked about.
    victory_hle::modules::lifecycle::dpi_aware();
    let cfg = victory_core::Config::load()?;
    // DLSS and frame generation (`VICTORY_DLSS`, `VICTORY_FRAMEGEN`): Streamline
    // is loaded before anything of the title or the host GPU, and fails soft;
    // only if it offers one of them does the title render through its
    // FidelityFX path, which DLSS takes over (the title profile's
    // `upscaler_path` group).
    let asked = victory_hle::streamline::Asked::from_env().map_err(anyhow::Error::msg)?;
    // On Series X every one of them (DLSS, its frame generation, AMD's upscaler and frame
    // generation, the plain stretch) takes over the title's FidelityFX path, which is in the
    // program only with the title profile's upscaler route (`upscaler_path`, `scene_scale`):
    // without it none can apply, and Streamline and AMD's libraries are not loaded at all
    // (0.8.3 loaded them, proxied the swap chain and then ran the title's own output). The Series S profile runs that path at its own sizes: there
    // they still load. `VICTORY_STREAMLINE_NO_ROUTE=1`: loaded all the same.
    let route = victory_profile::get().is_some_and(|p| p.has_group("upscaler_path") && p.has_group("scene_scale"));
    let skip_streamline = matches!(console, Console::SeriesX)
        && !route
        && (asked.any() || asked.fsr_framegen)
        && std::env::var_os("VICTORY_STREAMLINE_NO_ROUTE").is_none_or(|v| v != "1");
    let available = if skip_streamline {
        println!(
            "upscaling      DLSS, FSR and frame generation need a title profile with the upscaler route: none is loaded, the title's own output and upscaling run"
        );
        victory_hle::streamline::Available::default()
    } else {
        victory_hle::streamline::init(&asked)
    };
    // `VICTORY_FSR_PATH=1`: the title's FidelityFX path at VICTORY_DLSS_MODE's
    // scale with its own FidelityFX upscaling (no Streamline): DLSS's
    // comparison, and on Series X what that path alone looks like.
    let fsr_path = std::env::var_os("VICTORY_FSR_PATH").is_some_and(|v| v == "1");
    let upscaler = (available.dlss || available.framegen || available.fsr_upscale || fsr_path).then_some(asked.mode);
    if fsr_path && !asked.any() {
        println!("upscaling      the title's own FidelityFX at the {} scale (VICTORY_FSR_PATH=1)", asked.mode.name());
    }
    if asked.any() && !skip_streamline {
        println!(
            "upscaling      {}, frame generation {}{}",
            if available.dlss {
                "DLSS on"
            } else if available.fsr_upscale {
                "AMD FSR in DLSS's place"
            } else if asked.dlss {
                "DLSS asked, not available"
            } else {
                "DLSS off"
            },
            if available.framegen { "on" } else if asked.framegen { "asked, not available" } else { "off" },
            upscaler.map(|m| format!(", scene at the {} scale ({})", m.name(), m.scale())).unwrap_or_default()
        );
    }
    // A folder in place of the executable: the title's executable in it (reading a folder
    // as a file fails with "Access is denied", which says nothing of the mistake).
    let found = title_executable(exe)?;
    let exe = found.as_path();
    let original = std::fs::read(exe).with_context(|| format!("reading {}", exe.display()))?;
    let mut prepared = victory_loader::prepare(&original)?;
    let hash = prepared.original_hash.to_hex();
    match victory_profile::get() {
        Some(p) if p.image() == prepared.original_hash.as_bytes() => println!("build          the title profile's ({hash})"),
        _ => println!("build          {hash}"),
    }

    // A 1440p-tall output instead of the program's own (the title profile's
    // `native_output` and `scene_scale` groups, `run/display.rs`): 2560x1440
    // (`VICTORY_NATIVE_1440P=1`, or `VICTORY_RENDER_1080P=1` for a 1920x1080
    // scene scaled to 1440p) or 3440x1440 (`VICTORY_NATIVE_ULTRAWIDE=1`); and
    // the upscaler route (`upscaler_path`). Each needs a title profile with
    // its group: without one, the program's own output, said once. The
    // patched image goes to a folder of its own, beside the stock one.
    let profile = victory_profile::get();
    // A choice applies only with all its groups there: a native output its
    // output and its scene's scale, the upscaler route its path and the
    // scene's scale. All of a choice's groups are checked before any is
    // written (`patch_groups::plan_prepared`).
    let with_groups = |groups: &[&str]| profile.filter(|p| groups.iter().all(|g| p.has_group(g)));
    let render_1080p = std::env::var("VICTORY_RENDER_1080P").as_deref() == Ok("1");
    let ultrawide = std::env::var("VICTORY_NATIVE_ULTRAWIDE").as_deref() == Ok("1");
    // Another output size the console profile's budget holds (16:10 1920x1200).
    let named = std::env::var("VICTORY_NATIVE_OUTPUT").ok().and_then(|v| display::named_output(&v)).filter(|_| !ultrawide);
    let native_asked = render_1080p
        || ultrawide
        || named.is_some()
        || std::env::var("VICTORY_NATIVE_1440P").as_deref() == Ok("1");
    let native = native_asked && with_groups(&["native_output", "scene_scale"]).is_some();
    // A native output asked for and not written: its switches are taken back, so that the
    // host draws for the program's own output (with `VICTORY_NATIVE_ULTRAWIDE=1` left set
    // the fullscreen picture got no bars, and with `VICTORY_NATIVE_1440P=1` the interface
    // was placed for a 1440p output that was not there).
    let not_native = |why: &str| {
        // SAFETY: nothing else runs yet; the host reads these later.
        unsafe {
            for name in ["VICTORY_NATIVE_1440P", "VICTORY_NATIVE_ULTRAWIDE", "VICTORY_RENDER_1080P", "VICTORY_NATIVE_OUTPUT"] {
                std::env::remove_var(name);
            }
        }
        let mode = std::env::var("VICTORY_DISPLAY_MODE").unwrap_or_else(|_| "3840x2160, the default".into());
        println!("display        the program's own output ({why}); display mode reported to it: {mode}");
    };
    if native_asked && !native {
        not_native("a 1440p-tall output needs a title profile with its output groups, docs/title-profile-format.md");
    }
    // A group whose stock bytes are not there: often the executable was
    // changed in place (`changed_copy`).
    let refused = |e: victory_profile::Refused| {
        let e = anyhow::anyhow!("{e}");
        match profile {
            Some(p) => e.context(changed_copy(exe, &victory_profile::hex_of(p.image()))),
            _ => e,
        }
    };
    let upscaler_values = |mode: victory_hle::streamline::Mode| {
        victory_profile::Values::default().u8("upscaler_mode", mode.ffx_mode()).f32("upscaler_scale", mode.scale())
    };
    let scale_values = |scale: f32| victory_profile::Values::default().f32("scene_scale", scale);
    let upscaler_route = with_groups(&["upscaler_path", "scene_scale"]);
    let no_route = "the upscaler route needs a title profile with it (docs/title-profile-format.md)";
    let images = if let (true, Some(p)) = (native, profile) {
        anyhow::ensure!(matches!(console, Console::SeriesX), "1440p output needs the Series X profile");
        let (width, height) = match named {
            Some(size) => size,
            None if ultrawide => (display::ULTRAWIDE_WIDTH, display::HEIGHT),
            None => (display::WIDTH, display::HEIGHT),
        };
        let wide_or_named = ultrawide || named.is_some();
        if upscaler.is_some() && render_1080p && !wide_or_named {
            println!("display        VICTORY_RENDER_1080P is left out: VICTORY_DLSS_MODE sets the scene's size");
        }
        let (w, h, render_scale) = display::scene_for(width, height, render_1080p && upscaler.is_none() && !wide_or_named);
        // A 16:9 output smaller than the console's 4K mode keeps the interface's 4K canvas
        // when the profile has the `interface_canvas` group: the display mode stays the
        // canvas (`native_output` written with its size), the scanout reservation holds the
        // canvas's surfaces beside the output's, and the program scales its interface to the
        // output. Without it the interface is laid out at the output's size, larger than on
        // the console (players' reports of a HUD too large at 1440p, and on 1080p monitors
        // showing the 1440p output). `VICTORY_INTERFACE_CANVAS=0` asks for that layout.
        let interface = victory_profile::Values::default().u32("output_width", width).u32("output_height", height);
        let canvas = display::keeps_canvas(width, height)
            && match std::env::var("VICTORY_INTERFACE_CANVAS").as_deref() {
                Ok("0") => {
                    println!("interface      laid out at the output's size (VICTORY_INTERFACE_CANVAS=0)");
                    false
                }
                _ if !p.has_group("interface_canvas") => {
                    println!("interface      laid out at the output's size, larger than on the console: the title profile has no interface_canvas group (a newer profile keeps the 4K canvas)");
                    false
                }
                _ => match victory_loader::patch_groups::plan_prepared(p, &[("interface_canvas", &interface)], &prepared) {
                    Ok(_) => true,
                    Err(e) => {
                        println!("interface      laid out at the output's size: the 4K canvas was not patched in: {:#}", refused(e));
                        false
                    }
                },
            };
        let (mode_width, mode_height) = if canvas { display::CANVAS } else { (width, height) };
        let output = victory_profile::Values::default()
            .u32("output_width", mode_width)
            .u32("output_height", mode_height)
            .u32("scanout_bytes", if canvas { display::canvas_scanout_bytes(width, height)? } else { display::scanout_bytes(width, height)? });
        // The output's groups, then `rest`.
        let groups = |rest: &[(&'static str, &victory_profile::Values)]| -> Vec<(&'static str, victory_profile::Values)> {
            let mut all = vec![("native_output", output.clone())];
            if canvas {
                all.push(("interface_canvas", interface.clone()));
            }
            all.extend(rest.iter().map(|&(g, v)| (g, v.clone())));
            all
        };
        let canvas_tag = if canvas { "-canvas" } else { "" };
        // With the upscaler route, all its groups at the mode's scale; if
        // that cannot be, the output alone at its scene's scale.
        let with_route = upscaler.map(|mode| {
            let (up, scale) = (upscaler_values(mode), scale_values(mode.scale()));
            let planned = match upscaler_route {
                Some(_) => victory_loader::patch_groups::plan_prepared(p, &group_refs(&groups(&[("upscaler_path", &up), ("scene_scale", &scale)])), &prepared)
                    .map_err(|e| e.to_string()),
                None => Err(no_route.to_string()),
            };
            (mode, planned)
        });
        // (`None`: nothing of the native output could be written; the
        // program's own output, said once.)
        let images = match with_route {
            Some((mode, Ok(runs))) => {
                victory_loader::patch_groups::write_prepared(&runs, &mut prepared);
                let [rw, rh] = mode.render_size([width, height]);
                println!("display        {width}x{height} SDR, scene {rw}x{rh} through the title's FidelityFX path ({})", mode.name());
                let profile = match named {
                    Some((nw, nh)) => format!("{nw}x{nh}"),
                    None if ultrawide => "ultrawide".to_string(),
                    None => "1440p".to_string(),
                };
                Some(cfg.cache_subdir(&format!("images/native-{profile}{canvas_tag}-upscaler-{}-sdr", mode.name()))?)
            }
            other => {
                if let Some((_, Err(e))) = other {
                    println!("upscaling      the title's FidelityFX path was not patched in: {e}");
                }
                let scale = scale_values(render_scale);
                match victory_loader::patch_groups::apply_prepared(p, &group_refs(&groups(&[("scene_scale", &scale)])), &mut prepared) {
                    Ok(_) => {
                        println!("display        {width}x{height} SDR, scene {w}x{h}");
                        let sub = match named {
                            Some((nw, nh)) => format!("images/native-{nw}x{nh}-sdr"),
                            None if ultrawide => "images/native-ultrawide-sdr".to_string(),
                            None if render_1080p => format!("images/1080p-to-1440p{canvas_tag}-sdr"),
                            None => format!("images/native-1440p{canvas_tag}-sdr"),
                        };
                        Some(cfg.cache_subdir(&sub)?)
                    }
                    Err(e) => {
                        println!("display        the 1440p-tall output was not patched in, the program's own output instead: {:#}", refused(e));
                        None
                    }
                }
            }
        };
        match images {
            Some(images) => {
                if canvas {
                    println!("interface      on the console's {}x{} canvas, scaled by the program to the {width}x{height} output", display::CANVAS.0, display::CANVAS.1);
                }
                // SAFETY: nothing else runs yet; the title and the display
                // mode list read these later. The mode reported is the one
                // written: the canvas's when the interface keeps it.
                unsafe {
                    std::env::set_var("VICTORY_DISPLAY_MODE", format!("{mode_width}x{mode_height}"));
                    std::env::set_var("VICTORY_OUTPUT_SIZE", format!("{width}x{height}"));
                    std::env::set_var("VICTORY_NATIVE_1440P", "1");
                    if canvas {
                        std::env::set_var("VICTORY_INTERFACE_CANVAS", "1");
                    } else if std::env::var("VICTORY_INTERFACE_CANVAS").as_deref() == Ok("1") {
                        std::env::remove_var("VICTORY_INTERFACE_CANVAS");
                    }
                }
                images
            }
            None => {
                not_native("its patch was refused");
                cfg.cache_subdir("images")?
            }
        }
    } else if let Some(mode) = upscaler {
        let (up, scale) = (upscaler_values(mode), scale_values(mode.scale()));
        let applied = match upscaler_route {
            Some(p) => victory_loader::patch_groups::apply_prepared(p, &[("upscaler_path", &up), ("scene_scale", &scale)], &mut prepared)
                .map(|_| ())
                .map_err(|e| e.to_string()),
            None => Err(no_route.to_string()),
        };
        match applied {
            Ok(()) => {
                println!("display        the title's output, scene at {} of it through its FidelityFX path ({})", mode.scale(), mode.name());
                cfg.cache_subdir(&format!("images/upscaler-{}", mode.name()))?
            }
            Err(e) => {
                println!("upscaling      the title's FidelityFX path was not patched in: {e}");
                cfg.cache_subdir("images")?
            }
        }
    } else {
        if !native_asked {
            let mode = std::env::var("VICTORY_DISPLAY_MODE").unwrap_or_else(|_| "3840x2160, the default".into());
            println!("display        the program's own output (no other asked for); display mode reported to it: {mode}");
        }
        cfg.cache_subdir("images")?
    };
    victory_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    let image = victory_loader::load(&prepared, &images)?;
    // The program is mapped from the copy `load` wrote: the file's bytes
    // and their patched copy are not read again, and were held for the
    // whole run (two blocks of 114.7 MB each for the title, in
    // physical memory: run 65's memory map).
    let image_name = prepared.file_name();
    drop(prepared);
    drop(original);
    victory_hle::runtime::set_main_image(image.base());
    victory_hle::runtime::set_image_path(image.base(), exe);
    println!(
        "mapped at      {:#x} (preferred {:#x})",
        image.base(),
        image.info().image_base
    );
    let resolver = HleResolver::new(if strict {
        HostPolicy::none()
    } else {
        HostPolicy::default()
    });
    let wanted = |dll: &str| title_dll(&resolver.host, dll);
    let title_dir = exe.parent().unwrap_or(Path::new("."));
    // A missing manifest leaves id 0 and no storage quota. By the folder's own spelling of its
    // name (`MicrosoftGame.Config` in a package): a share that opens by exact name refused this
    // one, and the start went on as title 0 with no quota (`victory_loader::file_in`).
    let manifest = victory_loader::file_in(title_dir, "MicrosoftGame.config")
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    let title = victory_hle::runtime::Title::from_manifest(&manifest);
    let storage = cfg.data_subdir(&format!("{:08X}/storage", title.id))?;
    println!(
        "title          {:08X}, storage {} ({} MB)",
        title.id,
        storage.display(),
        title.storage_bytes >> 20
    );
    // The console's fixed drives: the package as `G:`, temporary files `T:`.
    victory_hle::modules::files::mount_at('G', title_dir);
    let temp = cfg.data_subdir(&format!("{:08X}/temp", title.id))?;
    victory_hle::modules::files::mount_at('T', &temp);
    victory_hle::runtime::set_title(victory_hle::runtime::Title { storage, ..title });
    victory_hle::console::set(match console {
        Console::SeriesX => victory_hle::console::Console::SeriesX,
        Console::SeriesS => victory_hle::console::Console::SeriesS,
    });
    println!("console        {}", victory_hle::console::current().name());
    let dlls = victory_loader::load_title_dlls(image.info(), title_dir, &images, &wanted)?;
    for (name, dll) in &dlls {
        println!("title dll      {name} at {:#x}", dll.base());
        let path = victory_loader::file_in(title_dir, name).unwrap_or_else(|| title_dir.join(name));
        victory_hle::runtime::set_image_path(dll.base(), &path);
    }
    let imported: Vec<&str> = image
        .info()
        .imports
        .iter()
        .map(|m| m.dll.as_str())
        .collect();
    let mapped: Vec<&str> = dlls.iter().map(|(name, _)| name.as_str()).collect();
    let absent = absent_title_dlls(&imported, &mapped, &wanted);
    if !absent.is_empty() {
        // An executable the title profile is not for may be another version, which imports
        // what this package never had: said apart from a package with files missing (one report
        // was told its package was incomplete when its executable was not a supported one).
        let other_version = victory_profile::get().is_some_and(|p| p.exe_differs());
        let message = if other_version {
            format!(
                "{} not in {}, and neither the host nor VIctory provides {}: this executable is not the one \
                 the title profile is for, and may be a version VIctory does not support (check the \
                 executable before copying files)",
                absent.join(", "),
                title_dir.display(),
                if absent.len() == 1 { "it" } else { "them" },
            )
        } else {
            format!(
                "{} not in {}, and neither the host nor VIctory provides {}: the package is \
                 incomplete, or the executable is a version VIctory does not support; copy every \
                 file of the package next to the executable",
                absent.join(", "),
                title_dir.display(),
                if absent.len() == 1 { "it" } else { "them" },
            )
        };
        println!("{}   {message}", if other_version { "unsupported?" } else { "missing dlls" });
        // None of their imports can be bound, so the title stops at its first
        // call into one, early in its start (#930), with nothing saying why.
        // Stubs only if asked for.
        if execute && matches!(unimplemented, Unimplemented::Trap) {
            anyhow::bail!(
                "the title's own DLLs are missing: {message} (`--unimplemented zero` runs it anyway)"
            );
        }
    }

    let policy = match unimplemented {
        Unimplemented::Trap => UnimplementedPolicy::Trap,
        Unimplemented::Zero => UnimplementedPolicy::ReturnZero,
    };
    let with_dlls = WithTitleDlls {
        inner: &resolver,
        dlls: &dlls,
    };
    let show = |name: &str, report: BindReport| {
        println!(
            "bound          {name}: {} hle, {} host, {} title, {} missing",
            report.hle,
            report.host,
            report.title,
            report.missing.len()
        );
        for m in &report.missing {
            println!("  missing      {}!{}", m.dll, m.symbol);
        }
    };
    for (name, dll) in &dlls {
        show(name, dll.bind_imports(&with_dlls, policy)?);
    }
    let exe_name = exe.file_name().unwrap_or_default().to_string_lossy();
    // The title's FidelityFX calls go through ours when DLSS or frame
    // generation is on (bound as before otherwise).
    let interposed = victory_hle::modules::fidelityfx::Interpose { inner: &with_dlls };
    // And its calls of the platform's structure-builder library go through ours for the
    // census of hardware ray tracing (`VICTORY_HW_RT_CENSUS=1`; bound as before otherwise).
    let interposed = victory_hle::modules::xboxbvh::Interpose { inner: &interposed };
    show(&exe_name, image.bind_imports(&interposed, policy)?);
    if execute {
        let size = image.info().size_of_image as usize;
        // SAFETY: the image stays mapped, and nothing of it has run yet.
        unsafe { victory_loader::write_sites::apply_asked(&image_name, image.base(), size) };
    }
    // The frame rate (VICTORY_FRAME_INTERVAL_MS, off without it): our frame
    // clock ticks at that interval (victory-gpu), and with a title profile
    // that has a `frame_rate` group the title is given the matching rate
    // (VICTORY_TITLE_FPS overrides it; `off` leaves the title alone).
    #[cfg(windows)]
    if execute && let Some(ms) = victory_loader::frame_rate::asked_interval_ms() {
        use victory_loader::frame_rate::{sim_rate, title_interval_us, title_rate};
        let asked = std::env::var("VICTORY_TITLE_FPS").ok();
        match (title_rate(ms, asked.as_deref()), victory_profile::get().filter(|p| p.has_group("frame_rate"))) {
            (Some(rate), Some(p)) => {
                let size = image.info().size_of_image as usize;
                let values = victory_profile::Values::default().u32("rate", rate).u32("sim_rate", sim_rate(rate));
                // SAFETY: the image stays mapped and nothing of it has run yet.
                match unsafe { victory_loader::patch_groups::apply_mapped(p, "frame_rate", &values, image.base(), size) } {
                    Ok(written) => println!(
                        "frame rate: our clock {ms} ms; the title's rate {rate} ({written} bytes of the profile's frame_rate group written; it asks for {} us at 60 Hz)",
                        title_interval_us(rate, false)
                    ),
                    Err(e) => println!("frame rate: our clock {ms} ms; the title's own rate left as it is ({e})"),
                }
            }
            (Some(_), None) => println!(
                "frame rate: our clock {ms} ms; the title's own rate left as it is (giving it another needs a title profile with it: docs/title-profile-format.md)"
            ),
            (None, _) => println!("frame rate: our clock {ms} ms; the title's own rate left as it is"),
        }
    }
    // Game speed at low frame rates (VICTORY_MAX_STEP_MS, 250 by default;
    // `off` keeps the title's own limit): with a title profile that has a
    // `max_step` group, the longest step the title's timers take.
    #[cfg(windows)]
    if execute {
        let step = victory_loader::frame_rate::asked_max_step();
        match (step, victory_profile::get().filter(|p| p.has_group("max_step"))) {
            (Some(s), Some(p)) => {
                let size = image.info().size_of_image as usize;
                let values = victory_profile::Values::default().f32("max_step", s);
                // SAFETY: the image stays mapped and nothing of it has run yet.
                match unsafe { victory_loader::patch_groups::apply_mapped(p, "max_step", &values, image.base(), size) } {
                    Ok(written) => println!(
                        "game speed: the title's longest timer step {:.0} ms ({written} bytes of the profile's max_step group written); full speed down to {:.1} fps",
                        s * 1000.0,
                        1.0 / s
                    ),
                    Err(e) => println!("game speed: the title's own longest timer step ({e})"),
                }
            }
            (Some(_), None) => println!("game speed: the title's own longest timer step (changing it needs a title profile with a max_step group)"),
            (None, _) => println!("game speed: the title's own longest timer step (VICTORY_MAX_STEP_MS)"),
        }
    }
    if !execute {
        println!("not executing (pass --execute to start the title)");
        return Ok(());
    }
    victory_loader::report_crashes();
    victory_loader::log_crashes_to(temp.with_file_name("crashes.log"));
    victory_hle::runtime::use_console_timers();
    #[cfg(windows)]
    settings_dump(image.base(), image.info().size_of_image as usize);
    #[cfg(feature = "diagnostics")]
    diagnostics(&image, &cfg);
    let late = LateDlls {
        host: resolver.host.clone(),
        title_dir: title_dir.to_owned(),
        cache_dir: images,
        policy,
        mapped: std::sync::Mutex::new(dlls.clone()),
        lock: LoaderLock::default(),
    };
    victory_hle::runtime::set_title_dll_loader(Box::new(move |file| {
        late.load(file, show).map_err(|e| format!("{e:#}"))
    }));
    #[cfg(windows)]
    heap_events::heap_events(hash.as_str(), image.base(), image.info().size_of_image as usize);
    lifecycle_events::install_lifecycle(hash.as_str(), image.base(), image.info().size_of_image as usize);
    // SAFETY: imports are bound; from here on we run title code.
    let main = unsafe { Arc::new(image).spawn_main(dlls)? };
    let code = main
        .join()
        .map_err(|_| anyhow::anyhow!("title main thread panicked"))??;
    println!("title exited with {code}");
    Ok(())
}

/// The debugging aids (README): scheduled stack dumps, watched values and
/// memory saved on a crash.
#[cfg(all(windows, feature = "diagnostics"))]
fn diagnostics(image: &victory_loader::LoadedImage, cfg: &victory_core::Config) {
    victory_loader::dump_stacks_on_schedule();
    victory_loader::profile_on_schedule(victory_hle::frame_phase);
    victory_hle::modules::audio::capture::start();
    watch(image.base(), image.info().size_of_image as usize);
    timers(image.base(), image.info().size_of_image as usize);
    poke(image.base(), image.info().size_of_image as usize);
    // Debugging aid: `VICTORY_CRASH_SAVE=<rva>:<len>,...` (hex) writes those
    // title ranges to `crash-<rva>.bin` in the cache dir on a crash.
    let size = image.info().size_of_image as usize;
    let ranges = std::env::var("VICTORY_CRASH_SAVE").unwrap_or_default();
    let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    victory_loader::save_on_crash(
        ranges
            .split(',')
            .filter_map(|r| r.split_once(':'))
            .filter_map(|(rva, len)| Some((hex(rva)?, hex(len)?)))
            .filter(|&(rva, len)| rva.checked_add(len).is_some_and(|end| end <= size))
            .map(|(rva, len)| {
                let file = cfg.cache_dir.join(format!("crash-{rva:x}.bin"));
                (image.base() + rva, len, file)
            })
            .collect(),
    );
}

/// Debugging aid: `VICTORY_WATCH=<rva>,...` (hex) logs the u32 at each
/// title+rva whenever it changes, polled every 5 ms (an engine's state, say).
#[cfg(all(windows, feature = "diagnostics"))]
fn watch(base: usize, size: usize) {
    let Ok(list) = std::env::var("VICTORY_WATCH") else {
        return;
    };
    let rvas: Vec<usize> = list
        .split(',')
        .filter_map(|r| usize::from_str_radix(r.trim().trim_start_matches("0x"), 16).ok())
        .filter(|&rva| rva + 4 <= size)
        .collect();
    std::thread::spawn(move || {
        let mut seen = vec![None; rvas.len()];
        loop {
            for (&rva, seen) in rvas.iter().zip(&mut seen) {
                // SAFETY: four bytes inside the mapped image, checked above.
                let value = unsafe { ((base + rva) as *const u32).read_volatile() };
                if *seen != Some(value) {
                    eprintln!("VIctory: title+{rva:#x} = {value:#x}");
                    *seen = Some(value);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    });
}

/// Debugging aid: `VICTORY_TIMER_LOG=1` logs the title's timers once a
/// second, at the title profile's places (`frame_time_us`, `limiter_on`,
/// `timer.0` to `timer.N`; none without a profile): the frame time and
/// limiter flag, and each timer's two times, step in seconds and in
/// milliseconds. Whether game time keeps to the wall clock at any frame rate
/// is read from these.
#[cfg(all(windows, feature = "diagnostics"))]
fn timers(base: usize, size: usize) {
    if std::env::var("VICTORY_TIMER_LOG").ok().as_deref() != Some("1") {
        return;
    }
    let place = |name: &str| victory_profile::get().and_then(|p| p.place(name)).map(|at| at as usize);
    let (Some(frame_us), Some(limiter_on)) = (place("frame_time_us"), place("limiter_on")) else {
        eprintln!("VIctory: VICTORY_TIMER_LOG needs a title profile with the timers' places: off");
        return;
    };
    let timers: Vec<usize> = (0..).map_while(|i| place(&format!("timer.{i}"))).collect();
    if timers.iter().chain([&frame_us, &limiter_on]).any(|&rva| rva + 0x14 > size) {
        return;
    }
    std::thread::spawn(move || {
        let start = std::time::Instant::now();
        let u32_at = |rva: usize| {
            // SAFETY: inside the mapped image (checked above), title data.
            unsafe { ((base + rva) as *const u32).read_volatile() }
        };
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let lines: Vec<String> = timers
                .iter()
                .map(|&t| {
                    let step = f32::from_bits(u32_at(t + 0xc));
                    format!("{} {} {step:.4} {}", u32_at(t), u32_at(t + 4), u32_at(t + 0x10))
                })
                .collect();
            eprintln!(
                "VIctory: the title's timers at {} ms: frame_us {} limiter {} frames {}; timers (time ms, frames, step s, step ms): {}",
                start.elapsed().as_millis(),
                u32_at(frame_us),
                u32_at(limiter_on) & 0xff,
                victory_hle::frames_begun(),
                lines.join(" | ")
            );
        }
    });
}

/// Debugging aid (every build): `VICTORY_SETTINGS_DUMP=<file>` appends the title's
/// graphics settings object (`victory_loader::frame_rate::settings_snapshot`,
/// at the title profile's `settings.*` places; off without them)
/// to the file each time it changes, checked every 2 s, with the console
/// profile in the header. Runs on the Series S and the Series X profile
/// side by side show which of its fields are the quality the title picks
/// per console.
///
/// `VICTORY_SETTINGS_SET=<offset>:<value>[,<offset>:<value>..]` (hex; a
/// 32-bit value at that offset of the object, below 0x400) writes those
/// fields whenever they hold something else (checked every 2 ms in the first
/// minute, then every 2 s): for trying a
/// field the dumps show (a Series S value on the Series X profile). The
/// title reads some fields only when it applies its settings; nothing here
/// makes it do so. With either variable alone the other part is left out.
#[cfg(windows)]
fn settings_dump(base: usize, size: usize) {
    use victory_loader::frame_rate::{SETTINGS_BYTES, SettingsPlace, settings_snapshot, settings_text};
    let file = std::env::var("VICTORY_SETTINGS_DUMP").ok();
    let hex = |s: &str| u64::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    let sets: Vec<(usize, u32)> = std::env::var("VICTORY_SETTINGS_SET")
        .unwrap_or_default()
        .split(',')
        .filter_map(|p| p.split_once(':'))
        .filter_map(|(at, value)| Some((hex(at)? as usize, u32::try_from(hex(value)?).ok()?)))
        .filter(|&(at, _)| at + 4 <= SETTINGS_BYTES)
        .collect();
    if file.is_none() && sets.is_empty() {
        return;
    }
    let place = |name: &str| victory_profile::get().and_then(|p| p.place(name)).map(|v| v as usize);
    let (Some(root), Some(slot), Some(method), Some(offset)) =
        (place("settings.root"), place("settings.slot"), place("settings.method"), place("settings.offset"))
    else {
        eprintln!("VIctory: VICTORY_SETTINGS_DUMP and VICTORY_SETTINGS_SET need a title profile with the settings' places: off");
        return;
    };
    let settings = SettingsPlace { root, slot, method, offset };
    let console = victory_hle::console::current().name();
    std::thread::spawn(move || {
        let start = std::time::Instant::now();
        let mut last: Option<Vec<u8>> = None;
        loop {
            // With fields to set: every 2 ms for the first minute, so that
            // they are written within milliseconds of the title making its
            // settings (it sizes what it makes by them soon after); then,
            // and without any, every 2 s.
            let soon = !sets.is_empty() && start.elapsed().as_secs() < 60;
            std::thread::sleep(std::time::Duration::from_millis(if soon { 2 } else { 2000 }));
            // SAFETY: the title's image, mapped for the life of the process.
            let Some((at, mut bytes)) = (unsafe { settings_snapshot(base, size, settings) }) else {
                continue;
            };
            for &(field, value) in &sets {
                let now = u32::from_le_bytes([bytes[field], bytes[field + 1], bytes[field + 2], bytes[field + 3]]);
                if now != value {
                    // SAFETY: inside the settings object just read (title
                    // data, writable: the title stores its settings there).
                    unsafe { ((at + field) as *mut u32).write_unaligned(value) };
                    bytes[field..field + 4].copy_from_slice(&value.to_le_bytes());
                    eprintln!("VIctory: VICTORY_SETTINGS_SET: +{field:#x} was {now:#x}, now {value:#x}");
                }
            }
            let Some(file) = &file else {
                continue;
            };
            if last.as_ref() == Some(&bytes) {
                continue;
            }
            let label = format!("{console} settings, {} s in, frame {}", start.elapsed().as_secs(), victory_hle::frames_begun());
            let text = settings_text(&label, at, &bytes);
            use std::io::Write;
            match std::fs::OpenOptions::new().create(true).append(true).open(file) {
                Ok(mut f) => {
                    let _ = f.write_all(text.as_bytes());
                }
                Err(e) => eprintln!("VIctory: VICTORY_SETTINGS_DUMP={file}: {e}"),
            }
            last = Some(bytes);
        }
    });
}

/// Debugging aid: `VICTORY_POKE=<rva>:<byte>,...` (hex) writes the byte at
/// each title+rva twice a second. A title that ends itself when its main
/// loop has not ticked for a while (the game: 30 s) runs on
/// through slower frames with its tick flag poked. The address must be
/// writable title data.
#[cfg(all(windows, feature = "diagnostics"))]
fn poke(base: usize, size: usize) {
    let Ok(list) = std::env::var("VICTORY_POKE") else {
        return;
    };
    let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    let pokes: Vec<(usize, u8)> = list
        .split(',')
        .filter_map(|p| p.split_once(':'))
        .filter_map(|(rva, byte)| Some((hex(rva)?, u8::try_from(hex(byte)?).ok()?)))
        .filter(|&(rva, _)| rva < size)
        .collect();
    std::thread::spawn(move || {
        loop {
            for &(rva, byte) in &pokes {
                // SAFETY: a byte inside the mapped image, checked above.
                unsafe { ((base + rva) as *mut u8).write_volatile(byte) };
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });
}

/// DLLs the host or our runtime provide are never taken from the title.
#[cfg(windows)]
fn title_dll(host: &victory_hle::HostPolicy, dll: &str) -> bool {
    !host.allows(dll) && !victory_hle::registry().iter().any(|m| m.serves(dll))
}

/// The DLLs among `imported` (the main image's static imports) that must
/// come from the title's folder (`wanted`) but were not mapped from it:
/// none of their imports can be bound. Each named once, case ignored.
#[cfg(any(windows, test))]
fn absent_title_dlls(
    imported: &[&str],
    mapped: &[&str],
    wanted: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut absent: Vec<String> = Vec::new();
    for &dll in imported {
        let known = |list: &[&str]| list.iter().any(|m| m.eq_ignore_ascii_case(dll));
        if wanted(dll) && !known(mapped) && !absent.iter().any(|a| a.eq_ignore_ascii_case(dll)) {
            absent.push(dll.to_owned());
        }
    }
    absent
}

/// Title DLLs the title loads itself (`LoadLibrary`) that nothing imports,
/// e.g. The title's upscaler behind its FidelityFX loader.
#[cfg(windows)]
struct LateDlls {
    host: victory_hle::HostPolicy,
    title_dir: std::path::PathBuf,
    cache_dir: std::path::PathBuf,
    policy: victory_loader::UnimplementedPolicy,
    /// Every title DLL mapped so far, to bind new ones against.
    mapped: std::sync::Mutex<Vec<(String, victory_loader::LoadedImage)>>,
    lock: LoaderLock,
}

#[cfg(windows)]
impl LateDlls {
    /// Every `LoadLibrary` of the title comes here first. Returns a title
    /// image called `file`, mapping it and the title DLLs it needs first,
    /// binding them and running their `DllMain` on the calling thread, as
    /// the Windows loader would; `None` if `file` is no title image.
    fn load(
        &self,
        file: &str,
        show: impl Fn(&str, victory_loader::BindReport),
    ) -> Result<Option<usize>> {
        use victory_hle::runtime::{forget_image, image_named, set_image_path};
        // Waits while another thread initialises a DLL; a `DllMain` that
        // loads another DLL re-enters.
        self.lock.hold(|| {
            if let Some(base) = image_named(file) {
                return Ok(Some(base));
            }
            let new = {
                let mut mapped = self.mapped.lock().unwrap_or_else(|e| e.into_inner());
                let wanted = |dll: &str| title_dll(&self.host, dll) && image_named(dll).is_none();
                let new = victory_loader::load_title_dll(
                    file,
                    &self.title_dir,
                    &self.cache_dir,
                    &wanted,
                )?;
                let hle = victory_hle::HleResolver::new(self.host.clone());
                let old = victory_loader::WithTitleDlls {
                    inner: &hle,
                    dlls: &mapped,
                };
                let resolver = victory_loader::WithTitleDlls {
                    inner: &old,
                    dlls: &new,
                };
                for (name, dll) in &new {
                    println!(
                        "title dll      {name} at {:#x} (loaded by the title)",
                        dll.base()
                    );
                    show(name, dll.bind_imports(&resolver, self.policy)?);
                    let path = victory_loader::file_in(&self.title_dir, name).unwrap_or_else(|| self.title_dir.join(name));
                    set_image_path(dll.base(), &path);
                }
                // Visible before their `DllMain`s run, which may load more.
                mapped.extend(new.iter().cloned());
                new
            };
            let failed = new.iter().enumerate().find_map(|(i, (name, dll))| {
                // SAFETY: bound above, dependencies attached first.
                let attached = unsafe { dll.attach() };
                attached
                    .err()
                    .map(|e| (i, e.context(format!("attaching {name}"))))
            });
            let Some((i, error)) = failed else {
                return Ok(new.last().map(|(_, dll)| dll.base()));
            };
            // As `LoadLibrary` does when a `DllMain` fails: detach what this
            // load attached (the failed one too) and unmap all of it.
            let bases: Vec<_> = new.iter().map(|(_, d)| d.base()).collect();
            self.mapped
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(_, d)| !bases.contains(&d.base()));
            for (_, done) in new[..=i].iter().rev() {
                // SAFETY: attached (or failing to) on this thread just now.
                unsafe { done.detach() };
            }
            for (_, dll) in new {
                forget_image(dll.base());
                // SAFETY: detached, and no title code holds it yet.
                unsafe { dll.unload() };
            }
            Err(error)
        })
    }
}

/// The Windows loader lock's shape: one thread at a time, re-entered by
/// the thread that holds it.
#[cfg(windows)]
#[derive(Default)]
struct LoaderLock {
    owner: std::sync::Mutex<(Option<std::thread::ThreadId>, usize)>,
    free: std::sync::Condvar,
}

#[cfg(windows)]
impl LoaderLock {
    fn hold<T>(&self, f: impl FnOnce() -> T) -> T {
        let me = std::thread::current().id();
        let lock = || self.owner.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut owner = lock();
            while owner.0.is_some_and(|o| o != me) {
                owner = self.free.wait(owner).unwrap_or_else(|e| e.into_inner());
            }
            *owner = (Some(me), owner.1 + 1);
        }
        let result = f();
        let mut owner = lock();
        owner.1 -= 1;
        if owner.1 == 0 {
            owner.0 = None;
            self.free.notify_one();
        }
        result
    }
}

#[cfg(test)]
mod absent_tests {
    use super::absent_title_dlls;

    #[test]
    fn title_dlls_missing_from_the_folder_are_named_once() {
        // The host provides kernel32, our runtime d3d12_xs; the rest are the
        // title's own (#930: the four DLLs beside the executable missing).
        let wanted = |dll: &str| {
            !["KERNEL32.dll", "d3d12_xs.dll"]
                .iter()
                .any(|h| h.eq_ignore_ascii_case(dll))
        };
        let imported = [
            "KERNEL32.dll",
            "d3d12_xs.dll",
            "XboxBvhBuilder.dll",
            "MSVCP140.dll",
            "Middleware.dll",
            "xboxbvhbuilder.dll",
        ];
        let mapped = ["msvcp140.dll"];
        assert_eq!(
            absent_title_dlls(&imported, &mapped, &wanted),
            ["XboxBvhBuilder.dll", "Middleware.dll"]
        );
    }

    #[test]
    fn a_complete_package_has_nothing_absent() {
        let wanted = |dll: &str| dll.starts_with("Title");
        assert!(absent_title_dlls(&["Title.dll", "Host.dll"], &["TITLE.DLL"], &wanted).is_empty());
        assert!(absent_title_dlls(&[], &[], &wanted).is_empty());
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::sync::{Arc, Mutex};

    #[test]
    fn loader_lock_is_reentrant_and_exclusive() {
        let lock = Arc::new(super::LoaderLock::default());
        assert_eq!(lock.hold(|| lock.hold(|| 7)), 7);
        let order = Arc::new(Mutex::new(Vec::new()));
        let other = lock.hold(|| {
            let (theirs, their_order) = (lock.clone(), order.clone());
            let other = std::thread::spawn(move || {
                theirs.hold(|| their_order.lock().unwrap().push(2));
            });
            std::thread::sleep(std::time::Duration::from_millis(50));
            order.lock().unwrap().push(1);
            other
        });
        other.join().unwrap();
        assert_eq!(*order.lock().unwrap(), [1, 2]);
    }

    #[test]
    fn cpu_feature_check_matches_host() {
        let skip = std::env::var(super::SKIP_CPU_CHECK_ENV).ok();
        #[cfg(target_arch = "x86_64")]
        let expected_ok =
            std::arch::is_x86_feature_detected!("avx2") || skip.as_deref() == Some("1");
        #[cfg(not(target_arch = "x86_64"))]
        let expected_ok = true;
        assert_eq!(super::check_cpu_features().is_ok(), expected_ok);
    }
}

#[cfg(test)]
mod cpu_check_tests {
    use super::{SKIP_CPU_CHECK_ENV, check_cpu_features_with};

    #[test]
    fn avx2_present_passes() {
        assert!(check_cpu_features_with(true, None).is_ok());
        assert!(check_cpu_features_with(true, Some("0")).is_ok());
        assert!(check_cpu_features_with(true, Some("1")).is_ok());
    }

    #[test]
    fn avx2_missing_fails_with_clear_error() {
        for skip in [None, Some(""), Some("0"), Some("true")] {
            let err = check_cpu_features_with(false, skip).unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains("AVX2"), "unexpected error: {msg}");
            assert!(msg.contains("Xbox Series"), "unexpected error: {msg}");
            assert!(msg.contains(SKIP_CPU_CHECK_ENV), "unexpected error: {msg}");
        }
    }

    #[test]
    fn skip_env_var_bypasses_missing_avx2() {
        assert!(check_cpu_features_with(false, Some("1")).is_ok());
    }
}

#[cfg(not(windows))]
pub fn run(_: &Path, _: Unimplemented, _: bool, _: bool, _: Console) -> Result<()> {
    anyhow::bail!("running titles requires Windows")
}
