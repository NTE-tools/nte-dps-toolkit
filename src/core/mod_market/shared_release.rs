//! The optional shared offer is interpreted only inside a verified market payload.
use super::shared_layout::{
    SHARED_PLUGIN_NAMES, has_shared_sidecar, pending_component_switch,
    reparse_point as is_reparse_point,
};
use super::{
    ComponentKind, MAX_MOD_MARKET_CATALOG_BYTES, MAX_MOD_MARKET_VERSION_BYTES, MAX_PLUGIN_BYTES,
    MAX_PROXY_DEPLOYMENT_BYTES, MOD_MARKET_PACKAGE_URL_PREFIX, ModMarketError, ModMarketErrorCode,
    ModMarketItem, ProxyDeploymentFile, lock_proxy_directory, parse_mod_market_catalog,
    publish_proxy_files,
};
use semver::Version;
use serde::{Deserialize, de::IgnoredAny};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;

mod calc_approval;
use calc_approval::{CalcApproval, verify_bound_approval, verify_component_manifest};

const MANIFEST: &str = ".nte-shared-market.json";
const SHARED_PROXY_PATHS: [&str; 7] = [
    "d3d12.dll",
    "plugins/NTE_PluginCombat.dll",
    "plugins/NTE_PluginCombat.dll.sig",
    "plugins/NTE_PluginUser.dll",
    "plugins/NTE_PluginUser.dll.sig",
    "plugins/NTE_PluginTraining.dll",
    "plugins/NTE_PluginTraining.dll.sig",
];

const CATALOG_DLL_PATHS: [&str; 4] = [
    "d3d12.dll",
    "plugins/NTE_PluginCombat.dll",
    "plugins/NTE_PluginUser.dll",
    "plugins/NTE_PluginTraining.dll",
];

const SHARED_SCHEMA: u32 = 1;
const SIGNATURE_POLICY: &str = "calc-publisher-rsa3072-sha256-v1";
pub(super) const SIGNATURE_BYTES: u64 = 384;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SharedOffer {
    #[default]
    NotOffered,
    Rejected,
    Accepted(SharedRelease),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedRelease {
    version: Version,
    source_commit: String,
    archive_sha256: Option<[u8; 32]>,
    members: BTreeMap<String, SharedMember>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SharedMember {
    size: u64,
    sha256: [u8; 32],
}

impl SharedRelease {
    fn is_newer_than(&self, installed: &Self) -> bool {
        // 比较签名声明的 UETools 版本，构建元数据、哈希和打包时间都不表示新旧。
        self.version.cmp_precedence(&installed.version).is_gt()
    }

    pub(super) fn archive_id(&self) -> Option<String> {
        self.archive_sha256.map(hex::encode)
    }

    fn catalog_only(&self) -> bool {
        self.archive_sha256.is_none()
    }

    fn required_projection_size(&self) -> usize {
        if self.catalog_only() {
            CATALOG_DLL_PATHS.len()
        } else {
            SHARED_PROXY_PATHS.len()
        }
    }

    fn observe_installed(
        &self,
        directory: &Path,
    ) -> Result<Option<BTreeMap<&'static str, SharedMember>>, ModMarketError> {
        observe_shared_proxy_files(directory, self.catalog_only(), |name, size| {
            self.members
                .get(name)
                .is_some_and(|member| member.size == size)
        })
    }

    fn matches_installed(&self, directory: &Path) -> Result<bool, ModMarketError> {
        let observed = self.observe_installed(directory)?;
        Ok(observed.is_some_and(|files| {
            files.len() == self.required_projection_size()
                && files
                    .iter()
                    .all(|(path, actual)| self.members.get(*path) == Some(actual))
        }))
    }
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

/// Reuse the four overlapping DLLs and their existing signatures, verified against the original catalog.
/// This path never caches, installs, starts or repairs anything.
pub fn verify_existing_shared_proxy(directory: &Path) -> Result<bool, ModMarketError> {
    plain_directory(directory)?;
    if pending_component_switch(directory, true).map_err(|_| staging_io())? {
        return Err(staging_conflict());
    }

    let path = directory.join(MANIFEST);
    let has_proof = match fs::symlink_metadata(&path) {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => return Err(staging_io()),
    };
    if !has_proof {
        return if has_shared_sidecar(directory).map_err(|_| staging_io())? {
            Err(staging_conflict())
        } else {
            Ok(false)
        };
    }

    let (_, release, approval) = read_signed_proxy_catalog(directory)?;
    if !approval.covers_running_toolkit()
        || !release.matches_installed(directory)?
        || pending_component_switch(directory, true).map_err(|_| staging_io())?
    {
        return Err(staging_conflict());
    }
    Ok(true)
}

/// Called after verifying the installed set. Only a newer authenticated offer needs the write path.
pub fn signed_shared_proxy_input_differs(runtime: &Path, destination: &Path) -> bool {
    let Ok((_, input, _)) = read_signed_proxy_catalog(runtime) else {
        return false;
    };
    match read_signed_proxy_catalog(destination) {
        Ok((_, installed, _)) => input.is_newer_than(&installed),
        Err(_) => true, // Recheck under the existing deployment lock if the destination changed.
    }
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

fn read_signed_proxy_catalog(
    directory: &Path,
) -> Result<(Vec<u8>, SharedRelease, CalcApproval), ModMarketError> {
    let raw = read_proxy_catalog_bytes(directory)?;
    let catalog = parse_mod_market_catalog(&raw)?;
    if let Some(proof) = catalog.shared_components {
        let (release, approval) =
            verify_component_manifest(proof.payload.as_bytes(), &proof.signature)
                .ok_or_else(staging_conflict)?;
        return Ok((raw, release, approval));
    }
    let release = catalog
        .offered_shared_release()
        .ok_or_else(staging_conflict)?;
    let (payload, signature) = catalog
        .shared_approval_review_bytes()
        .ok_or_else(staging_conflict)?;
    let approval =
        verify_bound_approval(payload, signature, release).ok_or_else(staging_conflict)?;
    Ok((raw, release.clone(), approval))
}

/// Preserve the original signed market reply alongside its individually downloaded DLLs.
pub fn write_received_component_manifest(
    directory: &Path,
    raw: &[u8],
    item: &ModMarketItem,
) -> Result<(), ModMarketError> {
    let path = match (item.component, item.id.as_str()) {
        (ComponentKind::Host, "nte-host") => CATALOG_DLL_PATHS[0],
        (ComponentKind::Plugin, "nte_plugincombat") => CATALOG_DLL_PATHS[1],
        (ComponentKind::Plugin, "nte_pluginuser") => CATALOG_DLL_PATHS[2],
        (ComponentKind::Plugin, "nte_plugintraining") => CATALOG_DLL_PATHS[3],
        _ => return Ok(()),
    };
    let catalog = parse_mod_market_catalog(raw)?;
    let Some(proof) = catalog.shared_components else {
        return Ok(());
    };
    let Some((release, approval)) =
        verify_component_manifest(proof.payload.as_bytes(), &proof.signature)
    else {
        return Ok(()); // Optional proof does not invalidate an ordinary, independently verified market item.
    };
    if !approval.covers_running_toolkit()
        || !release.members.get(path).is_some_and(|member| {
            member.size == item.package_size && member.sha256 == item.package_sha256
        })
    {
        return Ok(());
    }
    let runtime = directory.join("game");
    plain_directory(&runtime)?;
    if let Ok((_, current, _)) = read_signed_proxy_catalog(&runtime) {
        if current.version.cmp_precedence(&release.version).is_ge() {
            return Ok(());
        }
    }
    crate::storage::io_util::atomic_write_file(&runtime.join(MANIFEST), |writer| {
        writer.write_all(raw).map_err(|error| error.to_string())
    })
    .map_err(|_| staging_io())
}

/// Existing proxy action only. Reuse, install into empty destinations or
/// replace a signed predecessor. Keep uninstall ownership unchanged.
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
    if pending_component_switch(destination, true).map_err(|_| staging_io())? {
        return Err(staging_conflict());
    }
    let (new_catalog, next, new_approval) = read_signed_proxy_catalog(runtime)?;
    if !new_approval.covers_running_toolkit()
        || (!next.catalog_only() && !next.matches_installed(runtime)?)
    {
        return Err(staging_conflict());
    }
    let (old_catalog, original_files) = match fs::symlink_metadata(destination.join(MANIFEST)) {
        Ok(_) => {
            let (old, previous, old_approval) = read_signed_proxy_catalog(destination)?;
            let files = previous
                .observe_installed(destination)?
                .ok_or_else(staging_conflict)?;
            if files.len() != previous.required_projection_size()
                || (previous.catalog_only() && !next.catalog_only())
                || files
                    .iter()
                    .any(|(path, value)| previous.members.get(*path) != Some(value))
            {
                return Err(staging_conflict());
            }
            if !signed_proxy_needs_replacement(&previous, &next, || {
                old_approval.covers_running_toolkit()
            })? {
                return Ok(false);
            }
            // A candidate may not silently drop old clients, capabilities or Calc-only inputs.
            if !new_approval.preserves_installed_clients(&old_approval)
                || (!next.catalog_only()
                    && previous.members.iter().any(|(path, item)| {
                        !SHARED_PROXY_PATHS.contains(&path.as_str())
                            && next.members.get(path) != Some(item)
                    }))
            {
                return Err(staging_conflict());
            }
            (Some(old), files)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            (None, first_shared_projection(destination, &next)?)
        }
        Err(_) => return Err(staging_io()),
    };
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
    // Reuse the proxy deployer's existing rollback. The signed catalog is published last.
    if !game_is_still_closed() {
        return Err(staging_conflict());
    }
    let unchanged = observe_shared_proxy_files(
        destination,
        next.catalog_only() && !original_files.keys().any(|path| path.ends_with(".sig")),
        |path, size| {
            original_files
                .get(path)
                .is_some_and(|member| member.size == size)
        },
    )?;
    let catalog_unchanged = match old_catalog {
        Some(old) => read_proxy_catalog_bytes(destination).is_ok_and(|raw| raw == old),
        None => fs::symlink_metadata(destination.join(MANIFEST))
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
    };
    if !catalog_unchanged || unchanged.as_ref() != Some(&original_files) {
        return Err(staging_conflict());
    }
    publish_proxy_files(destination, &pending, None)?;
    Ok(true)
}

fn signed_proxy_needs_replacement(
    previous: &SharedRelease,
    next: &SharedRelease,
    running_toolkit_supported: impl FnOnce() -> bool,
) -> Result<bool, ModMarketError> {
    if next.is_newer_than(previous) {
        Ok(true)
    } else if running_toolkit_supported() {
        Ok(false)
    } else {
        Err(staging_conflict())
    }
}

fn first_shared_projection(
    directory: &Path,
    selected: &SharedRelease,
) -> Result<BTreeMap<&'static str, SharedMember>, ModMarketError> {
    let files = selected
        .observe_installed(directory)?
        .ok_or_else(staging_conflict)?;
    // No unsigned record authorizes overwriting unknown hashes. All four DLLs
    // existing with the authenticated candidate bytes also constitute a known set.
    let all_dlls = SHARED_PROXY_PATHS
        .into_iter()
        .filter(|path| path.ends_with(".dll"))
        .all(|path| files.contains_key(path));
    let all_match = files
        .iter()
        .all(|(path, value)| selected.members.get(*path) == Some(value));
    let signed = files.keys().filter(|path| path.ends_with(".sig")).count();
    if files.is_empty() || (all_dlls && all_match && (signed == 0 || signed == 3)) {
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
    for relative in SHARED_PROXY_PATHS[1..].iter().copied().chain(["d3d12.dll"]) {
        let Some(member) = next.members.get(relative) else {
            continue;
        };
        if original_files.get(relative) == Some(member) {
            continue;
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
    catalog_only: bool,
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
            let Some(relative) = SHARED_PROXY_PATHS.into_iter().find(|key| {
                key.strip_prefix(prefix)
                    .is_some_and(|expected| expected.eq_ignore_ascii_case(name))
            }) else {
                continue;
            };
            if catalog_only && relative.ends_with(".sig") {
                continue; // Do not claim/delete legacy detached signatures.
            }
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

// An invalid optional offer must not disable the ordinary catalog. Untagged
// deserialization still rejects duplicate keys inside the attempted offer.
#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum SharedOfferWire {
    Candidate(SharedReleaseWire),
    Malformed(IgnoredAny),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SharedReleaseWire {
    schema: u32,
    version: String,
    source_commit: String,
    signature_policy: String,
    artifact: ArchiveWire,
    files: Vec<MemberWire>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArchiveWire {
    url: String,
    size: u64,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemberWire {
    path: String,
    size: u64,
    sha256: String,
}

impl SharedOffer {
    pub(super) fn from_verified(offer: Option<SharedOfferWire>, supports_shared: bool) -> Self {
        match offer {
            None => Self::NotOffered,
            Some(SharedOfferWire::Candidate(wire)) if supports_shared => {
                wire.check().map_or(Self::Rejected, Self::Accepted)
            }
            Some(_) => Self::Rejected,
        }
    }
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

impl SharedReleaseWire {
    fn check(self) -> Option<SharedRelease> {
        if self.schema != SHARED_SCHEMA
            || self.signature_policy != SIGNATURE_POLICY
            || self.version.len() > MAX_MOD_MARKET_VERSION_BYTES
            || !is_lower_hex(&self.source_commit, 40)
            || self.source_commit.bytes().all(|ch| ch == b'0')
            || self.artifact.size == 0
            || self.artifact.size > MAX_PROXY_DEPLOYMENT_BYTES as u64
        {
            return None;
        }
        let version = Version::parse(&self.version).ok()?;
        let archive_url = format!("{MOD_MARKET_PACKAGE_URL_PREFIX}nte-shared-v6-{version}.zip");
        if self.artifact.url != archive_url {
            return None;
        }

        let mut required = HashSet::from(["d3d12.dll".to_owned()]);
        for name in SHARED_PLUGIN_NAMES {
            required.insert(format!("plugins/{name}.dll"));
            required.insert(format!("plugins/{name}.dll.sig"));
        }
        if required.len() != self.files.len() {
            return None;
        }
        let mut members = BTreeMap::new();
        let mut bytes_left = MAX_PROXY_DEPLOYMENT_BYTES as u64;
        for member in self.files {
            if !required.remove(&member.path)
                || member.size == 0
                || member.size > MAX_PLUGIN_BYTES as u64
                || (member.path.ends_with(".sig") && member.size != SIGNATURE_BYTES)
            {
                return None;
            }
            bytes_left = bytes_left.checked_sub(member.size)?;
            members.insert(
                member.path,
                SharedMember {
                    size: member.size,
                    sha256: digest(&member.sha256)?,
                },
            );
        }
        Some(SharedRelease {
            version,
            source_commit: self.source_commit,
            archive_sha256: Some(digest(&self.artifact.sha256)?),
            members,
        })
    }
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
        let release = SharedRelease {
            version: Version::parse("6.1.1").unwrap(),
            source_commit: "a".repeat(40),
            archive_sha256: None,
            members: desired,
        };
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
    fn shared_proxy_does_not_replace_an_equal_or_newer_approved_release() {
        let release = |version: &str| SharedRelease {
            version: Version::parse(version).unwrap(),
            source_commit: "a".repeat(40),
            archive_sha256: Some([0; 32]),
            members: BTreeMap::new(),
        };
        for (installed, offered, supported, replace) in [
            ("6.10.0", "6.2.0", true, Some(false)),
            ("6.10.0+calc", "6.10.0+toolkit", true, Some(false)),
            ("6.10.0", "6.10.0-rc.2", false, None),
            ("6.10.0-rc.2", "6.10.0", true, Some(true)),
            ("6.2.0", "6.10.0", false, Some(true)),
        ] {
            let actual =
                signed_proxy_needs_replacement(&release(installed), &release(offered), || {
                    supported
                })
                .ok();
            assert_eq!(
                actual, replace,
                "installed {installed}, offered {offered}, supported {supported}"
            );
        }
    }

    #[test]
    fn first_shared_proxy_is_empty_or_a_complete_authenticated_projection() {
        let root = super::super::tests::temporary_directory("first-shared-proxy");
        let runtime = root.join("managed");
        let game = root.join("game");
        fs::create_dir_all(runtime.join("plugins")).unwrap();
        fs::create_dir(&game).unwrap();
        fs::write(game.join("preferences.ini"), b"untouched").unwrap();
        let mut members = BTreeMap::new();
        for relative in SHARED_PROXY_PATHS {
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
        let candidate = SharedRelease {
            version: Version::new(6, 1, 0),
            source_commit: "a".repeat(40),
            archive_sha256: Some([5; 32]),
            members,
        };
        let observed = first_shared_projection(&game, &candidate).unwrap();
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
        assert_eq!(plan.len(), 8);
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

        for path in SHARED_PROXY_PATHS
            .into_iter()
            .filter(|path| path.ends_with(".sig"))
        {
            fs::remove_file(game.join(path)).unwrap();
        }
        let observed = first_shared_projection(&game, &candidate).unwrap();
        let plan = stage_shared_proxy_files(
            &runtime,
            &game,
            &candidate,
            &observed,
            catalog.to_vec(),
            None,
        )
        .unwrap();
        assert_eq!(plan.len(), 4);
        assert!(plan.iter().all(|file| !file.replace));
        fs::write(game.join("d3d12.dll"), b"other.dll").unwrap(); // same size, different content
        assert!(first_shared_projection(&game, &candidate).is_err());
        fs::write(game.join("d3d12.dll"), b"d3d12.dll").unwrap();
        fs::remove_file(game.join("plugins/NTE_PluginUser.dll")).unwrap();
        assert!(first_shared_projection(&game, &candidate).is_err());
        assert!(!game.join(MANIFEST).exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn shared_recognition_requires_every_component_and_signature() {
        let directory = super::super::tests::temporary_directory("shared-complete");
        let root = directory.as_path();
        fs::create_dir(root.join("plugins")).unwrap();
        assert!(!verify_existing_shared_proxy(root).unwrap());
        let mut members = BTreeMap::new();
        for path in std::iter::once("d3d12.dll".to_owned()).chain(
            SHARED_PLUGIN_NAMES.into_iter().flat_map(|name| {
                [
                    format!("plugins/{name}.dll"),
                    format!("plugins/{name}.dll.sig"),
                ]
            }),
        ) {
            let bytes = path.as_bytes();
            fs::write(root.join(&path), bytes).unwrap();
            let member = SharedMember {
                size: bytes.len() as u64,
                sha256: Sha256::digest(bytes).into(),
            };
            members.insert(path, member);
        }
        let release = SharedRelease {
            version: Version::new(6, 1, 0),
            source_commit: "a".repeat(40),
            archive_sha256: Some([0; 32]),
            members,
        };
        assert!(release.matches_installed(root).unwrap());
        // Calc-only files are not part of this proxy-deployment decision.
        let private = [
            "plugins/NTE_PluginHUD.dll",
            "plugins/NTE_PluginHUD.dll.sig",
            "plugins/NTE_PluginPerformance.dll",
            "plugins/NTE_PluginPerformance.dll.sig",
        ];
        for path in private {
            fs::remove_file(root.join(path)).unwrap();
        }
        assert!(release.matches_installed(root).unwrap());
        let combat = root.join("plugins/NTE_PluginCombat.dll");
        let bytes = fs::read(&combat).unwrap();
        fs::write(&combat, vec![0; bytes.len()]).unwrap();
        assert!(!release.matches_installed(root).unwrap());
        fs::write(&combat, bytes).unwrap();
        let sig = "plugins/NTE_PluginTraining.dll.sig";
        fs::write(root.join(sig), "x".repeat(sig.len())).unwrap();
        assert!(!release.matches_installed(root).unwrap());
        fs::remove_file(root.join(sig)).unwrap();
        assert!(!release.matches_installed(root).unwrap());
        assert!(verify_existing_shared_proxy(root).is_err());
        for name in release
            .members
            .keys()
            .filter(|name| *name != sig && !private.contains(&name.as_str()))
        {
            fs::remove_file(root.join(name)).unwrap();
        }
        fs::remove_dir(root.join("plugins")).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
