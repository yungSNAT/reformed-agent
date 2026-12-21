//! Bounded, no-follow loader helpers for WhatsApp LID mapping files.

use std::io::Read;
use std::path::Path;

pub(super) const MAX_WHATSAPP_LID_FILES: usize = 4_096;
pub(super) const MAX_WHATSAPP_LID_FILE_BYTES: u64 = 4 * 1024;

pub(super) fn lid_mapping_key(path: &Path) -> Option<String> {
    if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
        return None;
    }
    let raw_key = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("lid-mapping-"))
        .and_then(|s| s.strip_suffix(".json"))?;
    Some(
        raw_key
            .strip_suffix("_reverse")
            .unwrap_or(raw_key)
            .to_string(),
    )
}

pub(super) fn read_lid_mapping_file_bounded(path: &Path, max_bytes: u64) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    file.metadata().ok().filter(|m| m.file_type().is_file())?;
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() as u64 > max_bytes {
        return None;
    }
    String::from_utf8(buf).ok()
}

#[cfg(test)]
mod tests {
    use super::super::DmManager;

    #[test]
    fn lid_loader_skips_oversized_and_symlink_files() {
        let mut dm = DmManager::with_ignore_behavior();
        let tmp = tempfile::tempdir().expect("tempdir");
        let session_dir = tmp.path().join("whatsapp").join("session");
        std::fs::create_dir_all(&session_dir).expect("mkdir");
        let valid = session_dir.join("lid-mapping-1001.json");
        std::fs::write(&valid, "\"15550001001\"").expect("write valid");
        let padded = format!("\"15550004004\"{}", " ".repeat(2 * 1024));
        std::fs::write(session_dir.join("lid-mapping-4004.json"), padded).expect("write padded");
        let oversized = format!("\"{}\"", "9".repeat(5 * 1024));
        std::fs::write(session_dir.join("lid-mapping-2002.json"), oversized)
            .expect("write oversized");
        #[cfg(unix)]
        {
            let target = tmp.path().join("secret.json");
            std::fs::write(&target, "\"15550003003\"").expect("write target");
            std::os::unix::fs::symlink(&target, session_dir.join("lid-mapping-3003.json"))
                .expect("symlink");
        }
        assert_eq!(dm.load_whatsapp_lid_mappings_from_home(tmp.path()), 2);
        assert!(super::read_lid_mapping_file_bounded(&session_dir, 4096).is_none());
    }

    #[test]
    fn lid_loader_caps_mapping_files_not_other_session_files() {
        let mut dm = DmManager::with_ignore_behavior();
        let tmp = tempfile::tempdir().expect("tempdir");
        for idx in 0..32 {
            std::fs::write(tmp.path().join(format!("pre-key-{idx}.json")), "{}")
                .expect("write session file");
        }
        std::fs::write(tmp.path().join("lid-mapping-1001.json"), "\"15550001001\"")
            .expect("write first mapping");
        assert_eq!(dm.load_whatsapp_lid_mappings(tmp.path(), 1), 1);
        std::fs::write(tmp.path().join("lid-mapping-2002.json"), "\"15550002002\"")
            .expect("write second mapping");
        assert_eq!(dm.load_whatsapp_lid_mappings(tmp.path(), 1), 1);
        assert_eq!(dm.load_whatsapp_lid_mappings(tmp.path(), 2), 2);
    }

    #[test]
    fn lid_loader_reads_a_file_of_exactly_the_byte_limit() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("lid-mapping-1001.json");
        std::fs::write(&path, format!("\"{}\"", "9".repeat(4094))).expect("write");
        assert!(super::read_lid_mapping_file_bounded(&path, 4096).is_some());
        assert!(super::read_lid_mapping_file_bounded(&path, 4095).is_none());
    }
}
