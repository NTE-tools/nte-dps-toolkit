//! Identifies fixed shared-component roles for non-destructive legacy preflight.
use std::{fs, io, path::Path};

pub(super) const TOOLKIT_SWITCH_INTENT: &str = ".nte-shared-switch";
const CALC_BACKUP_PREFIX: &str = ".nte-deploy-backup-";
const CALC_INTENT: &str = "cold-update.json";

pub(super) fn pending_component_switch(
    directory: &Path,
    include_toolkit: bool,
) -> io::Result<bool> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if include_toolkit && name.eq_ignore_ascii_case(TOOLKIT_SWITCH_INTENT) {
            return Ok(true);
        }
        if !name
            .get(..CALC_BACKUP_PREFIX.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(CALC_BACKUP_PREFIX))
        {
            continue;
        }
        let path = entry.path();
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
            Err(error) => return Err(error),
        };
        if !metadata.is_dir() || reparse_point(&metadata) {
            return Ok(true);
        }
        for child in fs::read_dir(path)? {
            if child?
                .file_name()
                .to_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(CALC_INTENT))
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(super) fn reparse_point(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes()
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}
pub(super) const SHARED_PLUGIN_NAMES: [&str; 5] = [
    "NTE_PluginUser",
    "NTE_PluginCombat",
    "NTE_PluginHUD",
    "NTE_PluginPerformance",
    "NTE_PluginTraining",
];

pub(super) fn is_shared_plugin(id: &str) -> bool {
    SHARED_PLUGIN_NAMES
        .iter()
        .any(|name| name.eq_ignore_ascii_case(id))
}

/// A sidecar at a known name (including case variants) blocks legacy changes.
/// Only the shared verifier can accept the exact spelling, signature and bytes.
pub(super) fn has_shared_sidecar(runtime: &Path) -> io::Result<bool> {
    let entries = match fs::read_dir(runtime) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        if !entry.file_name().eq_ignore_ascii_case("plugins") {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if !meta.is_dir() || reparse_point(&meta) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        for sidecar in fs::read_dir(path)? {
            let name = sidecar?.file_name();
            let Some((dll, signature_ext)) = name.to_str().and_then(|s| s.rsplit_once('.')) else {
                continue;
            };
            if signature_ext.eq_ignore_ascii_case("sig")
                && dll.rsplit_once('.').is_some_and(|(id, ext)| {
                    ext.eq_ignore_ascii_case("dll") && is_shared_plugin(id)
                })
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preflight_recognizes_fixed_roles_and_preserves_even_an_invalid_sidecar() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("nte-shared-{}-{stamp}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let plugins = root.join("plugins");
        assert!(!has_shared_sidecar(&root).unwrap());
        fs::create_dir(&plugins).unwrap();
        fs::write(plugins.join("NotShared.dll.sig"), b"unrelated").unwrap();
        assert!(!has_shared_sidecar(&root).unwrap());
        assert!(!is_shared_plugin("NotShared"));
        for name in SHARED_PLUGIN_NAMES {
            assert!(is_shared_plugin(&name.to_ascii_lowercase()));
            let path = plugins.join(format!("{name}.dll.sig"));
            fs::write(&path, b"malformed").unwrap();
            assert!(has_shared_sidecar(&root).unwrap());
            assert_eq!(fs::read(&path).unwrap(), b"malformed");
            fs::remove_file(path).unwrap();
        }
        let interim = root.join("plugins-rename");
        let alias = root.join("Plugins");
        fs::rename(plugins, &interim).unwrap();
        fs::rename(interim, &alias).unwrap();
        assert!(!has_shared_sidecar(&root).unwrap());
        fs::write(alias.join("nte_plugincombat.DLL.SIG"), b"malformed").unwrap();
        assert!(has_shared_sidecar(&root).unwrap());
        fs::remove_dir_all(root).unwrap();
    }
}
