use std::env;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
    println!("cargo:rerun-if-env-changed=MPV_LIB_DIR");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let is_macos = target_os == "macos";

    // 1. Honor explicit MPV_LIB_DIR override if provided.
    if let Ok(dir) = env::var("MPV_LIB_DIR") {
        let path = PathBuf::from(&dir);
        if path.is_dir() {
            emit_link_dir(&path, is_macos);
            return;
        }
    }

    // 2. Try pkg-config in the default environment first.
    if let Ok(lib) = pkg_config::Config::new().statik(false).probe("mpv") {
        if is_macos {
            for path in &lib.link_paths {
                println!("cargo:rustc-link-arg=-Wl,-rpath,{}", path.display());
            }
        }
        return;
    }

    // 3. Try pkg-config with Homebrew/local pkgconfig fallback directories via subprocess
    //    (without mutating process environment).
    if is_macos && try_pkg_config_with_fallback_paths() {
        return;
    }

    // 4. Direct library directory fallback (handles macOS Homebrew where mpv.pc
    //    lists keg-only Requires.private entries such as libarchive).
    let candidate_dirs: &[&str] = if is_macos {
        &[
            "/opt/homebrew/lib",
            "/opt/homebrew/opt/mpv/lib",
            "/usr/local/lib",
            "/usr/local/opt/mpv/lib",
        ]
    } else {
        &["/usr/local/lib", "/usr/lib", "/usr/lib64"]
    };

    let lib_filename = if is_macos {
        "libmpv.dylib"
    } else {
        "libmpv.so"
    };

    for dir in candidate_dirs {
        let path = Path::new(dir);
        if path.join(lib_filename).exists() {
            emit_link_dir(path, is_macos);
            return;
        }
    }

    // Final fallback on macOS to Homebrew's default prefix.
    if is_macos {
        emit_link_dir(Path::new("/opt/homebrew/lib"), true);
    } else {
        println!("cargo:rustc-link-lib=dylib=mpv");
    }
}

fn emit_link_dir(dir: &Path, is_macos: bool) {
    println!("cargo:rustc-link-search=native={}", dir.display());
    println!("cargo:rustc-link-lib=dylib=mpv");
    if is_macos {
        println!("cargo:rustc-link-arg=-Wl,-rpath,{}", dir.display());
    }
}

fn try_pkg_config_with_fallback_paths() -> bool {
    let mut paths = Vec::new();
    if let Ok(existing) = env::var("PKG_CONFIG_PATH")
        && !existing.is_empty()
    {
        paths.push(existing);
    }
    for extra in [
        "/opt/homebrew/lib/pkgconfig",
        "/opt/homebrew/opt/libarchive/lib/pkgconfig",
        "/usr/local/lib/pkgconfig",
    ] {
        if Path::new(extra).is_dir() {
            paths.push(extra.to_owned());
        }
    }

    if paths.is_empty() {
        return false;
    }

    let joined = paths.join(":");
    let Ok(output) = std::process::Command::new("pkg-config")
        .args(["--libs-only-L", "--libs-only-l", "mpv"])
        .env("PKG_CONFIG_PATH", joined)
        .output()
    else {
        return false;
    };

    if !output.status.success() {
        return false;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut found_mpv = false;
    for token in stdout.split_whitespace() {
        if let Some(dir) = token.strip_prefix("-L") {
            println!("cargo:rustc-link-search=native={dir}");
            println!("cargo:rustc-link-arg=-Wl,-rpath,{dir}");
        } else if let Some(lib) = token.strip_prefix("-l") {
            if lib == "mpv" {
                found_mpv = true;
            }
            println!("cargo:rustc-link-lib=dylib={lib}");
        }
    }
    found_mpv
}
