//! Windows kernel handle-anchored (`NtCreateFile` + `GetFileInformationByHandleEx`)
//! skill bundle traversal with live entry budgets and reparse-point rejection.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::path::Path;

use super::{read_bounded, WalkBudget};
use crate::admission::AdmissionError;
use crate::guard::MAX_SKILL_FILE_COUNT;

const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;

const FILE_READ_DATA: u32 = 0x0000_0001;
const FILE_READ_ATTRIBUTES: u32 = 0x0000_0080;
const SYNCHRONIZE: u32 = 0x0010_0000;
const FILE_SHARE_ALL: u32 = 0x0000_0007;
const FILE_OPEN: u32 = 1;
const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;
const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0000_0020;
const FILE_OPEN_REPARSE_POINT_NT: u32 = 0x0020_0000;

const FILE_FULL_DIRECTORY_INFO: i32 = 14;
const FILE_FULL_DIRECTORY_RESTART_INFO: i32 = 15;
const ERROR_NO_MORE_FILES: i32 = 18;

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[repr(C)]
struct ObjectAttributes {
    length: u32,
    root_directory: *mut c_void,
    object_name: *const UnicodeString,
    attributes: u32,
    security_descriptor: *mut c_void,
    security_quality_of_service: *mut c_void,
}

#[repr(C)]
struct IoStatusBlock {
    status: i32,
    information: usize,
}

#[repr(C)]
struct FileFullDirInfo {
    next_entry_offset: u32,
    file_index: u32,
    creation_time: i64,
    last_access_time: i64,
    last_write_time: i64,
    change_time: i64,
    end_of_file: i64,
    allocation_size: i64,
    file_attributes: u32,
    file_name_length: u32,
    ea_size: u32,
    file_name: [u16; 1],
}

#[link(name = "ntdll")]
extern "system" {
    fn NtCreateFile(
        file_handle: *mut *mut c_void,
        desired_access: u32,
        object_attributes: *const ObjectAttributes,
        io_status_block: *mut IoStatusBlock,
        allocation_size: *const i64,
        file_attributes: u32,
        share_access: u32,
        create_disposition: u32,
        create_options: u32,
        ea_buffer: *mut c_void,
        ea_length: u32,
    ) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetFileInformationByHandleEx(
        file: *mut c_void,
        file_information_class: i32,
        file_information: *mut c_void,
        buffer_size: u32,
    ) -> i32;
}

fn open_root_dir_handle(path: &Path) -> Result<File, AdmissionError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let meta = file.metadata()?;
    if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || !meta.file_type().is_dir() {
        return Err(AdmissionError::UnsafeFile(
            "skill root is not a real directory".into(),
        ));
    }
    Ok(file)
}

fn open_relative_handle(parent: &File, name: &str, want_dir: bool) -> Result<File, AdmissionError> {
    let utf16: Vec<u16> = std::ffi::OsStr::new(name).encode_wide().collect();
    let byte_len = u16::try_from(utf16.len().saturating_mul(2))
        .map_err(|_| AdmissionError::UnsafeFile("entry name too long".into()))?;
    let ustr = UnicodeString {
        length: byte_len,
        maximum_length: byte_len,
        buffer: utf16.as_ptr(),
    };
    let oa = ObjectAttributes {
        length: std::mem::size_of::<ObjectAttributes>() as u32,
        root_directory: parent.as_raw_handle(),
        object_name: &ustr,
        attributes: 0,
        security_descriptor: std::ptr::null_mut(),
        security_quality_of_service: std::ptr::null_mut(),
    };
    let mut iosb = IoStatusBlock {
        status: 0,
        information: 0,
    };
    let mut handle: *mut c_void = std::ptr::null_mut();
    let kind_flag = if want_dir {
        FILE_DIRECTORY_FILE
    } else {
        FILE_NON_DIRECTORY_FILE
    };
    let options = FILE_OPEN_REPARSE_POINT_NT | FILE_SYNCHRONOUS_IO_NONALERT | kind_flag;
    // SAFETY: all pointers reference valid stack values for the duration of NtCreateFile.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            &oa,
            &mut iosb,
            std::ptr::null(),
            0,
            FILE_SHARE_ALL,
            FILE_OPEN,
            options,
            std::ptr::null_mut(),
            0,
        )
    };
    if status < 0 || handle.is_null() {
        return Err(AdmissionError::UnsafeFile(format!(
            "cannot open relative handle '{name}' (NTSTATUS 0x{:08x})",
            status as u32
        )));
    }
    // SAFETY: handle is a valid kernel handle newly opened by NtCreateFile.
    let file = unsafe { File::from_raw_handle(handle as RawHandle) };
    let meta = file.metadata()?;
    let is_reparse = (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
    let type_ok = if want_dir {
        meta.file_type().is_dir()
    } else {
        meta.file_type().is_file()
    };
    if is_reparse || !type_ok {
        return Err(AdmissionError::UnsafeFile(format!(
            "reparse point or unexpected type rejected: {name}"
        )));
    }
    Ok(file)
}

fn enumerate_handle_entries_bounded(
    dir: &File,
    budget: &mut WalkBudget,
) -> Result<Vec<(String, u32)>, AdmissionError> {
    let mut buf = vec![0u8; 16 * 1024];
    let mut out = Vec::new();
    let mut first = true;
    loop {
        let info_class = if first {
            first = false;
            FILE_FULL_DIRECTORY_RESTART_INFO
        } else {
            FILE_FULL_DIRECTORY_INFO
        };
        // SAFETY: dir is a valid open directory handle; buf is writable for buf.len() bytes.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                dir.as_raw_handle(),
                info_class,
                buf.as_mut_ptr().cast::<c_void>(),
                buf.len() as u32,
            )
        };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_NO_MORE_FILES) {
                break;
            }
            return Err(AdmissionError::Io(format!(
                "directory enumeration failed: {err}"
            )));
        }
        parse_dir_info_buffer(&buf, budget, &mut out)?;
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn parse_dir_info_buffer(
    buf: &[u8],
    budget: &mut WalkBudget,
    out: &mut Vec<(String, u32)>,
) -> Result<(), AdmissionError> {
    let mut offset = 0usize;
    loop {
        if offset + std::mem::size_of::<FileFullDirInfo>() > buf.len() {
            return Err(AdmissionError::Io("truncated directory info buffer".into()));
        }
        // SAFETY: offset is within bounds and FileFullDirInfo is returned aligned by Win32.
        let info = unsafe { &*(buf.as_ptr().add(offset).cast::<FileFullDirInfo>()) };
        let name_bytes = info.file_name_length as usize;
        let name_units = name_bytes / 2;
        let name_ptr = std::ptr::addr_of!(info.file_name).cast::<u16>();
        // SAFETY: Win32 guarantees file_name_length bytes lie inside the returned record.
        let slice = unsafe { std::slice::from_raw_parts(name_ptr, name_units) };
        let name = String::from_utf16(slice)
            .map_err(|_| AdmissionError::UnsafeFile("non-UTF-16 entry in skill dir".into()))?;
        if name != "." && name != ".." {
            if name.eq_ignore_ascii_case(".git") {
                return Err(AdmissionError::UnsafeFile(
                    "skill dir must not contain .git".into(),
                ));
            }
            budget.record_entry()?;
            out.push((name, info.file_attributes));
        }
        if info.next_entry_offset == 0 {
            break;
        }
        offset = offset.saturating_add(info.next_entry_offset as usize);
    }
    Ok(())
}

pub(super) fn walk_root_anchored(
    skills_root: &Path,
    rel_segments: &[&str],
    budget: &mut WalkBudget,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), AdmissionError> {
    let mut cur = open_root_dir_handle(skills_root)?;
    for seg in rel_segments {
        cur = open_relative_handle(&cur, seg, true)?;
    }
    walk_win_handle(&cur, "", 0, budget, out)
}

fn walk_win_handle(
    dir: &File,
    prefix: &str,
    depth: usize,
    budget: &mut WalkBudget,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), AdmissionError> {
    let entries = enumerate_handle_entries_bounded(dir, budget)?;
    for (name, attrs) in entries {
        if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(AdmissionError::UnsafeFile(format!(
                "reparse point rejected: {name}"
            )));
        }
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        if (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
            budget.record_dir(depth + 1)?;
            let child = open_relative_handle(dir, &name, true)?;
            walk_win_handle(&child, &rel, depth + 1, budget, out)?;
        } else {
            if out.len() >= MAX_SKILL_FILE_COUNT {
                return Err(AdmissionError::BudgetExceeded(
                    "too many files in skill dir".into(),
                ));
            }
            let file = open_relative_handle(dir, &name, false)?;
            out.insert(rel, read_bounded(file)?);
        }
    }
    Ok(())
}
