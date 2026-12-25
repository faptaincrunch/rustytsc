//! Builds (or finds) FreeRDP 3 and generates bindings.
//!
//! Vendored mode builds `vendor/FreeRDP` as shared libraries into `OUT_DIR`, with the
//! client channel set this project needs and none of FreeRDP's own clients or servers.
//! The library directory is exported as `DEP_FREERDP3_LIBDIR` so binaries can embed an
//! rpath (see `crates/freerdp/build.rs`).

use std::env;
use std::path::PathBuf;

/// Locate or build FreeRDP, emit link flags, then generate `bindings.rs`.
fn main() {
    println!("cargo:rerun-if-changed=wrapper.h");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=FREERDP_SYS_JOBS");

    // `--features system` wins over the default `vendored` feature.
    let include_dirs = if env::var_os("CARGO_FEATURE_SYSTEM").is_some() {
        system()
    } else {
        vendored()
    };

    export_version(&include_dirs);
    generate_bindings(&include_dirs);
}

/// Export FreeRDP's minor version (from `freerdp/version.h`) as `DEP_FREERDP3_VERSION_MINOR`,
/// so dependents can adapt to API added in later 3.x releases. Panics if the header is
/// missing or unreadable.
fn export_version(include_dirs: &[PathBuf]) {
    let header = include_dirs
        .iter()
        .map(|d| d.join("freerdp/version.h"))
        .find(|p| p.exists())
        .unwrap_or_else(|| panic!("freerdp/version.h not found in {include_dirs:?}"));
    let text = std::fs::read_to_string(&header).expect("read freerdp/version.h");
    let minor = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("#define FREERDP_VERSION_MINOR"))
        .and_then(|v| v.trim().parse::<u32>().ok())
        .expect("FREERDP_VERSION_MINOR in freerdp/version.h");
    println!("cargo:version_minor={minor}");
}

/// Use the system FreeRDP via pkg-config (≥ 3.11) and return its include dirs. Panics
/// (failing the build) if any of the three libraries is missing.
fn system() -> Vec<PathBuf> {
    let mut includes = Vec::new();
    for lib in ["freerdp-client3", "freerdp3", "winpr3"] {
        let l = pkg_config::Config::new()
            .atleast_version("3.11")
            .probe(lib)
            .unwrap_or_else(|e| panic!("pkg-config could not find {lib}: {e}"));
        includes.extend(l.include_paths);
    }
    includes
}

/// Build `vendor/FreeRDP` with CMake into `OUT_DIR` (shared libs, client channels only),
/// emit link and rpath flags, and return the installed include dirs. Panics if the
/// submodule is missing or the CMake build fails.
#[cfg(feature = "vendored")]
fn vendored() -> Vec<PathBuf> {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let src = manifest.join("../../vendor/FreeRDP");
    assert!(
        src.join("CMakeLists.txt").exists(),
        "vendor/FreeRDP is missing: run `git submodule update --init`"
    );
    // Rebuild only when the checked-out FreeRDP commit changes, not on every source file.
    // Without a git HEAD to watch (a source tree with no .git, or a gitdir this build can't
    // reach), watch the sources instead: with no trigger on them at all, cargo would never
    // notice a new FreeRDP.
    let watch = git_dir(&src).map(|d| d.join("HEAD")).filter(|h| h.is_file()).unwrap_or_else(|| src.clone());
    println!("cargo:rerun-if-changed={}", watch.display());

    let src = patched(&src, &manifest.join("patches"));
    let mut cfg = cmake::Config::new(&src);
    cfg.generator("Ninja").profile("RelWithDebInfo");
    if let Ok(jobs) = env::var("FREERDP_SYS_JOBS") {
        cfg.build_arg(format!("-j{jobs}"));
    }

    let on = |c: &mut cmake::Config, keys: &[&str]| {
        for k in keys {
            c.define(k, "ON");
        }
    };
    let off = |c: &mut cmake::Config, keys: &[&str]| {
        for k in keys {
            c.define(k, "OFF");
        }
    };

    on(
        &mut cfg,
        &[
            "BUILD_SHARED_LIBS",
            "WITH_CLIENT",
            "WITH_CLIENT_COMMON",
            "WITH_CLIENT_CHANNELS",
            "WITH_CHANNELS",
            "WITH_SIMD",
            // codecs
            "WITH_FFMPEG",
            // Every WINPR_ASSERT checked (log and abort) in release builds too: with it off
            // they become assert(), which NDEBUG compiles out. A broken invariant on a path
            // that handles server data should abort, not run on. Costs no measurable time.
            "WITH_VERBOSE_WINPR_ASSERT",
            "WITH_SWSCALE",
            "WITH_DSP_FFMPEG",
            "WITH_VIDEO_FFMPEG",
            "WITH_JPEG",
            "WITH_OPUS",
            // auth / security
            "WITH_KRB5",
            "WITH_AAD",
            "WITH_SMARTCARD_PCSC",
            // devices
            "WITH_PULSE",
            "WITH_CUPS",
            "WITH_FUSE",
            "WITH_URIPARSER",
            // transport: FreeRDP's reliable UDP client (MS-RDPEUDP, RDPEUDP2, RDPEMT; marked
            // experimental). Dynamic channels move to the UDP tunnel when the server offers
            // it; /tcp-only (SupportMultitransportUdp off) declines it. Lossy UDP isn't in
            // FreeRDP.
            "WITH_RDPEUDP",
            "CHANNEL_URBDRC",
            "CHANNEL_URBDRC_CLIENT",
            "CHANNEL_RDPECAM",
            "CHANNEL_RDPECAM_CLIENT",
            "CHANNEL_RDPEWA",
            "CHANNEL_RDPEWA_CLIENT",
        ],
    );
    off(
        &mut cfg,
        &[
            "BUILD_TESTING",
            // FreeRDP's own GPU H.264 decode (experimental): our GPU pipeline decodes H.264
            // itself (crates/media); GDI keeps FreeRDP's software decoder.
            "WITH_FFMPEG_HWACCEL",
            "WITH_CLIENT_SDL",
            "WITH_X11",
            "WITH_WAYLAND",
            "WITH_SERVER",
            "WITH_SERVER_CHANNELS",
            "WITH_SHADOW",
            "WITH_PROXY",
            "WITH_PLATFORM_SERVER",
            "WITH_SAMPLE",
            "WITH_MANPAGES",
            "WITH_WINPR_TOOLS",
            "WITH_INSTALL_CLIENT_DESKTOP_FILES",
            "WITH_WEBVIEW",
            "WITH_ALSA",
            "WITH_OSS",
            "WITH_OPENH264",
            "WITH_CCACHE",
            "WITH_CLANG_FORMAT",
            // FreeRDP-only extensions with unstable ABI; not used by Windows servers.
            "WITH_GFX_AV1",
            "WITH_GFX_AV2",
            "WITH_GFX_AZURE",
            // Channels new in 3.35 whose clients FreeRDP loads by itself with UDP or a plugin:
            // the mouse cursor's (MS-RDPEMSC), which would answer the server beside ours
            // (crates/freerdp/src/mousecursor.rs); the core input's (MS-RDPECI), which would
            // take the input off the paths tested here; a screen reader's relay.
            "CHANNEL_RDPEMSC",
            "CHANNEL_RDPEMSC_CLIENT",
            "CHANNEL_RDPECI",
            "CHANNEL_RDPECI_CLIENT",
            "CHANNEL_RDACCESS",
            "CHANNEL_RDACCESS_CLIENT",
            // Not a client's.
            "WITH_RDPEUDP_SERVER",
            "WITH_SDL_AUDIO",
            // FreeRDP's default, made explicit: with it on, a `/option` line in an .rdp
            // file is a command-line switch, which no trust check here would see.
            "WITH_EMBEDDED_CLI_IN_RDP_FILES",
        ],
    );
    harden(&mut cfg);
    // Keep our install self-contained.
    cfg.define("CMAKE_INSTALL_LIBDIR", "lib");

    tune(&mut cfg, &manifest.join("../../scripts/check-patches.c"));

    let dst = cfg.build();
    let libdir = dst.join("lib");
    println!("cargo:rustc-link-search=native={}", libdir.display());
    for lib in ["freerdp-client3", "freerdp3", "winpr3"] {
        println!("cargo:rustc-link-lib=dylib={lib}");
    }
    // Lets this crate's own tests find the libraries at run time.
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", libdir.display());
    // Exposed to dependents as DEP_FREERDP3_LIBDIR / DEP_FREERDP3_ROOT.
    println!("cargo:libdir={}", libdir.display());
    println!("cargo:root={}", dst.display());

    let inc = dst.join("include");
    vec![inc.join("freerdp3"), inc.join("winpr3")]
}

/// A copy of the FreeRDP sources at `src` in `OUT_DIR`, with every `*.patch` of `patches`
/// applied in the order of their names: `vendor/FreeRDP` is a submodule at a release of
/// FreeRDP's, and stays as it is. Panics if one doesn't apply (a new FreeRDP: adapt the
/// patch, or drop it if FreeRDP has the change).
#[cfg(feature = "vendored")]
fn patched(src: &std::path::Path, patches: &std::path::Path) -> PathBuf {
    println!("cargo:rerun-if-changed={}", patches.display());
    let to = PathBuf::from(env::var("OUT_DIR").unwrap()).join("freerdp-src");
    if to.exists() {
        std::fs::remove_dir_all(&to).unwrap_or_else(|e| panic!("{}: {e}", to.display()));
    }
    copy_tree(src, &to).unwrap_or_else(|e| panic!("copying {} to {}: {e}", src.display(), to.display()));
    let mut files: Vec<PathBuf> = std::fs::read_dir(patches)
        .unwrap_or_else(|e| panic!("{}: {e}", patches.display()))
        .map(|f| f.unwrap().path())
        .filter(|f| f.extension().is_some_and(|x| x == "patch"))
        .collect();
    files.sort();
    for file in files {
        let done = std::process::Command::new("patch")
            .args(["-p1", "--forward", "--fuzz=0", "--batch", "-i"])
            .arg(&file)
            .current_dir(&to)
            .status()
            .unwrap_or_else(|e| panic!("running `patch` (is it installed?): {e}"));
        assert!(done.success(), "{} doesn't apply to vendor/FreeRDP", file.display());
    }
    to
}

/// Copy the directory `from` to `to`, without git's own files.
#[cfg(feature = "vendored")]
fn copy_tree(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let (path, dest) = (entry.path(), to.join(entry.file_name()));
        if entry.file_name() == ".git" {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&path, &dest)?;
        } else if kind.is_symlink() {
            std::os::unix::fs::symlink(std::fs::read_link(&path)?, &dest)?;
        } else {
            std::fs::copy(&path, &dest)?;
        }
    }
    Ok(())
}

/// The compiler's and the linker's protections for the code that reads what a server
/// sends: checked buffer functions, stack canaries, no jump over the stack's guard page,
/// indirect jumps only to where one may land, and the relocation tables read-only. Named
/// here because they are a distribution's defaults, not the compiler's: Ubuntu's gcc has
/// most of them, Fedora's adds them only inside an rpm build, which ours isn't.
#[cfg(feature = "vendored")]
fn harden(cfg: &mut cmake::Config) {
    // Undefined first: where the compiler or CFLAGS defines it already, a second
    // definition would warn in every file. (Needs optimisation, which RelWithDebInfo has.)
    for flag in ["-U_FORTIFY_SOURCE", "-D_FORTIFY_SOURCE=3", "-fstack-protector-strong", "-fstack-clash-protection"] {
        cfg.cflag(flag);
    }
    match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86_64") => cfg.cflag("-fcf-protection"),
        Ok("aarch64") => cfg.cflag("-mbranch-protection=standard"),
        _ => cfg,
    };
    // The variable replaces LDFLAGS, which CMake would have started it from.
    println!("cargo:rerun-if-env-changed=LDFLAGS");
    let given = env::var("LDFLAGS").unwrap_or_default();
    cfg.define("CMAKE_SHARED_LINKER_FLAGS", format!("{given} -Wl,-z,relro,-z,now").trim_start());
}

/// With `RUSTYTSC_FREERDP_CPU` set (a name for `-march`, such as `znver5`): FreeRDP built for
/// that processor only, and arranged by a run of its decoder. That is a first build that
/// counts what runs, a run of `trainer` (scripts/check-patches.c: made-up pictures, no
/// connection), and the real build after it with the counts. This computer must be able to
/// run code for that processor. Panics if a step fails.
#[cfg(feature = "vendored")]
fn tune(cfg: &mut cmake::Config, trainer: &std::path::Path) {
    println!("cargo:rerun-if-env-changed=RUSTYTSC_FREERDP_CPU");
    println!("cargo:rerun-if-changed={}", trainer.display());
    let Some(cpu) = env::var("RUSTYTSC_FREERDP_CPU").ok().filter(|c| !c.is_empty()) else { return };
    cfg.cflag(format!("-march={cpu}"));

    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let profile = out.join("profile");
    if profile.exists() {
        std::fs::remove_dir_all(&profile).unwrap_or_else(|e| panic!("{}: {e}", profile.display()));
    }
    // In the folder of the real build: the counts are found by the names of the object files.
    let counting = cfg.clone().cflag(format!("-fprofile-generate={}", profile.display())).cflag("-fprofile-update=atomic").build();
    let lib = counting.join("lib");
    let program = out.join("trainer");
    let run = |what: &str, command: &mut std::process::Command| {
        let status = command.status().unwrap_or_else(|e| panic!("{what}: {e}"));
        assert!(status.success(), "{what} failed ({status}): can this computer run code for {cpu}?");
    };
    run(
        "building the decoder's trainer",
        std::process::Command::new("cc")
            .args(["-std=gnu11", "-O2"])
            .arg(format!("-I{}", counting.join("include/freerdp3").display()))
            .arg(format!("-I{}", counting.join("include/winpr3").display()))
            .arg(trainer)
            .arg("-o")
            .arg(&program)
            .args([lib.join("libfreerdp3.so"), lib.join("libwinpr3.so")])
            .arg(format!("-Wl,-rpath,{}", lib.display())),
    );
    run("the decoder's trainer", std::process::Command::new(&program).arg("train").env("WLOG_LEVEL", "OFF").stdout(std::process::Stdio::null()));
    assert!(profile.exists(), "the decoder's trainer left no counts in {}", profile.display());
    // What didn't run is built as ever, not for size.
    for flag in [&format!("-fprofile-use={}", profile.display()), "-fprofile-partial-training", "-Wno-missing-profile"] {
        cfg.cflag(flag);
    }
}

/// The git directory of the checkout at `tree`, if it has one: `tree/.git` itself when it
/// is a directory (a clone of its own), else the directory its `gitdir: <path>` file names
/// (a submodule, in the main checkout or a worktree, or a linked worktree).
#[cfg(feature = "vendored")]
fn git_dir(tree: &std::path::Path) -> Option<PathBuf> {
    let dot_git = tree.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    gitdir_from_file(&std::fs::read_to_string(&dot_git).ok()?, tree)
}

/// The path a `.git` file names (`gitdir: <path>`), relative to `tree`, the directory that
/// holds the file, unless it is absolute. `None` if the text names no path.
#[cfg(feature = "vendored")]
fn gitdir_from_file(text: &str, tree: &std::path::Path) -> Option<PathBuf> {
    let path = text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim();
    (!path.is_empty()).then(|| tree.join(path))
}

/// Neither feature enabled: fail the build with a clear message.
#[cfg(not(feature = "vendored"))]
fn vendored() -> Vec<PathBuf> {
    panic!("enable either the `vendored` (default) or `system` feature of freerdp-sys");
}

/// Run bindgen over `wrapper.h`, restricted to FreeRDP/WinPR headers, and write
/// `OUT_DIR/bindings.rs`. Panics if libclang can't parse the headers.
fn generate_bindings(include_dirs: &[PathBuf]) {
    let mut b = bindgen::Builder::default()
        .header("wrapper.h")
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        // Only FreeRDP/WinPR declarations, not libc and system headers.
        .allowlist_file(r".*/(freerdp3|winpr3)/.*")
        .allowlist_recursively(true)
        .default_enum_style(bindgen::EnumVariation::ModuleConsts)
        .derive_default(true)
        .derive_debug(true)
        .layout_tests(false)
        .generate_comments(false)
        .size_t_is_usize(true)
        // Inline helpers that bindgen can't link against.
        .blocklist_function(".*_inline$");
    for dir in include_dirs {
        b = b.clang_arg(format!("-I{}", dir.display()));
    }
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("bindings.rs");
    b.generate()
        .expect("bindgen failed on FreeRDP headers")
        .write_to_file(&out)
        .expect("could not write bindings");
}
