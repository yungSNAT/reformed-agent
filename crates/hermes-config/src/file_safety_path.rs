//! Path lexical normalization, Windows NT/UNC guards and bounded symlink-chain resolution.

use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};

const MAX_SYMLINK_HOPS: usize = 64;

/// Fold `.` and `..` out of `path` lexically without following symlinks.
pub fn normalize_path_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                let _ = out.pop();
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

pub(super) fn is_nt_namespace_or_remote_unc(raw: &str, windows: bool) -> bool {
    is_nt_namespace_path(raw) || is_remote_unc_path(raw, windows)
}

pub(super) fn nt_namespace_block_message(raw: &str) -> String {
    format!(
        "Access denied: {raw} uses a Windows NT or device namespace prefix \
         (\\??\\, \\\\.\\ or \\\\?\\ other than a drive); use a normal absolute path."
    )
}

fn is_remote_unc_path(raw: &str, windows: bool) -> bool {
    let s = raw.replace('/', "\\");
    let starts_unc = raw.starts_with(r"\\") || (windows && s.starts_with(r"\\"));
    if !starts_unc {
        return false;
    }
    !s.starts_with(r"\\?\")
        && !s.starts_with(r"\\.\")
        && s.strip_prefix(r"\\")
            .and_then(|rest| rest.split_once('\\'))
            .is_some_and(|(host, _)| !host.is_empty() && !is_local_unc_host(host, false))
}

/// Every `\\?\` form but a rooted drive (`\\?\C:\`), plus `\??\`, `\\.\`,
/// `\Device\` and `\GLOBAL??\`, reaches the NT object namespace.
fn is_nt_namespace_path(raw: &str) -> bool {
    let s = raw.replace('/', "\\").to_ascii_lowercase();
    s.starts_with(r"\??\")
        || s.starts_with(r"\\.\")
        || s.starts_with(r"\device\")
        || s.starts_with(r"\global??\")
        || s.strip_prefix(r"\\?\").is_some_and(|rest| {
            !matches!(rest.as_bytes(), [letter, b':', b'\\', ..] if letter.is_ascii_alphabetic())
        })
}

/// On Windows, a local administrative share (`\\localhost\C$\x` or
/// `\\<COMPUTERNAME>.<domain>\C$\x`) names the local `C:\x`; the name checks
/// need that spelling, whilst remote-host gating stays stricter.
pub(super) fn local_drive_spelling(raw: &str, windows: bool) -> PathBuf {
    let s = raw.replace('/', "\\");
    let share = s.strip_prefix(r"\\").and_then(|rest| rest.split_once('\\'));
    if let Some((_, share)) = share.filter(|(host, _)| windows && is_local_unc_host(host, true)) {
        let (drive, tail) = share.split_once('\\').unwrap_or((share, ""));
        if let [letter @ (b'a'..=b'z' | b'A'..=b'Z'), b'$'] = drive.as_bytes() {
            return PathBuf::from(format!("{}:\\{tail}", char::from(*letter)));
        }
    }
    PathBuf::from(raw)
}

fn env_lower(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|val| val.trim().to_ascii_lowercase())
        .filter(|val| !val.is_empty())
}

fn is_local_unc_host(raw_host: &str, allow_unmatched_subdomain: bool) -> bool {
    let host = raw_host.trim_end_matches('.').to_ascii_lowercase();
    if matches!(
        host.as_str(),
        "localhost" | "[::1]" | "0--1.ipv6-literal.net"
    ) || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
    {
        return true;
    }
    let Some(comp) = env_lower("COMPUTERNAME").filter(|name| !name.contains('.')) else {
        return false;
    };
    if (!raw_host.contains('.') && host == comp)
        || (allow_unmatched_subdomain && host.split('.').next() == Some(comp.as_str()))
    {
        return true;
    }
    env_lower("USERDNSDOMAIN")
        .map(|domain| domain.trim_matches('.').to_string())
        .filter(|domain| !domain.is_empty())
        .is_some_and(|domain| host == format!("{comp}.{domain}"))
}

pub(super) fn push_unique(paths: &mut Vec<PathBuf>, path: PathBuf) {
    if !paths.contains(&path) {
        paths.push(path);
    }
}

pub(super) struct ResolvedPathChain {
    pub candidates: Vec<PathBuf>,
    pub traversed_symlinks: Vec<PathBuf>,
    pub hit_hop_limit: bool,
}

/// Follow up to [`MAX_SYMLINK_HOPS`] symlinks (including dangling links and
/// symlinked directory components), returning every intermediate and final
/// resolved path so guards never skip an intermediate hop such as `/dev/stdin`.
pub fn resolve_path_chain(path: &Path) -> Vec<PathBuf> {
    resolve_path_chain_for(path, cfg!(windows)).0
}

pub(super) fn resolve_path_chain_detailed_for(path: &Path, windows: bool) -> ResolvedPathChain {
    if is_nt_namespace_or_remote_unc(&path.to_string_lossy(), windows) {
        return ResolvedPathChain {
            candidates: vec![path.to_path_buf()],
            traversed_symlinks: Vec::new(),
            hit_hop_limit: false,
        };
    }
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    resolve_chain_detailed_from(abs, windows)
}

pub(super) fn resolve_path_chain_for(path: &Path, windows: bool) -> (Vec<PathBuf>, bool) {
    let chain = resolve_path_chain_detailed_for(path, windows);
    (chain.candidates, chain.hit_hop_limit)
}

struct ChainWalk<'a> {
    windows: bool,
    hops_left: usize,
    visited: Vec<PathBuf>,
    traversed_symlinks: Vec<PathBuf>,
    seen: std::collections::HashSet<(PathBuf, Vec<std::ffi::OsString>)>,
    read_link: &'a mut dyn FnMut(&Path) -> std::io::Result<PathBuf>,
    canonicalize: &'a mut dyn FnMut(&Path) -> std::io::Result<PathBuf>,
}

impl ChainWalk<'_> {
    fn finish(self, hit_hop_limit: bool) -> ResolvedPathChain {
        ResolvedPathChain {
            candidates: self.visited,
            traversed_symlinks: self.traversed_symlinks,
            hit_hop_limit,
        }
    }

    fn step_symlink(
        &mut self,
        resolved: &Path,
        target: PathBuf,
        tail: &[Component<'_>],
    ) -> Result<PathBuf, bool> {
        push_unique(&mut self.traversed_symlinks, resolved.to_path_buf());
        if !matches!(
            tail.iter().find(|c| !matches!(c, Component::CurDir)),
            Some(Component::ParentDir)
        ) {
            push_unique(&mut self.visited, resolved.to_path_buf());
        }
        let untrusted = is_nt_namespace_or_remote_unc(&target.to_string_lossy(), self.windows);
        let next = if untrusted {
            target
        } else {
            let mut joined = resolved
                .parent()
                .expect("pushed segment has a parent")
                .join(target);
            for rem in tail {
                joined.push(rem.as_os_str());
            }
            joined
        };
        if self.hops_left == 0 {
            if untrusted {
                push_unique(&mut self.visited, next);
            }
            return Err(true);
        }
        let key = (
            resolved.to_path_buf(),
            tail.iter().map(|c| c.as_os_str().to_os_string()).collect(),
        );
        if !self.seen.insert(key) {
            return Err(false);
        }
        self.hops_left -= 1;
        Ok(next)
    }

    fn walk_once(&mut self, current: &Path) -> Result<PathBuf, bool> {
        let components: Vec<Component<'_>> = current.components().collect();
        let mut resolved = PathBuf::new();
        for (idx, component) in components.iter().enumerate() {
            match component {
                Component::Prefix(_) | Component::RootDir => resolved.push(component.as_os_str()),
                Component::CurDir => {}
                Component::ParentDir => {
                    let _ = resolved.pop();
                }
                Component::Normal(seg) => {
                    resolved.push(seg);
                    if let Ok(target) = (self.read_link)(&resolved) {
                        return self
                            .step_symlink(&resolved, target, &components[idx + 1..])
                            .inspect_err(|_| {
                                if self.visited.is_empty() {
                                    self.visited.push(current.to_path_buf());
                                }
                            });
                    }
                    if let Ok(real) = (self.canonicalize)(&resolved) {
                        resolved = real;
                        if is_nt_namespace_or_remote_unc(&resolved.to_string_lossy(), self.windows)
                        {
                            push_unique(&mut self.visited, resolved);
                            return Err(false);
                        }
                    }
                }
            }
        }
        push_unique(&mut self.visited, resolved);
        Err(false)
    }
}

pub(super) fn resolve_chain_detailed_from(current: PathBuf, windows: bool) -> ResolvedPathChain {
    resolve_chain_detailed_with(current, windows, &mut |p| std::fs::read_link(p), &mut |p| {
        std::fs::canonicalize(p)
    })
}

#[cfg(test)]
pub(super) fn resolve_chain_from(current: PathBuf, windows: bool) -> (Vec<PathBuf>, bool) {
    let chain = resolve_chain_detailed_from(current, windows);
    (chain.candidates, chain.hit_hop_limit)
}

#[cfg(test)]
pub(super) fn resolve_chain_with(
    current: PathBuf,
    windows: bool,
    read_link: &mut dyn FnMut(&Path) -> std::io::Result<PathBuf>,
    canonicalize: &mut dyn FnMut(&Path) -> std::io::Result<PathBuf>,
) -> (Vec<PathBuf>, bool) {
    let chain = resolve_chain_detailed_with(current, windows, read_link, canonicalize);
    (chain.candidates, chain.hit_hop_limit)
}

pub(super) fn resolve_chain_detailed_with(
    mut current: PathBuf,
    windows: bool,
    read_link: &mut dyn FnMut(&Path) -> std::io::Result<PathBuf>,
    canonicalize: &mut dyn FnMut(&Path) -> std::io::Result<PathBuf>,
) -> ResolvedPathChain {
    let mut walk = ChainWalk {
        windows,
        hops_left: MAX_SYMLINK_HOPS,
        visited: Vec::new(),
        traversed_symlinks: Vec::new(),
        seen: std::collections::HashSet::new(),
        read_link,
        canonicalize,
    };
    loop {
        // Stop before calling `read_link` or `canonicalize` on an NT-namespace
        // or remote UNC target so SMB/NTLM or device handles are never opened.
        if is_nt_namespace_or_remote_unc(&current.to_string_lossy(), walk.windows) {
            push_unique(&mut walk.visited, current);
            return walk.finish(false);
        }
        match walk.walk_once(&current) {
            Ok(next) => current = next,
            Err(hit_hop_limit) => return walk.finish(hit_hop_limit),
        }
    }
}

pub(super) fn resolve_for(path: &Path, windows: bool) -> PathBuf {
    resolve_path_chain_for(path, windows)
        .0
        .pop()
        .expect("resolve_path_chain_for returns at least one path")
}
