use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const FFMPEG_LIBS: &[&str] = &[
    "avcodec",
    "avformat",
    "avutil",
    "swscale",
    "swresample",
    "avdevice",
    "avfilter",
    "postproc",
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=FFMPEG_DIR");
    println!("cargo:rerun-if-env-changed=FFMPEG_RUNTIME_DIR");

    if let Err(error) = configure_ffmpeg() {
        println!("cargo:warning=FFmpeg runtime library setup skipped: {error}");
    }
}

fn configure_ffmpeg() -> io::Result<()> {
    let Some(runtime_dir) = ffmpeg_runtime_dir()? else {
        println!(
            "cargo:warning=FFMPEG_DIR/FFMPEG_RUNTIME_DIR is not set; skipping FFmpeg runtime copy"
        );
        return Ok(());
    };

    let profile_dir = profile_dir_from_out_dir()?;
    let dest_dirs = runtime_destination_dirs(&profile_dir);
    let copied = copy_ffmpeg_runtime_libs(&runtime_dir, &dest_dirs)?;

    if copied == 0 {
        println!(
            "cargo:warning=no FFmpeg runtime libraries matching {} were found in {}",
            platform_runtime_hint(),
            runtime_dir.display()
        );
    } else {
        println!(
            "cargo:warning=copied {copied} FFmpeg runtime librar{} to {}",
            if copied == 1 { "y" } else { "ies" },
            dest_dirs
                .iter()
                .map(|dir| dir.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    emit_link_search_paths(&runtime_dir);
    Ok(())
}

fn ffmpeg_runtime_dir() -> io::Result<Option<PathBuf>> {
    if let Some(dir) = env::var_os("FFMPEG_RUNTIME_DIR") {
        return existing_dir(PathBuf::from(dir), "FFMPEG_RUNTIME_DIR").map(Some);
    }

    let Some(ffmpeg_dir) = env::var_os("FFMPEG_DIR") else {
        return Ok(None);
    };
    let ffmpeg_dir = PathBuf::from(ffmpeg_dir);

    let runtime_children: &[&str] = if cfg!(target_os = "windows") {
        &["bin", "lib"]
    } else {
        &["lib", "bin"]
    };

    for child in runtime_children {
        let candidate = ffmpeg_dir.join(child);
        if candidate.is_dir() {
            return Ok(Some(candidate));
        }
    }

    existing_dir(ffmpeg_dir, "FFMPEG_DIR").map(Some)
}

fn existing_dir(path: PathBuf, env_name: &str) -> io::Result<PathBuf> {
    if path.is_dir() {
        Ok(path)
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "{env_name} does not point to an existing directory: {}",
                path.display()
            ),
        ))
    }
}

fn copy_ffmpeg_runtime_libs(source_dir: &Path, dest_dirs: &[PathBuf]) -> io::Result<usize> {
    let mut copied = 0usize;
    for entry in fs::read_dir(source_dir)? {
        let entry = entry?;
        let source = entry.path();
        if !source.is_file() || !is_ffmpeg_runtime_lib(&source) {
            continue;
        }
        for dest_dir in dest_dirs {
            match copy_if_needed(&source, dest_dir) {
                Ok(true) => copied += 1,
                Ok(false) => {}
                Err(error) => {
                    println!(
                        "cargo:warning=failed to copy FFmpeg runtime library {} to {}: {error}",
                        source.display(),
                        dest_dir.display()
                    );
                }
            }
        }
    }

    Ok(copied)
}

fn is_ffmpeg_runtime_lib(path: &Path) -> bool {
    let Some(file_name) = path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    let lower = file_name.to_ascii_lowercase();

    let has_platform_extension = if cfg!(target_os = "windows") {
        lower.ends_with(".dll")
    } else if cfg!(target_os = "macos") {
        lower.ends_with(".dylib")
    } else {
        lower.contains(".so")
    };

    has_platform_extension
        && FFMPEG_LIBS
            .iter()
            .any(|lib| lower.starts_with(lib) || lower.starts_with(&format!("lib{lib}")))
}

fn platform_runtime_hint() -> &'static str {
    if cfg!(target_os = "windows") {
        "*.dll"
    } else if cfg!(target_os = "macos") {
        "lib*.dylib"
    } else {
        "lib*.so*"
    }
}

fn emit_link_search_paths(runtime_dir: &Path) {
    println!("cargo:rustc-link-search=native={}", runtime_dir.display());
    if let Some(parent) = runtime_dir.parent() {
        let lib_dir = parent.join("lib");
        if lib_dir.is_dir() && lib_dir != runtime_dir {
            println!("cargo:rustc-link-search=native={}", lib_dir.display());
        }
    }
}

fn profile_dir_from_out_dir() -> io::Result<PathBuf> {
    let out_dir = PathBuf::from(
        env::var_os("OUT_DIR")
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "OUT_DIR not set"))?,
    );

    out_dir
        .ancestors()
        .nth(3)
        .map(Path::to_path_buf)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "failed to locate target profile dir from OUT_DIR={}",
                    out_dir.display()
                ),
            )
        })
}

fn runtime_destination_dirs(profile_dir: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![profile_dir.to_path_buf()];
    let deps_dir = profile_dir.join("deps");
    if deps_dir.is_dir() || cfg!(target_os = "windows") {
        dirs.push(deps_dir);
    }
    dirs
}

fn copy_if_needed(source: &Path, dest_dir: &Path) -> io::Result<bool> {
    fs::create_dir_all(dest_dir)?;

    let file_name = source
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing file name"))?;
    let dest = dest_dir.join(file_name);

    let source_meta = fs::metadata(source)?;
    if let Ok(dest_meta) = fs::metadata(&dest) {
        if dest_meta.len() == source_meta.len() {
            return Ok(false);
        }
        fs::remove_file(&dest)?;
    }

    fs::copy(source, dest)?;
    Ok(true)
}
