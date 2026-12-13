//! Market offers and local manifests use separate trust checks.
use super::shared_layout::{
    has_shared_sidecar, pending_component_switch, reparse_point as is_reparse_point,
};
use super::{
    ComponentKind, MAX_MOD_MARKET_CATALOG_BYTES, MAX_MOD_MARKET_VERSION_BYTES,
    MAX_PROXY_DEPLOYMENT_BYTES, MOD_MARKET_SCHEMA_VERSION, ModMarketError, ModMarketErrorCode,
    ModMarketItem, ProxyDeploymentFile, lock_proxy_directory, parse_mod_market_catalog,
    publish_proxy_files,
};
use crate::core::toolkit::NATIVE_PUSH_REQUIRED_CAPABILITIES;
use serde::{Deserialize, de::IgnoredAny};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::Path;

mod individual;
use individual::{LocalSet, Minimums};
pub use individual::{install_market_component, needs_shared_catalog_refresh};
pub(super) const MANIFEST: &str = ".nte-shared-market.json";
const CATALOG_DLL_PATHS: [&str; 4] = [
    "d3d12.dll",
    "plugins/NTE_PluginCombat.dll",
    "plugins/NTE_PluginUser.dll",
    "plugins/NTE_PluginTraining.dll",
];

#[derive(Clone, Debug, PartialEq, Eq)]
struct SharedRelease {
    members: BTreeMap<String, SharedMember>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SharedMember {
    size: u64,
    sha256: [u8; 32],
}

impl SharedRelease {
    fn observe_installed(
        &self,
        directory: &Path,
    ) -> Result<Option<BTreeMap<&'static str, SharedMember>>, ModMarketError> {
        observe_shared_proxy_files(directory, |name, size| {
            self.members
                .get(name)
                .is_some_and(|member| member.size == size)
        })
    }

    fn matches_installed(&self, directory: &Path) -> Result<bool, ModMarketError> {
        let observed = self.observe_installed(directory)?;
        Ok(observed.is_some_and(|files| {
            files.len() == CATALOG_DLL_PATHS.len()
                && files
                    .iter()
                    .all(|(path, actual)| self.members.get(*path) == Some(actual))
        }))
    }
}

pub(super) fn manifest_present(directory: &Path) -> Result<bool, ModMarketError> {
    match fs::symlink_metadata(directory.join(MANIFEST)) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(staging_io()),
    }
}

fn check_switch(directory: &Path) -> Result<(), ModMarketError> {
    if pending_component_switch(directory, true).map_err(|_| staging_io())?
        || has_shared_sidecar(directory).map_err(|_| staging_io())?
        || [
            ".nte-calc-plugins.json",
            "plugins/NTE_PluginHUD.dll",
            "plugins/NTE_PluginPerformance.dll",
        ]
        .iter()
        .any(|path| {
            !fs::symlink_metadata(directory.join(path))
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        })
    {
        return Err(staging_conflict());
    }
    Ok(())
}

/// A cheap hint for the existing host action, not evidence of a verified set.
pub fn shared_proxy_evidence_available(directory: &Path) -> bool {
    let path = directory.join(MANIFEST);
    fs::symlink_metadata(path).is_ok_and(|info| {
        info.is_file()
            && !is_reparse_point(&info)
            && (1..=MAX_MOD_MARKET_CATALOG_BYTES as u64).contains(&info.len())
    })
}

/// Reuse the four DLLs when their individual records match the bytes and client requirements.
/// This path never caches, installs, starts or repairs anything.
pub fn verify_existing_shared_proxy(
    directory: &Path,
    runtime: &Path,
) -> Result<bool, ModMarketError> {
    plain_directory(directory)?;
    check_switch(directory)?;
    if !manifest_present(directory)? {
        return Ok(false);
    }

    let current = read_local_proxy_manifest(directory)?;
    let minimums = Minimums::for_runtime(runtime)?;
    if !current.ready(&minimums)
        || !current.release.matches_installed(directory)?
        || pending_component_switch(directory, true).map_err(|_| staging_io())?
        || read_proxy_catalog_bytes(directory)? != current.raw
    {
        return Err(staging_conflict());
    }
    Ok(true)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ComponentRecordWire {
    payload: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalProof {
    components: [ComponentRecordWire; 4],
}

fn local_component_proof(raw: &[u8]) -> Option<LocalProof> {
    #[derive(Deserialize)]
    struct Envelope {
        payload: String,
    }

    #[derive(Deserialize)]
    struct Payload {
        schema: u32,
        shared_components: LocalProof,
        #[serde(default, deserialize_with = "field_present")]
        shared_bundle: bool,
        #[serde(default, deserialize_with = "field_present")]
        shared_compatibility_approval: bool,
    }

    fn field_present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
        IgnoredAny::deserialize(d).map(|_| true)
    }

    // 外层仅承载本地组件记录；市场下载仍走 parse_mod_market_catalog。
    let envelope: Envelope = serde_json::from_slice(raw).ok()?;
    let payload: Payload = serde_json::from_str(&envelope.payload).ok()?;
    if payload.schema != MOD_MARKET_SCHEMA_VERSION
        || payload.shared_bundle
        || payload.shared_compatibility_approval
    {
        return None;
    }
    Some(payload.shared_components)
}

fn read_local_proxy_manifest(directory: &Path) -> Result<LocalSet, ModMarketError> {
    LocalSet::decode(read_proxy_catalog_bytes(directory)?)
}

fn supports_local_toolkit(capabilities: &BTreeSet<String>) -> bool {
    NATIVE_PUSH_REQUIRED_CAPABILITIES
        .iter()
        .all(|needed| capabilities.contains(*needed))
}

fn read_proxy_catalog_bytes(directory: &Path) -> Result<Vec<u8>, ModMarketError> {
    let max = MAX_MOD_MARKET_CATALOG_BYTES as u64;
    let mut raw = Vec::new();
    open_plain_file(&directory.join(MANIFEST), |size| (1..=max).contains(&size))?
        .take(max + 1)
        .read_to_end(&mut raw)
        .map_err(|_| staging_io())?;
    if raw.len() as u64 > max {
        return Err(staging_conflict());
    }
    Ok(raw)
}

/// Existing proxy action only. Reuse, install into empty destinations or
/// replace only a verified predecessor below its required version.
pub fn deploy_signed_shared_proxy(
    runtime: &Path,
    destination: &Path,
    game_is_still_closed: impl FnOnce() -> bool,
) -> Result<bool, ModMarketError> {
    plain_directory(runtime)?;
    plain_directory(destination)?;
    if !destination.join("HTGame.exe").is_file() {
        return Err(staging_conflict());
    }
    let _lease = lock_proxy_directory(destination)?;
    check_switch(destination)?;
    check_switch(runtime)?;
    let source = read_proxy_catalog_bytes(runtime)?;
    let minimums = Minimums::from_market(&source)?;
    let candidate = LocalSet::decode(source)?;
    deploy_candidate(
        runtime,
        destination,
        game_is_still_closed,
        candidate,
        &minimums,
    )
}

fn deploy_candidate(
    runtime: &Path,
    destination: &Path,
    game_is_still_closed: impl FnOnce() -> bool,
    candidate: LocalSet,
    minimums: &Minimums,
) -> Result<bool, ModMarketError> {
    let receipt = super::read_proxy_receipt(destination)?;
    let (old_catalog, original_files, selected) =
        match fs::symlink_metadata(destination.join(MANIFEST)) {
            Ok(_) => {
                let previous = read_local_proxy_manifest(destination)?;
                let files = previous.verified_files(destination)?;
                if files.len() == CATALOG_DLL_PATHS.len() && previous.ready(minimums) {
                    return Ok(false);
                }
                let selected = candidate.select(&previous, &files, minimums)?;
                (Some(previous.raw), files, selected)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let files =
                    first_shared_projection(destination, &candidate.release, receipt.as_ref())?;
                (None, files, candidate)
            }
            Err(_) => return Err(staging_io()),
        };
    if !selected.ready(minimums) {
        return Err(staging_conflict());
    }
    let new_catalog = selected.game_manifest()?;
    let next = selected.release;
    let pending = stage_shared_proxy_files(
        runtime,
        destination,
        &next,
        &original_files,
        new_catalog,
        old_catalog.as_deref(),
    )?;
    if pending.is_empty() {
        return Ok(false);
    }
    // Reuse the proxy deployer's existing rollback. Publish the local component manifest last.
    let unchanged = observe_shared_proxy_files(destination, |path, size| {
        original_files
            .get(path)
            .is_some_and(|member| member.size == size)
    })?;
    let catalog_unchanged = match old_catalog {
        Some(old) => read_proxy_catalog_bytes(destination).is_ok_and(|raw| raw == old),
        None => fs::symlink_metadata(destination.join(MANIFEST))
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
    };
    if !catalog_unchanged || unchanged.as_ref() != Some(&original_files) {
        return Err(staging_conflict());
    }
    let receipt = shared_receipt(receipt, &original_files, &next)?;
    if !game_is_still_closed() {
        return Err(staging_conflict());
    }
    publish_proxy_files(destination, &pending, receipt)?;
    Ok(true)
}

// Schema 1 requires an owned host. A repair to someone else's installation
// never acquires ownership of the host, even when the bytes are identical.
fn shared_receipt(
    receipt: Option<super::ProxyReceipt>,
    original: &BTreeMap<&str, SharedMember>,
    next: &SharedRelease,
) -> Result<Option<Vec<u8>>, ModMarketError> {
    let mut receipt = receipt.unwrap_or(super::ProxyReceipt {
        schema: 1,
        files: Vec::new(),
    });
    let mut changed = false;
    for path in CATALOG_DLL_PATHS {
        let member = &next.members[path];
        if original.get(path) == Some(member) {
            continue;
        }
        match receipt
            .files
            .iter_mut()
            .find(|f| f.path.eq_ignore_ascii_case(path))
        {
            Some(file) => file.sha256 = member.sha256,
            None => receipt.files.push(super::ProxyFile {
                path: path.into(),
                sha256: member.sha256,
            }),
        }
        changed = true;
    }
    if !changed
        || !receipt
            .files
            .iter()
            .any(|f| f.path.eq_ignore_ascii_case(CATALOG_DLL_PATHS[0]))
    {
        return Ok(None);
    }
    super::encode_receipt(&receipt).map(Some)
}

// Never split a shared installation on removal. Finish all checks before
// letting the original receipt-based uninstaller touch even the first file.
pub(super) fn check_removal(
    destination: &Path,
    receipt: &super::ProxyReceipt,
) -> Result<(), ModMarketError> {
    check_switch(destination)?;
    let current = read_local_proxy_manifest(destination)?;
    let installed = current.verified_files(destination)?;
    for (path, member) in installed {
        if !receipt
            .files
            .iter()
            .any(|f| f.path.eq_ignore_ascii_case(path) && f.sha256 == member.sha256)
        {
            return Err(staging_conflict());
        }
    }
    if read_proxy_catalog_bytes(destination)? != current.raw {
        return Err(staging_conflict());
    }
    Ok(())
}

fn first_shared_projection(
    directory: &Path,
    selected: &SharedRelease,
    receipt: Option<&super::ProxyReceipt>,
) -> Result<BTreeMap<&'static str, SharedMember>, ModMarketError> {
    // A legacy receipt can authorize replacement of its own unchanged bytes,
    // but not adoption of an unknown file with a matching name.
    let files =
        observe_shared_proxy_files(directory, |_, size| size <= super::MAX_PLUGIN_BYTES as u64)?
            .ok_or_else(staging_conflict)?;
    if files.iter().all(|(path, value)| {
        selected.members.get(*path) == Some(value)
            || receipt.is_some_and(|r| {
                r.files
                    .iter()
                    .any(|f| f.path.eq_ignore_ascii_case(path) && f.sha256 == value.sha256)
            })
    }) {
        Ok(files)
    } else {
        Err(staging_conflict())
    }
}

fn stage_shared_proxy_files(
    runtime: &Path,
    destination: &Path,
    next: &SharedRelease,
    original_files: &BTreeMap<&'static str, SharedMember>,
    new_catalog: Vec<u8>,
    old_catalog: Option<&[u8]>,
) -> Result<Vec<ProxyDeploymentFile>, ModMarketError> {
    let mut pending = Vec::new();
    for relative in CATALOG_DLL_PATHS[1..].iter().copied().chain(["d3d12.dll"]) {
        let Some(member) = next.members.get(relative) else {
            continue;
        };
        if original_files.get(relative) == Some(member) {
            continue;
        }
        if relative.starts_with("plugins/") {
            plain_directory(&runtime.join("plugins"))?;
        }
        let mut bytes = Vec::new();
        plain_file(&runtime.join(relative), member.size)?
            .take(member.size + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| staging_io())?;
        if bytes.len() as u64 != member.size
            || <[u8; 32]>::from(Sha256::digest(&bytes)) != member.sha256
        {
            return Err(staging_conflict());
        }
        pending.push(ProxyDeploymentFile {
            target: destination.join(relative),
            bytes,
            replace: original_files.contains_key(relative),
        });
    }
    if old_catalog != Some(new_catalog.as_slice()) {
        pending.push(ProxyDeploymentFile {
            target: destination.join(MANIFEST),
            bytes: new_catalog,
            replace: old_catalog.is_some(),
        });
    }
    Ok(pending)
}

fn plain_directory(path: &Path) -> Result<(), ModMarketError> {
    let info = fs::symlink_metadata(path).map_err(|_| staging_conflict())?;
    if !info.is_dir() || is_reparse_point(&info) {
        return Err(staging_conflict());
    }
    Ok(())
}

fn plain_file(path: &Path, bytes: u64) -> Result<File, ModMarketError> {
    open_plain_file(path, |size| size == bytes)
}

fn open_plain_file(
    path: &Path,
    accepts_size: impl Fn(u64) -> bool,
) -> Result<File, ModMarketError> {
    let info = fs::symlink_metadata(path).map_err(|_| staging_conflict())?;
    if !info.is_file() || is_reparse_point(&info) || !accepts_size(info.len()) {
        return Err(staging_conflict());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path).map_err(|_| staging_io())?;
    let info = file.metadata().map_err(|_| staging_io())?;
    if !info.is_file() || is_reparse_point(&info) || !accepts_size(info.len()) {
        return Err(staging_conflict());
    }
    Ok(file)
}

fn staging_conflict() -> ModMarketError {
    ModMarketError::new(
        ModMarketErrorCode::DeploymentConflict,
        "shared components could not be verified",
    )
}

fn staging_io() -> ModMarketError {
    ModMarketError::new(
        ModMarketErrorCode::ProxyIo,
        "shared components could not be read",
    )
}

fn observe_shared_proxy_files(
    directory: &Path,
    accepts_size: impl Fn(&str, u64) -> bool,
) -> Result<Option<BTreeMap<&'static str, SharedMember>>, ModMarketError> {
    plain_directory(directory)?;
    let plugins = directory.join("plugins");
    let mut members = BTreeMap::new();
    let mut buffer = [0; 64 * 1024];
    let mut total = 0;
    for (root, prefix) in [(directory, ""), (plugins.as_path(), "plugins/")] {
        if !prefix.is_empty() {
            match fs::symlink_metadata(root) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Ok(meta) if meta.is_dir() && !is_reparse_point(&meta) => {}
                _ => return Err(staging_conflict()),
            }
        }
        for entry in fs::read_dir(root).map_err(|_| staging_io())? {
            let entry = entry.map_err(|_| staging_io())?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if prefix.is_empty()
                && ["plugins", MANIFEST]
                    .into_iter()
                    .any(|known| known.eq_ignore_ascii_case(name) && known != name)
            {
                return Ok(None);
            }
            let Some(relative) = CATALOG_DLL_PATHS.into_iter().find(|key| {
                key.strip_prefix(prefix)
                    .is_some_and(|expected| expected.eq_ignore_ascii_case(name))
            }) else {
                continue;
            };
            if relative.strip_prefix(prefix) != Some(name) {
                return Ok(None);
            }
            let path = entry.path();
            let info = fs::symlink_metadata(&path).map_err(|_| staging_io())?;
            if !info.is_file() || is_reparse_point(&info) {
                return Ok(None);
            }
            let size = info.len();
            if !accepts_size(relative, size) || size > MAX_PROXY_DEPLOYMENT_BYTES as u64 - total {
                return Ok(None);
            }
            total += size;
            let mut file = plain_file(&path, size)?.take(size + 1);
            let mut digest = Sha256::new();
            let mut remaining = size;
            loop {
                let read = file.read(&mut buffer).map_err(|_| staging_io())?;
                if read == 0 {
                    break;
                }
                if read as u64 > remaining {
                    return Ok(None);
                }
                remaining -= read as u64;
                digest.update(&buffer[..read]);
            }
            if remaining != 0 {
                return Ok(None);
            }
            let sha256 = <[u8; 32]>::from(digest.finalize());
            members.insert(relative, SharedMember { size, sha256 });
        }
    }
    Ok(Some(members))
}

fn is_lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn digest(value: &str) -> Option<[u8; 32]> {
    if !is_lower_hex(value, 64) {
        return None;
    }
    let mut output = [0; 32];
    hex::decode_to_slice(value, &mut output).ok()?;
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_only_stage_uses_unchanged_game_files_without_redownloading_them() {
        let base = std::env::temp_dir().join(format!("nte-manifest-change-{}", std::process::id()));
        let runtime = base.join("runtime");
        let destination = base.join("destination");
        fs::create_dir_all(runtime.join("plugins")).unwrap();
        fs::create_dir_all(destination.join("plugins")).unwrap();
        let changed = CATALOG_DLL_PATHS[1];
        let new = b"new inert Combat";
        let old = b"old inert DLL";
        let member = |bytes: &[u8]| SharedMember {
            size: bytes.len() as u64,
            sha256: Sha256::digest(bytes).into(),
        };
        let mut original = BTreeMap::new();
        let mut desired = BTreeMap::new();
        for path in CATALOG_DLL_PATHS {
            fs::write(destination.join(path), old).unwrap();
            original.insert(path, member(old));
            desired.insert(
                path.to_owned(),
                member(if path == changed { new } else { old }),
            );
        }
        fs::write(runtime.join(changed), new).unwrap();
        let release = SharedRelease { members: desired };
        let pending = stage_shared_proxy_files(
            &runtime,
            &destination,
            &release,
            &original,
            vec![2],
            Some(&[1]),
        )
        .unwrap();
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].target, destination.join(changed));
        assert_eq!(pending[1].target, destination.join(MANIFEST));
        for path in CATALOG_DLL_PATHS {
            assert_eq!(fs::read(destination.join(path)).unwrap(), old);
        }
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn retired_signed_sets_are_not_runtime_manifests() {
        let signature = "A".repeat(512);
        let payload = serde_json::json!({
            "schema": MOD_MARKET_SCHEMA_VERSION,
            "shared_components": {"payload":"fixture", "signature":signature}
        });
        let envelope = |payload: &serde_json::Value| {
            serde_json::to_vec(&serde_json::json!({"payload":payload.to_string()})).unwrap()
        };
        let raw = envelope(&payload);
        assert!(local_component_proof(&raw).is_none());
        assert!(parse_mod_market_catalog(&raw).is_err());

        let root = super::super::tests::temporary_directory("unsigned-shared-manifest");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(MANIFEST), raw).unwrap();
        assert!(verify_existing_shared_proxy(&root, &root).is_err());
        fs::remove_dir_all(&root).unwrap();

        let mut mixed = payload;
        mixed["shared_bundle"] = serde_json::Value::Null;
        assert!(local_component_proof(&envelope(&mixed)).is_none());
    }

    #[test]
    fn shared_manifest_local_needs_each_runtime_capability() {
        let caps: BTreeSet<_> = NATIVE_PUSH_REQUIRED_CAPABILITIES
            .iter()
            .map(|capability| (*capability).to_owned())
            .collect();
        assert!(supports_local_toolkit(&caps));
        for missing in NATIVE_PUSH_REQUIRED_CAPABILITIES {
            let mut reduced = caps.clone();
            assert!(reduced.remove(*missing));
            assert!(!supports_local_toolkit(&reduced), "{missing}");
        }
    }

    #[test]
    fn first_shared_proxy_only_repairs_missing_or_matching_members() {
        let root = super::super::tests::temporary_directory("first-shared-proxy");
        let runtime = root.join("managed");
        let game = root.join("game");
        fs::create_dir_all(runtime.join("plugins")).unwrap();
        fs::create_dir(&game).unwrap();
        fs::write(game.join("preferences.ini"), b"untouched").unwrap();
        let mut members = BTreeMap::new();
        for relative in CATALOG_DLL_PATHS {
            let bytes = relative.as_bytes();
            fs::write(runtime.join(relative), bytes).unwrap();
            members.insert(
                relative.to_owned(),
                SharedMember {
                    size: bytes.len() as u64,
                    sha256: Sha256::digest(bytes).into(),
                },
            );
        }
        let candidate = SharedRelease { members };
        let observed = first_shared_projection(&game, &candidate, None).unwrap();
        assert!(observed.is_empty());
        let catalog = b"fixture: assumes the caller already authenticated this catalog";
        let plan = stage_shared_proxy_files(
            &runtime,
            &game,
            &candidate,
            &observed,
            catalog.to_vec(),
            None,
        )
        .unwrap();
        assert!(plan.iter().all(|file| !file.replace));
        assert_eq!(plan.len(), 5);
        assert_eq!(plan.last().unwrap().target, game.join(MANIFEST));
        publish_proxy_files(&game, &plan, None).unwrap();
        assert!(candidate.matches_installed(&game).unwrap());
        assert_eq!(
            fs::read(game.join("preferences.ini")).unwrap(),
            b"untouched"
        );
        assert_eq!(fs::read(game.join(MANIFEST)).unwrap(), catalog);
        let observed = candidate.observe_installed(&game).unwrap().unwrap();
        assert!(
            stage_shared_proxy_files(
                &runtime,
                &game,
                &candidate,
                &observed,
                catalog.to_vec(),
                Some(catalog),
            )
            .unwrap()
            .is_empty()
        );
        fs::remove_file(game.join(MANIFEST)).unwrap();

        fs::write(game.join("plugins/NTE_PluginCombat.dll.sig"), b"old").unwrap();
        let observed = first_shared_projection(&game, &candidate, None).unwrap();
        let plan = stage_shared_proxy_files(
            &runtime,
            &game,
            &candidate,
            &observed,
            catalog.to_vec(),
            None,
        )
        .unwrap();
        assert_eq!(plan.len(), 1);
        assert!(plan.iter().all(|file| !file.replace));
        fs::write(game.join("d3d12.dll"), b"other.dll").unwrap(); // same size, different content
        assert!(first_shared_projection(&game, &candidate, None).is_err());
        fs::write(game.join("d3d12.dll"), b"d3d12.dll").unwrap();
        fs::remove_file(game.join("plugins/NTE_PluginUser.dll")).unwrap();
        assert_eq!(
            first_shared_projection(&game, &candidate, None)
                .unwrap()
                .len(),
            3
        );
        assert_eq!(
            fs::read(game.join("plugins/NTE_PluginCombat.dll.sig")).unwrap(),
            b"old"
        );
        assert!(!game.join(MANIFEST).exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn shared_recognition_requires_four_dlls_not_sidecars_or_private_plugins() {
        let root = super::super::tests::temporary_directory("shared-complete");
        fs::create_dir(root.join("plugins")).unwrap();
        assert!(!verify_existing_shared_proxy(&root, &root).unwrap());
        let mut members = BTreeMap::new();
        for path in CATALOG_DLL_PATHS {
            let bytes = path.as_bytes();
            fs::write(root.join(path), bytes).unwrap();
            members.insert(
                path.to_owned(),
                SharedMember {
                    size: bytes.len() as u64,
                    sha256: Sha256::digest(bytes).into(),
                },
            );
        }
        let release = SharedRelease { members };
        assert!(release.matches_installed(&root).unwrap());
        for ignored in [
            "plugins/NTE_PluginHUD.dll",
            "plugins/NTE_PluginPerformance.dll",
            "plugins/NTE_PluginTraining.dll.sig",
        ] {
            fs::write(root.join(ignored), b"unrelated").unwrap();
        }
        assert!(release.matches_installed(&root).unwrap());
        let combat = root.join(CATALOG_DLL_PATHS[1]);
        fs::write(&combat, vec![0; CATALOG_DLL_PATHS[1].len()]).unwrap();
        assert!(!release.matches_installed(&root).unwrap());
        fs::remove_file(&combat).unwrap();
        assert!(!release.matches_installed(&root).unwrap());
        assert!(verify_existing_shared_proxy(&root, &root).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod lifecycle;
