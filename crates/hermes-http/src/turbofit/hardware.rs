// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Memory available now, in MiB. Unknown GPU capacity never authorises a GPU load.

use super::policy::Memory;
use async_trait::async_trait;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

#[async_trait]
pub trait Probe: Send + Sync {
    async fn sample(&self) -> Option<Memory>;
}

pub struct System {
    pub cards: usize,
}

#[async_trait]
impl Probe for System {
    async fn sample(&self) -> Option<Memory> {
        #[cfg(windows)]
        let path = std::env::var("SystemRoot")
            .ok()
            .map(|root| format!(r"{root}\System32\nvidia-smi.exe"));
        #[cfg(windows)]
        let nvidia = path.as_deref();
        #[cfg(not(windows))]
        let nvidia = Some("/usr/bin/nvidia-smi");
        let args = [
            "--query-gpu=index,memory.free",
            "--format=csv,noheader,nounits",
        ];
        let (ram_mib, vram_mib) =
            tokio::join!(available_ram(), available_gpus(self.cards, nvidia, &args));
        Some(Memory {
            ram_mib: ram_mib?,
            vram_mib,
        })
    }
}

async fn command(path: &str, args: &[&str]) -> Option<String> {
    let mut process = Command::new(path);
    process.env_clear().env("LC_ALL", "C");
    #[cfg(windows)]
    {
        process.env("SystemRoot", std::env::var_os("SystemRoot")?);
        process.creation_flags(0x0800_0000); // CREATE_NO_WINDOW for periodic probes.
    }
    let wait = process
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(Duration::from_secs(4), wait)
        .await
        .ok()?
        .ok()?;
    if !output.status.success() || output.stdout.len() > 64 * 1024 {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

async fn available_ram() -> Option<u64> {
    #[cfg(target_os = "linux")]
    let value = {
        let info = tokio::fs::read_to_string("/proc/meminfo").await.ok()?;
        let membership = tokio::fs::read_to_string("/proc/self/cgroup").await.ok()?;
        limit_to_cgroup(
            linux_ram(&info)?,
            &membership,
            std::path::Path::new("/sys/fs/cgroup"),
        )
        .await
    };
    #[cfg(target_os = "macos")]
    let value = mac_ram(&command("/usr/bin/vm_stat", &[]).await?);
    #[cfg(windows)]
    let value = {
        let mut status = MemoryStatusEx {
            length: u32::try_from(std::mem::size_of::<MemoryStatusEx>()).ok()?,
            ..MemoryStatusEx::default()
        };
        // SAFETY: status matches MEMORYSTATUSEX, has the required length and is
        // exclusively writable for the entire synchronous Kernel32 call.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let success = unsafe { GlobalMemoryStatusEx(&mut status) };
        std::num::NonZeroI32::new(success).map(|_| bytes_to_mib(status.available_physical))
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    let value = None;
    value
}

// The Win32 ABI uses two DWORD fields followed by seven DWORDLONG fields.
#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct MemoryStatusEx {
    length: u32,
    memory_load: u32,
    total_physical: u64,
    available_physical: u64,
    total_page_file: u64,
    available_page_file: u64,
    total_virtual: u64,
    available_virtual: u64,
    available_extended_virtual: u64,
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GlobalMemoryStatusEx(status: *mut MemoryStatusEx) -> i32;
}

#[cfg(any(target_os = "macos", target_os = "linux", windows, test))]
fn bytes_to_mib(bytes: u64) -> u64 {
    bytes / 1_048_576
}

#[cfg(any(target_os = "linux", test))]
fn kib_to_mib(text: &str) -> Option<u64> {
    Some(text.trim().parse::<u64>().ok()? / 1024)
}

#[cfg(any(target_os = "linux", test))]
fn linux_ram(text: &str) -> Option<u64> {
    let mut fields = text
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))?
        .split_whitespace();
    let mib = kib_to_mib(fields.next()?)?;
    (fields.next()? == "kB" && fields.next().is_none()).then_some(mib)
}

// A parent cgroup can cap an otherwise unbounded container. Count all charges
// conservatively, including cache, and never report more than host availability.
#[cfg(target_os = "linux")]
async fn limit_to_cgroup(mut free: u64, membership: &str, root: &std::path::Path) -> Option<u64> {
    use std::path::{Component, Path};
    let Some(relative) = membership.lines().find_map(|s| s.strip_prefix("0::/")) else {
        return Some(free);
    };
    let relative = Path::new(relative);
    if relative
        .components()
        .any(|part| !matches!(part, Component::Normal(_)))
    {
        return None;
    }
    for ancestor in relative.ancestors() {
        let dir = root.join(ancestor);
        let limit = match tokio::fs::read_to_string(dir.join("memory.max")).await {
            Ok(value) => value,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        if limit.trim() == "max" {
            continue;
        }
        let max = limit.trim().parse::<u64>().ok()?;
        let usage = tokio::fs::read_to_string(dir.join("memory.current"))
            .await
            .ok()?;
        let used = usage.trim().parse::<u64>().ok()?;
        free = free.min(bytes_to_mib(max.saturating_sub(used)));
    }
    Some(free)
}

#[cfg(any(target_os = "macos", test))]
fn mac_ram(text: &str) -> Option<u64> {
    let size = text
        .lines()
        .next()?
        .split_once("page size of ")?
        .1
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?;
    let pages = |key| -> Option<u64> {
        text.lines()
            .find_map(|line| line.strip_prefix(key))?
            .trim()
            .trim_end_matches('.')
            .parse()
            .ok()
    };
    let count = pages("Pages free:")?.checked_add(pages("Pages inactive:")?)?;
    Some(bytes_to_mib(count.checked_mul(size)?))
}

async fn available_gpus(cards: usize, path: Option<&str>, args: &[&str]) -> Vec<u64> {
    let Some(executable) = path.filter(|_| cards != 0) else {
        return Vec::new();
    };
    command(executable, args)
        .await
        .and_then(|text| parse_gpus(&text, cards))
        .unwrap_or_default()
}

fn parse_gpus(text: &str, cards: usize) -> Option<Vec<u64>> {
    let mut slots = vec![None; cards];
    for line in text.lines() {
        let (index, free) = line.split_once(',')?;
        let index = index.trim().parse::<usize>().ok()?;
        if let Some(slot) = slots.get_mut(index) {
            if slot.replace(free.trim().parse::<u64>().ok()?).is_some() {
                return None;
            }
        }
    }
    Some(slots.into_iter().map(Option::unwrap_or_default).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn available_memory_uses_the_reported_units_and_page_size() {
        assert_eq!(kib_to_mib("  4095\r\n"), Some(3));
        assert_eq!(kib_to_mib("unknown"), None);
        assert_eq!(
            linux_ram("MemFree: 99999 kB\nMemAvailable:  3073 kB\n"),
            Some(3)
        );
        assert_eq!(linux_ram("MemAvailable: 4096 MB"), None);
        assert_eq!(linux_ram("MemAvailable: 4096 kB extra"), None);
        assert_eq!(linux_ram("MemFree: 10 kB"), None);
        let mac = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\nPages free: 64.\nPages inactive: 128.";
        assert_eq!(mac_ram(mac), Some(3));
        assert_eq!(mac_ram(&mac.replace("128.", "18446744073709551615.")), None);
        assert_eq!(mac_ram("Pages free: 10"), None);
    }

    #[test]
    fn card_numbers_survive_missing_or_reordered_rows() {
        assert_eq!(
            parse_gpus("2, 50\n0, 70\n7, 9999", 3),
            Some(vec![70, 0, 50])
        );
        assert_eq!(parse_gpus("0, 90\n0, 900", 1), None);
        assert_eq!(parse_gpus("0, N/A", 1), None);
        assert_eq!(parse_gpus("12", 1), None);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn honours_outer_and_inner_cgroup_limits_without_wrapping() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let group = root.join("batch");
        let child = group.join("worker");
        std::fs::create_dir_all(&child).unwrap();
        let member = "3:cpu:/misc\n0::/batch/worker\n";
        assert_eq!(limit_to_cgroup(42, "3:cpu:/misc", root).await, Some(42));
        assert_eq!(limit_to_cgroup(42, "0::/../other", root).await, None);
        assert_eq!(limit_to_cgroup(42, member, root).await, Some(42));
        std::fs::write(child.join("memory.max"), "max\n").unwrap();
        std::fs::write(group.join("memory.max"), "10485760\n").unwrap();
        assert_eq!(limit_to_cgroup(42, member, root).await, None);
        std::fs::write(group.join("memory.current"), "2097153").unwrap();
        assert_eq!(limit_to_cgroup(42, member, root).await, Some(7));
        assert_eq!(limit_to_cgroup(3, member, root).await, Some(3));
        std::fs::write(child.join("memory.max"), "4194304").unwrap();
        std::fs::write(child.join("memory.current"), "1048576").unwrap();
        assert_eq!(limit_to_cgroup(42, member, root).await, Some(3));
        std::fs::write(child.join("memory.current"), "5292880").unwrap();
        assert_eq!(limit_to_cgroup(42, member, root).await, Some(0));
        std::fs::create_dir(root.join("memory.max")).unwrap();
        assert_eq!(limit_to_cgroup(42, member, root).await, None);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn process_probe_fails_closed_on_invalid_or_excessive_output() {
        // Some printf implementations reject field widths above 65535.
        let head = "/usr/bin/head";
        assert_eq!(
            command(head, &["-c", "65536", "/dev/zero"])
                .await
                .map(|s| s.len()),
            Some(65536)
        );
        assert_eq!(command(head, &["-c", "65537", "/dev/zero"]).await, None);
        assert_eq!(command("/usr/bin/false", &[]).await, None);
        assert_eq!(command("/no-such-probe", &[]).await, None);
        let printf = "/usr/bin/printf";
        assert_eq!(command(printf, &[r"\377"]).await, None);
        let args = ["0,123\n1,456\n"];
        assert_eq!(available_gpus(2, Some(printf), &args).await, [123, 456]);
        assert!(available_gpus(0, Some(printf), &args).await.is_empty());
        assert!(available_gpus(1, None, &args).await.is_empty());
        assert!(available_gpus(1, Some(printf), &["0,unknown"])
            .await
            .is_empty());
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[tokio::test]
    async fn cpu_profile_reads_only_host_memory() {
        #[cfg(windows)]
        {
            assert_eq!(std::mem::size_of::<MemoryStatusEx>(), 64);
            assert_eq!(std::mem::offset_of!(MemoryStatusEx, available_physical), 16);
        }
        let sample = System { cards: 0 }.sample().await.unwrap();
        assert!(sample.vram_mib.is_empty());
        assert!(sample.ram_mib > 1);
    }
}
