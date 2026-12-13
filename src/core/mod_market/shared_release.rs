//! PE identity selects compatible files; only signed market bytes may be published from cache.
use super::shared_layout::{
    has_shared_sidecar, pending_component_switch, reparse_point as is_reparse_point,
};
use super::{
    ComponentKind, MAX_MOD_MARKET_CATALOG_BYTES, MAX_MOD_MARKET_VERSION_BYTES,
    MAX_PROXY_DEPLOYMENT_BYTES, ModMarketError, ModMarketErrorCode, ModMarketItem,
    ProxyDeploymentFile, lock_proxy_directory, parse_mod_market_catalog, publish_proxy_files,
};
use super::{install_component, verify_mod_market_package};
use semver::Version;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::Path;

mod version;
use version::file_version;
// This is a private DPS cache of the original signed envelope, never a game receipt.
const CACHE: &str = ".nte-market-catalog.json";
pub(super) const MANIFEST: &str = ".nte-shared-market.json";
pub(super) const CATALOG_DLL_PATHS: [&str; 4] = [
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

// In CATALOG_DLL_PATHS order. A market update may raise a requirement, not lower it.
const BASE: [&str; 4] = ["6.1.1", "6.1.0", "6.1.0", "6.1.0"];

pub(super) struct Minimums(BTreeMap<&'static str, Version>);

fn envelope_payload(raw: &[u8]) -> Result<Value, ModMarketError> {
    let envelope: Value = serde_json::from_slice(raw).map_err(|_| staging_conflict())?;
    serde_json::from_str(envelope["payload"].as_str().ok_or_else(staging_conflict)?)
        .map_err(|_| staging_conflict())
}

pub(super) fn pe_version(value: &str) -> Option<Version> {
    let v = Version::parse(value).ok()?;
    (v.major == 6 && v.minor <= 65535 && v.patch <= 65535 && v.pre.is_empty() && v.build.is_empty())
        .then_some(v)
}

impl Minimums {
    fn for_runtime(runtime: &Path) -> Result<Self, ModMarketError> {
        match cached_catalog(runtime)? {
            Some(raw) => Self::from_market(&raw),
            None => Self::new(None),
        }
    }
    pub(super) fn from_market(raw: &[u8]) -> Result<Self, ModMarketError> {
        let payload = envelope_payload(raw)?;
        parse_mod_market_catalog(raw)?;
        Self::new(payload.get("shared_minimums"))
    }

    pub(super) fn new(floors: Option<&Value>) -> Result<Self, ModMarketError> {
        let mut required = BTreeMap::new();
        for (path, version) in CATALOG_DLL_PATHS.into_iter().zip(BASE) {
            required.insert(
                path,
                Version::parse(version).map_err(|_| staging_conflict())?,
            );
        }
        if let Some(floors) = floors {
            for (path, value) in floors.as_object().ok_or_else(staging_conflict)? {
                let floor = required
                    .get_mut(path.as_str())
                    .ok_or_else(staging_conflict)?;
                let value = value
                    .as_str()
                    .filter(|s| s.len() <= MAX_MOD_MARKET_VERSION_BYTES)
                    .ok_or_else(staging_conflict)?;
                let raised = pe_version(value).ok_or_else(staging_conflict)?;
                if raised.cmp_precedence(floor).is_gt() {
                    *floor = raised;
                }
            }
        }
        Ok(Self(required))
    }
}
fn cached_catalog(directory: &Path) -> Result<Option<Vec<u8>>, ModMarketError> {
    let file = match fs::symlink_metadata(directory.join(CACHE)) {
        Ok(_) => CACHE,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if !manifest_present(directory)? {
                return Ok(None);
            }
            MANIFEST // previous DPS cache also held the original signed envelope
        }
        _ => return Err(staging_io()),
    };
    let max = MAX_MOD_MARKET_CATALOG_BYTES as u64;
    let mut raw = Vec::new();
    open_plain_file(&directory.join(file), |size| (1..=max).contains(&size))?
        .take(max + 1)
        .read_to_end(&mut raw)
        .map_err(|_| staging_io())?;
    if raw.len() as u64 > max {
        return Err(staging_conflict());
    }
    Ok(Some(raw))
}

pub fn remember_market_catalog(directory: &Path, raw: &[u8]) -> Result<(), ModMarketError> {
    Minimums::from_market(raw)?;
    let runtime = directory.join("game");
    fs::create_dir_all(&runtime).map_err(|_| staging_io())?;
    plain_directory(&runtime)?;
    let _lock = lock_proxy_directory(&runtime)?;
    if cached_catalog(&runtime)?.as_deref() != Some(raw) {
        super::write_proxy_file(&runtime.join(CACHE), raw, true)?;
    }
    Ok(())
}
fn shared_slot(item: &ModMarketItem) -> Option<&'static str> {
    Some(match (item.component, item.id.as_str()) {
        (ComponentKind::Host, "nte-host") => CATALOG_DLL_PATHS[0],
        (ComponentKind::Plugin, "nte_plugincombat") => CATALOG_DLL_PATHS[1],
        (ComponentKind::Plugin, "nte_pluginuser") => CATALOG_DLL_PATHS[2],
        (ComponentKind::Plugin, "nte_plugintraining") => CATALOG_DLL_PATHS[3],
        _ => return None,
    })
}

/// The existing market action still downloads just the selected item.
pub fn install_market_component(
    directory: &Path,
    raw: &[u8],
    item: &ModMarketItem,
    bytes: &[u8],
) -> Result<(), ModMarketError> {
    let Some(path) = shared_slot(item) else {
        return install_component(directory, item, bytes);
    };
    Minimums::new(envelope_payload(raw)?.get("shared_minimums"))?;
    let catalog = parse_mod_market_catalog(raw)?;
    if !catalog.mods.contains(item) {
        return Err(staging_conflict());
    }
    let verified = verify_mod_market_package(item, bytes)?;
    let runtime = directory.join("game");
    fs::create_dir_all(&runtime).map_err(|_| staging_io())?;
    plain_directory(&runtime)?;
    let _lock = lock_proxy_directory(&runtime)?;
    check_switch(&runtime)?;
    if item.component == ComponentKind::Plugin {
        let plugins = runtime.join("plugins");
        fs::create_dir_all(&plugins).map_err(|_| staging_io())?;
        plain_directory(&plugins)?;
    }
    // Cache the intact signed offer. Other DLLs are not overwritten; when needed
    // they must match the signed record, never a caller-supplied local override.
    let manifest = raw.to_vec();
    let mut files = Vec::new();
    for (name, bytes) in [(path, verified), (CACHE, manifest)] {
        let target = runtime.join(name);
        let replace = match fs::symlink_metadata(&target) {
            Ok(meta) if meta.is_file() && !is_reparse_point(&meta) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            _ => return Err(staging_conflict()),
        };
        files.push(ProxyDeploymentFile {
            target,
            bytes,
            replace,
        });
    }
    publish_proxy_files(&runtime, &files, None)
}

pub fn shared_proxy_evidence_available(dir: &Path) -> bool {
    CATALOG_DLL_PATHS
        .iter()
        .any(|name| file_version(&dir.join(name), name).is_some())
}

fn files(dir: &Path) -> Result<BTreeMap<&'static str, SharedMember>, ModMarketError> {
    observe_shared_proxy_files(dir, |_, n| n > 0)?.ok_or_else(staging_conflict)
}

/// A per-slot display hint only. Does not grant ownership or authorize deployment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[cfg_attr(feature = "tauri_frontend", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum MarketDeployment {
    Reused,
    UpdateAvailable,
    PendingDeployment,
}

pub struct MarketView {
    minimums: Minimums,
    installed: BTreeMap<&'static str, Option<Version>>,
}

impl MarketView {
    pub fn inspect(game: &Path, runtime: &Path) -> Result<Self, ModMarketError> {
        check_switch(game)?;
        let minimums = Minimums::for_runtime(runtime)?;
        let mut installed = BTreeMap::new();
        for (slot, member) in files(game)? {
            let version = file_version(&game.join(slot), slot);
            // Unknown proxies must not be described as ready for replacement.
            if version.is_some() || !known_predecessor(slot, &member) {
                installed.insert(slot, version);
            }
        }
        check_switch(game)?;
        Ok(Self {
            minimums,
            installed,
        })
    }

    pub fn status(
        &self,
        runtime: &Path,
        item: &ModMarketItem,
        cache_current: bool,
    ) -> Option<MarketDeployment> {
        let slot = shared_slot(item)?;
        let floor = &self.minimums.0[slot];
        let cached = cache_current
            .then(|| file_version(&runtime.join(slot), slot))
            .flatten();
        let available = cached.as_ref().or(item.component_version.as_ref());
        let present = match self.installed.get(slot) {
            Some(None) => return None,
            Some(Some(v)) => Some(v),
            None => None,
        };
        if let Some(next) = available.filter(|v| *v >= floor && present.is_none_or(|old| *v > old))
        {
            if cached.as_ref() == Some(next) {
                return Some(MarketDeployment::PendingDeployment);
            }
            if present.is_some() && !cache_current {
                return Some(MarketDeployment::UpdateAvailable);
            }
        }
        present
            .filter(|v| *v >= floor)
            .map(|_| MarketDeployment::Reused)
    }
}

pub fn verify_existing_shared_proxy(
    directory: &Path,
    runtime: &Path,
) -> Result<bool, ModMarketError> {
    check_switch(directory)?;
    let minimums = Minimums::for_runtime(runtime)?;
    let original = files(directory)?;
    for path in CATALOG_DLL_PATHS {
        if !original.contains_key(path)
            || !file_version(&directory.join(path), path).is_some_and(|v| v >= minimums.0[path])
        {
            return Ok(false);
        }
    }
    check_switch(directory)?;
    Ok(true)
}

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
    let _cache_lock = lock_proxy_directory(runtime)?;
    let _lease = lock_proxy_directory(destination)?;
    check_switch(runtime)?;
    check_switch(destination)?;
    let raw = cached_catalog(runtime)?.ok_or_else(staging_conflict)?;
    let catalog = parse_mod_market_catalog(&raw)?;
    let mut minimums = Minimums::new(envelope_payload(&raw)?.get("shared_minimums"))?;
    let mut candidate = SharedRelease {
        members: BTreeMap::new(),
    };
    for item in catalog.mods {
        let Some(path) = shared_slot(&item) else {
            continue;
        };
        // Explicit deploy may promote a newer cached member. No peer files are
        // compared against our release; stage_shared_proxy_files checks our bytes.
        if let Some(local) = file_version(&runtime.join(path), path)
            && local > minimums.0[path]
            && super::existing_proxy_hash(&runtime.join(path))? == Some(item.package_sha256)
        {
            minimums.0.insert(path, local);
        }
        candidate.members.insert(
            path.to_string(),
            SharedMember {
                size: item.package_size,
                sha256: item.package_sha256,
            },
        );
    }
    deploy_candidate(
        runtime,
        destination,
        game_is_still_closed,
        candidate,
        &minimums,
        file_version,
    )
}

fn deploy_candidate(
    runtime: &Path,
    destination: &Path,
    game_is_still_closed: impl FnOnce() -> bool,
    mut candidate: SharedRelease,
    minimums: &Minimums,
    version: impl Fn(&Path, &str) -> Option<Version>,
) -> Result<bool, ModMarketError> {
    check_switch(destination)?;
    let receipt = super::read_proxy_receipt(destination)?;
    let original_files = files(destination)?;
    for path in CATALOG_DLL_PATHS {
        let floor = &minimums.0[path];
        if let Some(existing) = original_files.get(path) {
            match version(&destination.join(path), path) {
                Some(v) if &v >= floor => {
                    candidate.members.insert(path.into(), existing.clone());
                    continue;
                }
                Some(_) => {}
                None if receipt.as_ref().is_some_and(|r| {
                    r.files
                        .iter()
                        .any(|f| f.path.eq_ignore_ascii_case(path) && f.sha256 == existing.sha256)
                }) || known_predecessor(path, existing) => {}
                None => return Err(staging_conflict()),
            }
        }
        if !candidate.members.contains_key(path)
            || version(&runtime.join(path), path).is_none_or(|v| &v < floor)
        {
            return Err(staging_conflict());
        }
    }
    let pending = stage_shared_proxy_files(runtime, destination, &candidate, &original_files)?;
    if pending.is_empty() {
        return Ok(false);
    }
    let receipt = shared_receipt(receipt, &original_files, &candidate)?;
    check_switch(destination)?;
    if files(destination)? != original_files || !game_is_still_closed() {
        return Err(staging_conflict());
    }
    publish_proxy_files(destination, &pending, receipt)?;
    Ok(true)
}

// Only pre-resource releases, never used to authorize runtime reuse.
fn known_predecessor(path: &str, member: &SharedMember) -> bool {
    let hashes: &[&str] = match path {
        "d3d12.dll" => &["66f169e0d6a46830fec0e0317681cf0485dfe3fc16893d15bb74d549bed29a0a"],
        "plugins/NTE_PluginCombat.dll" => &[
            "252ff3582f20dbe9fb6bb687cf7a708aca29c080e19e9f8bc5576abe96f1c423",
            "6dcc2e820cde5db6a8f1cae7fd0d6cae619c29c66ee087b68f2c81ba66805ac5",
        ],
        "plugins/NTE_PluginUser.dll" => {
            &["7bd295798e99c8f062f3d7fca8bca869dc98658f237e4f746179703385efb5a0"]
        }
        "plugins/NTE_PluginTraining.dll" => &[
            "3f8efbfad2a60a50b02aad43b4e000677aa324a53f72124059e013fe7e9f4b70",
            "f3d4820ac57c81cfd39e207cb0074c7a71d1711addcec82ab9001471362c39cf",
        ],
        _ => return false,
    };
    hashes.iter().any(|h| digest(h) == Some(member.sha256))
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
    for (path, member) in files(destination)? {
        if !receipt
            .files
            .iter()
            .any(|f| f.path.eq_ignore_ascii_case(path) && f.sha256 == member.sha256)
        {
            return Err(staging_conflict());
        }
    }
    Ok(())
}
fn stage_shared_proxy_files(
    runtime: &Path,
    destination: &Path,
    next: &SharedRelease,
    original_files: &BTreeMap<&'static str, SharedMember>,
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
        super::validate_component_binary(
            &bytes,
            if relative == "d3d12.dll" {
                ComponentKind::Host
            } else {
                ComponentKind::Plugin
            },
        )?;
        pending.push(ProxyDeploymentFile {
            target: destination.join(relative),
            bytes,
            replace: original_files.contains_key(relative),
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
mod lifecycle;
