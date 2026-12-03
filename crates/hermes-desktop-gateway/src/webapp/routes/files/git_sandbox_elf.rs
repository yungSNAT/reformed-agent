use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::Once;

use rustix::fs::FileType;

use super::git_mount::MountInfo;
use super::git_sandbox_linux::{pin_system_path, ACCESS_READ_EXEC_FILE, ACCESS_READ_FILE};
use super::roots::RefusedEntry;

/// The Debian multiarch tuple for a Rust `std::env::consts::ARCH` value.
pub(crate) fn multiarch(arch: &str, little_endian: bool) -> String {
    match (arch, little_endian) {
        ("powerpc64", true) => "powerpc64le-linux-gnu".into(),
        _ => format!("{arch}-linux-gnu"),
    }
}

/// Where an object's `DT_NEEDED` names are looked up, in order: its absolute search entries
/// (`$ORIGIN` ones are skipped), then the default library directories. Only the object's own
/// entries are used, though the loader also searches the `DT_RPATH` of the objects that loaded
/// it: a library found only there is not granted, so git fails to start.
fn lib_dirs(search: &[String]) -> Vec<PathBuf> {
    let tuple = multiarch(std::env::consts::ARCH, cfg!(target_endian = "little"));
    let defaults = [
        format!("/lib/{tuple}"),
        format!("/usr/lib/{tuple}"),
        "/lib64".into(),
        "/usr/lib64".into(),
        "/lib".into(),
        "/usr/lib".into(),
        "/usr/local/lib".into(),
    ];
    search
        .iter()
        .flat_map(|s| s.split(':'))
        .filter(|dir| dir.starts_with('/') && !dir.contains('$'))
        .map(String::from)
        .chain(defaults)
        .map(PathBuf::from)
        .collect()
}
const PT_LOAD: u64 = 1;
const PT_DYNAMIC: u64 = 2;
const PT_INTERP: u64 = 3;
const DT_NEEDED: u64 = 1;
const DT_STRTAB: u64 = 5;
const DT_RPATH: u64 = 15;
const DT_RUNPATH: u64 = 29;

fn le(img: &[u8], at: usize, n: usize) -> Option<u64> {
    let bytes = img.get(at..at.checked_add(n)?)?;
    Some(
        bytes
            .iter()
            .rev()
            .fold(0, |acc, &b| (acc << 8) | u64::from(b)),
    )
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct ElfDeps {
    /// The loader (`PT_INTERP`).
    pub(crate) interp: Option<String>,
    pub(crate) needed: Vec<String>,
    /// The raw `DT_RUNPATH` strings, or the `DT_RPATH` ones when there is no `DT_RUNPATH`, as
    /// the loader ignores `DT_RPATH` then.
    pub(crate) search: Vec<String>,
}

/// The loader and dynamic dependencies of a little-endian ELF64 image.
pub(crate) fn elf_deps(img: &[u8]) -> Option<ElfDeps> {
    if !img.starts_with(b"\x7fELF\x02\x01") {
        return None;
    }
    let phoff = usize::try_from(le(img, 0x20, 8)?).ok()?;
    let phdrs = (0..le(img, 0x38, 2)? as usize)
        .map(|i| {
            let p = phoff.checked_add(i * 56)?;
            // p_type, p_offset, p_vaddr, p_filesz
            Some([
                le(img, p, 4)?,
                le(img, p + 8, 8)?,
                le(img, p + 16, 8)?,
                le(img, p + 32, 8)?,
            ])
        })
        .collect::<Option<Vec<_>>>()?;
    let cstr = |off: u64| {
        let s = img.get(usize::try_from(off).ok()?..)?;
        let end = s.iter().position(|&b| b == 0)?;
        Some(String::from_utf8_lossy(&s[..end]).into_owned())
    };
    let interp = phdrs
        .iter()
        .find(|p| p[0] == PT_INTERP)
        .and_then(|p| cstr(p[1]));
    let Some(dynamic) = phdrs.iter().find(|p| p[0] == PT_DYNAMIC) else {
        return Some(ElfDeps {
            interp,
            ..ElfDeps::default()
        });
    };
    let entries: Vec<(u64, u64)> = (0..dynamic[3] / 16)
        .map_while(|i| {
            let at = usize::try_from(dynamic[1].checked_add(i * 16)?).ok()?;
            Some((le(img, at, 8)?, le(img, at + 8, 8)?))
        })
        .take_while(|&(tag, _)| tag != 0)
        .collect();
    let strtab = entries.iter().find(|e| e.0 == DT_STRTAB)?.1;
    let load = phdrs
        .iter()
        .find(|p| p[0] == PT_LOAD && p[2] <= strtab && strtab - p[2] < p[3])?;
    let base = (strtab - load[2]).checked_add(load[1])?;
    let strings = |tag: u64| -> Vec<String> {
        entries
            .iter()
            .filter(|e| e.0 == tag)
            .filter_map(|e| cstr(base.checked_add(e.1)?))
            .collect()
    };
    let runpath = strings(DT_RUNPATH);
    let search = if runpath.is_empty() {
        strings(DT_RPATH)
    } else {
        runpath
    };
    Some(ElfDeps {
        interp,
        needed: strings(DT_NEEDED),
        search,
    })
}

/// musl reads its search path from `/etc/ld-musl-<arch>.path`, named after its loader.
pub(crate) fn musl_path_file(interp: &str) -> Option<PathBuf> {
    let name = Path::new(interp).file_name()?.to_str()?;
    let arch = name.strip_prefix("ld-musl-")?.strip_suffix(".so.1")?;
    Some(PathBuf::from(format!("/etc/ld-musl-{arch}.path")))
}

/// Reads the object an `O_PATH` descriptor pins: its `/proc/self/fd` link reopens that inode, not
/// whatever now sits at the path.
pub(crate) fn read_pinned(fd: &OwnedFd) -> Option<Vec<u8>> {
    std::fs::read(format!("/proc/self/fd/{}", fd.as_raw_fd())).ok()
}

/// Each file `git_bin` needs to start, with its access: `/etc/ld.so.cache` and musl's
/// `/etc/ld-musl-<arch>.path` are read, the loader and every shared object `git_bin` loads are
/// read and executed. The sandbox grants these files, never a library tree. `None` when `git_bin`
/// or an object it loads is refused: each is pinned and checked before a byte of it is read.
pub(crate) fn runtime_files(
    git_bin: &Path,
    refused: &[RefusedEntry],
    mounts: Option<&[MountInfo]>,
) -> Option<Vec<(PathBuf, u64)>> {
    runtime_files_with(git_bin, refused, mounts, read_pinned)
}

/// [`runtime_files`], reading each pinned object with `read`.
pub(crate) fn runtime_files_with(
    git_bin: &Path,
    refused: &[RefusedEntry],
    mounts: Option<&[MountInfo]>,
    mut read: impl FnMut(&OwnedFd) -> Option<Vec<u8>>,
) -> Option<Vec<(PathBuf, u64)>> {
    let mut files = vec![(PathBuf::from("/etc/ld.so.cache"), ACCESS_READ_FILE)];
    let mut queue = vec![git_bin.to_path_buf()];
    while let Some(obj) = queue.pop() {
        let pinned = pin_system_path(&obj, FileType::RegularFile, refused, mounts)?;
        let Some(deps) = pinned
            .and_then(|fd| read(&fd))
            .as_deref()
            .and_then(elf_deps)
        else {
            static UNREADABLE: Once = Once::new();
            if obj == git_bin {
                UNREADABLE.call_once(|| {
                    let why = format!(
                        "{} is unreadable or not a 64-bit little-endian ELF, so no library is granted",
                        git_bin.display()
                    );
                    tracing::warn!("{why}");
                });
            }
            continue;
        };
        for dep in object_deps(&obj, deps) {
            if !files.contains(&dep) {
                queue.push(dep.0.clone());
                files.push(dep);
            }
        }
    }
    Some(files)
}

/// The files `obj`, whose dependencies are `deps`, needs: its loader and musl's search path file
/// when present, and each library found by name.
fn object_deps(obj: &Path, deps: ElfDeps) -> Vec<(PathBuf, u64)> {
    let dirs = lib_dirs(&deps.search);
    // A name with a slash is a path the loader opens as it is: never granted.
    let libs = deps
        .needed
        .into_iter()
        .filter(|name| !name.contains('/'))
        .filter_map(|name| {
            let lib = dirs.iter().map(|dir| dir.join(&name)).find(|p| p.is_file());
            static MISSING: Once = Once::new();
            if lib.is_none() {
                MISSING.call_once(|| {
                    let why = format!(
                        "{name}, needed by {}, was not found: the sandboxed git may not start",
                        obj.display()
                    );
                    tracing::warn!("{why}");
                });
            }
            lib
        });
    let musl = deps
        .interp
        .as_deref()
        .and_then(musl_path_file)
        .filter(|p| p.is_file())
        .map(|p| (p, ACCESS_READ_FILE));
    let interp = deps
        .interp
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_file());
    let objects = interp.into_iter().chain(libs);
    musl.into_iter()
        .chain(objects.map(|p| (p, ACCESS_READ_EXEC_FILE)))
        .collect()
}
